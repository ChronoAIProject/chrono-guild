//! How many runs and how much spend there were in the last `period_seconds`.
//!
//! The counts are in MongoDB and change in the transaction that starts the run or stores the report.
//! That transaction writes the workspace document anyway, so counting adds no conflict of its own.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{
	ask::StopReason,
	common::*,
	error::Conflict,
	event::*,
	ids::*,
	org::{PeriodLimit, PeriodUse, PeriodUseQuery, Role},
	work::*,
};
use guild_rules::{Kind, Part, limits, spend};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{
	cx::{Cx, Reply, Who},
	docs::*,
	fault::Fault,
	org::forbidden,
	views::reads_all,
	work::{at_limit, passes},
};

const DAY_MS: i64 = 86_400_000;
/// Nothing in the database tells that whoever runs Guild raised a limit for a day, so work that it holds is looked at
/// again after this long.
const LOOK_AT_DAY_MS: i64 = 600_000;

/// The parts as they are stored.
mod stored {
	use super::*;

	#[derive(Serialize, Deserialize)]
	struct Fields {
		end_ms: i64,
		runs: u64,
		spend: u64,
	}

	pub fn serialize<S: Serializer>(parts: &[Part], to: S) -> Result<S::Ok, S::Error> {
		to.collect_seq(parts.iter().map(|&Part { end_ms, runs, spend }| Fields { end_ms, runs, spend }))
	}

	pub fn deserialize<'a, D: Deserializer<'a>>(from: D) -> Result<Vec<Part>, D::Error> {
		let parts = Vec::<Fields>::deserialize(from)?;
		Ok(parts.into_iter().map(|Fields { end_ms, runs, spend }| Part { end_ms, runs, spend }).collect())
	}
}

#[derive(Clone, Serialize, Deserialize)]
struct Told {
	most: u64,
	at_ms: i64,
}

/// What a workspace, a department or a work item with a limit of its own used lately.
#[derive(Clone, Serialize, Deserialize)]
pub struct MeterDoc {
	pub workspace_id: WorkspaceId,
	pub of: String,
	#[serde(with = "stored")]
	parts: Vec<Part>,
	/// When people were last told, by the limit.
	told: BTreeMap<String, Told>,
	/// Set while queued work still has to be looked at because a limit was reached or changed. It is the key of the
	/// last one that was.
	pub sweep: Option<String>,
}

const KINDS: [Kind; 2] = [Kind::Runs, Kind::Spend];

fn reason(kind: Kind, daily: bool) -> StopReason {
	match (kind, daily) {
		(Kind::Runs, false) => StopReason::RunsPerPeriod,
		(Kind::Spend, false) => StopReason::SpendPerPeriod,
		(Kind::Runs, true) => StopReason::RunsPerDay,
		(Kind::Spend, true) => StopReason::SpendPerDay,
	}
}

/// The rules want the parts in order, which `add` keeps, and a period of more than nothing, which the contract does.
impl MeterDoc {
	fn used(&self, kind: Kind, now: i64, period: i64) -> u64 {
		guild_rules::used(&self.parts, kind, now, period)
	}

	/// Only for a limit that is used up now.
	fn room_at(&self, kind: Kind, most: u64, now: i64, period: i64) -> Option<i64> {
		guild_rules::room_at(&self.parts, kind, most, now, period)
	}

	fn next_room_at(&self, kind: Kind, now: i64, period: i64) -> Option<i64> {
		guild_rules::next_room_at(&self.parts, kind, now, period)
	}

	fn yes_at(&self, at_ms: i64) -> Yes {
		Yes { at_ms, used: spend::spent_since(&self.parts, at_ms) }
	}

	fn add(&mut self, runs: u64, spend: u64, now: i64, period: i64) {
		self.parts = guild_rules::add(&self.parts, runs, spend, now, period);
	}
}

/// Something whose use of a period is limited on its own.
struct Scope {
	key: String,
	period_ms: i64,
	/// What the deployment allows every workspace in a day. No person in the workspace can go past it.
	daily: bool,
	runs: Option<u64>,
	spend: Option<u64>,
	department_id: Option<DepartmentId>,
	/// The work item that has the limit.
	item: Option<StoredItem>,
}

impl Scope {
	fn new(key: &str, limits: &Limits, period_ms: i64) -> Self {
		Self {
			key: key.to_owned(),
			period_ms,
			daily: false,
			runs: limits.max_runs_per_period.map(u64::from),
			spend: limits.max_spend_micros_per_period,
			department_id: None,
			item: None,
		}
	}

	fn most(&self, kind: Kind) -> Option<u64> {
		match kind {
			Kind::Runs => self.runs,
			Kind::Spend => self.spend,
		}
	}

	/// The limit, if it is used up now for this work item. After a yes, the work can use the whole limit once more
	/// within one period.
	fn used_up(&self, kind: Kind, doc: Option<&ItemDoc>, meter: &MeterDoc, now: i64) -> Option<u64> {
		let most = self.most(kind)?;
		let (mut yes, mut older) = (None, 0);
		if let Some(doc) = doc.filter(|_| !self.daily) {
			let reason = reason(kind, false);
			match doc.yes.get(&word(reason)) {
				Some(all) => yes = all.get(&self.key).map(|yes| (yes.at_ms, yes.used)),
				None => older = passes(doc, reason),
			}
		}
		limits::used_up(&meter.parts, kind, most, yes, older, now, self.period_ms)
	}

	/// There is room again when less than `most` is used. After a yes, that is more than the limit itself.
	fn stop(&self, kind: Kind, most: u64, meter: &MeterDoc, now: i64) -> UsedUp {
		let until_ms = meter.room_at(kind, most, now, self.period_ms);
		UsedUp {
			until_ms,
			limit: UsedUpLimit {
				agent_id: None,
				reason: reason(kind, self.daily),
				department_id: self.department_id.clone(),
				work_item_id: self.item.as_ref().map(|item| item.id.clone()),
				limit: self.most(kind).unwrap_or(most),
				used: Some(meter.used(kind, now, self.period_ms).min(HIGHEST)),
				resets_at: until_ms.and_then(moment),
			},
		}
	}
}

/// A limit that stops new runs of a work item, with everything that Guild knows of it.
pub struct UsedUp {
	pub limit: UsedUpLimit,
	/// None if waiting alone never makes room.
	pub until_ms: Option<i64>,
}

impl UsedUp {
	/// The last one to have room decides. None is never.
	fn lasts_longer_than(&self, other: &Self) -> bool {
		other.until_ms.is_some() && self.until_ms.is_none_or(|at| Some(at) > other.until_ms)
	}

	/// When the background worker looks at the work again by itself. Every other limit that changes makes it look at once.
	pub fn look_again_at(&self, now: i64) -> Option<i64> {
		let daily = matches!(self.limit.reason, StopReason::RunsPerDay | StopReason::SpendPerDay);
		let soon = daily.then_some(now + LOOK_AT_DAY_MS);
		self.until_ms.into_iter().chain(soon).min()
	}

	/// As this caller may read it.
	pub fn shown(&self, who: &Who) -> Option<UsedUpLimit> {
		let runs = matches!(self.limit.reason, StopReason::RunsPerPeriod | StopReason::RunsPerDay);
		let used = self.limit.used.filter(|_| runs || sees_spend(who));
		reads_all(who).then(|| UsedUpLimit { used, ..self.limit.clone() })
	}

	pub fn refusal(&self, detail: &str, who: &Who) -> Fault {
		let (resets_at, used_up_limit) = (self.limit.resets_at, self.shown(who));
		let conflict = Conflict { resets_at, used_up_limit, ..Default::default() };
		Fault::Refused(at_limit(detail, self.limit.reason)).conflict(conflict)
	}
}

/// Whether the caller reads how much of a limit on spend is used.
fn sees_spend(who: &Who) -> bool {
	matches!(who, Who::Member(member) if member.role >= Role::Admin)
}

/// Whether what the work item and all below it use of a period is counted on its own.
pub fn has_period_limit(item: &StoredItem) -> bool {
	item.limits.max_runs_per_period.is_some() || item.limits.max_spend_micros_per_period.is_some()
}

pub fn moment(at_ms: i64) -> Option<Timestamp> {
	jiff::Timestamp::from_millisecond(at_ms).ok().map(Timestamp)
}

pub async fn get_period_use(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	if !reads_all(&who) {
		return Err(forbidden("The connection has no `workspace_read` scope."));
	}
	let query: PeriodUseQuery = cx.query()?;
	let mut scopes = cx.common_scopes();
	if let Some(id) = &query.department_id {
		scopes.push(cx.department_scope(id).await?);
	}
	cx.load_meters(&scopes).await?;
	let now = cx.now_ms();
	let (mut limits, mut longest) = (vec![], None::<UsedUp>);
	for scope in scopes {
		let meter = cx.meter(&scope.key).await?;
		let period = scope.period_ms;
		for kind in KINDS {
			let Some(most) = scope.most(kind) else { continue };
			let used = meter.used(kind, now, period);
			let stop = (used >= most).then(|| scope.stop(kind, most, meter, now));
			limits.push(PeriodLimit {
				reason: reason(kind, scope.daily),
				department_id: scope.department_id.clone(),
				period_seconds: u32::try_from(period / 1000).unwrap_or(u32::MAX),
				limit: most,
				used: (matches!(kind, Kind::Runs) || sees_spend(&who)).then_some(used.min(HIGHEST)),
				used_up: stop.is_some(),
				next_room_at: meter.next_room_at(kind, now, period).and_then(moment),
				resets_at: stop.as_ref().and_then(|stop| stop.limit.resets_at),
			});
			if let Some(stop) = stop
				&& longest.as_ref().is_none_or(|old| stop.lasts_longer_than(old))
			{
				longest = Some(stop);
			}
		}
	}
	let resets_at = longest.as_ref().and_then(|stop| stop.limit.resets_at);
	Reply::json(200, &PeriodUse { limits, used_up: longest.is_some(), resets_at })
}

impl Cx<'_> {
	fn period_ms(&self) -> i64 {
		let own = self.workspace().workspace.limits.period_seconds;
		i64::from(own.or(WorkspaceLimits::DEFAULTS.period_seconds).unwrap_or(86_400)) * 1000
	}

	/// What limits all work of the workspace.
	fn common_scopes(&self) -> Vec<Scope> {
		let mut own = self.workspace().workspace.limits.ceilings.clone();
		let defaults = WorkspaceLimits::DEFAULTS.ceilings;
		own.max_runs_per_period = own.max_runs_per_period.or(defaults.max_runs_per_period);
		own.max_spend_micros_per_period = own.max_spend_micros_per_period.or(defaults.max_spend_micros_per_period);
		let allowed = &self.app.limits;
		let daily = Scope {
			key: "day".into(),
			period_ms: DAY_MS,
			daily: true,
			runs: Some(allowed.runs_per_day.into()),
			spend: Some(allowed.spend_micros_per_day()),
			department_id: None,
			item: None,
		};
		vec![Scope::new("workspace", &own, self.period_ms()), daily]
	}

	async fn department_scope(&mut self, id: &DepartmentId) -> Result<Scope, Fault> {
		let limits = self.department(id).await?.department.limits;
		Ok(Scope { department_id: Some(id.clone()), ..Scope::new(id.as_str(), &limits, self.period_ms()) })
	}

	/// The workspace, and the departments and limited work items that this one is in or below.
	async fn scopes(&mut self, item: Option<&StoredItem>) -> Result<Vec<Scope>, Fault> {
		let period = self.period_ms();
		let mut scopes = self.common_scopes();
		let mut at = item.cloned();
		while let Some(item) = at {
			if let Some(id) =
				item.department_id.clone().filter(|id| scopes.iter().all(|scope| scope.key != id.as_str()))
			{
				scopes.push(self.department_scope(&id).await?);
			}
			let scope = Scope::new(item.id.as_str(), &item.limits, period);
			let parent = item.parent_id.clone();
			if has_period_limit(&item) {
				scopes.push(Scope { item: Some(item), ..scope });
			}
			at = match &parent {
				Some(parent) => Some(self.item(parent).await?.item.bare()),
				None => None,
			};
		}
		self.load_meters(&scopes).await?;
		Ok(scopes)
	}

	/// Reads at once what `used_up` looks at for each of these work items, the keys of which are already loaded with
	/// everything above them.
	pub async fn load_meters_of(&mut self, own: impl IntoIterator<Item = String>) -> Result<(), Fault> {
		let workspace = self.workspace_id();
		let common = self.common_scopes().into_iter().map(|scope| scope.key);
		self.tx.load::<MeterDoc>(common.chain(own).map(|key| within(&workspace, &key))).await
	}

	/// Reads them all at once, for `meter`.
	async fn load_meters(&mut self, scopes: &[Scope]) -> Result<(), Fault> {
		let workspace = self.workspace_id();
		self.tx.load::<MeterDoc>(scopes.iter().map(|scope| within(&workspace, &scope.key))).await
	}

	/// Read once in each transaction, which is the only one that can change it.
	async fn meter(&mut self, of: &str) -> Result<&MeterDoc, Fault> {
		if !self.meters.contains_key(of) {
			let workspace_id = self.workspace_id();
			let stored = self.tx.get(&within(&workspace_id, of)).await?;
			let new =
				|| MeterDoc { workspace_id, of: of.to_owned(), parts: vec![], told: BTreeMap::new(), sweep: None };
			self.meters.insert(of.to_owned(), stored.unwrap_or_else(new));
		}
		Ok(&self.meters[of])
	}

	/// The limits of the workspace changed. The queue can be long, so the background worker goes through it.
	pub async fn look_at_queue_again(&mut self) -> Result<(), Fault> {
		let mut meter = self.meter("workspace").await?.clone();
		meter.sweep = Some(String::new());
		self.tx.put(&meter).await?;
		self.meters.insert("workspace".into(), meter);
		Ok(())
	}

	/// Counts a new run, an ask that starts an agent, or reported spend. A question to the coordinator is for
	/// no work item.
	pub async fn charge(&mut self, item: Option<&StoredItem>, runs: u64, spend: u64) -> Result<(), Fault> {
		if runs == 0 && spend == 0 {
			return Ok(());
		}
		let now = self.now_ms();
		for scope in self.scopes(item).await? {
			let period = scope.period_ms;
			let mut meter = self.meter(&scope.key).await?.clone();
			let before = KINDS.map(|kind| meter.used(kind, now, period));
			meter.add(runs, spend, now, period);
			for (kind, before) in KINDS.into_iter().zip(before) {
				let Some(most) = scope.most(kind) else { continue };
				if before >= most || meter.used(kind, now, period) < most {
					continue;
				}
				meter.sweep = Some(String::new());
				let name = word(reason(kind, scope.daily));
				// Room comes back in parts, and people hear of it once for each period.
				if meter.told.get(&name).is_some_and(|told| told.most == most && told.at_ms + period > now) {
					continue;
				}
				meter.told.insert(name, Told { most, at_ms: now });
				let resets_at = meter.room_at(kind, most, now, period).map(|at| self.after_ms(at - now));
				let body = LimitUsedUp {
					reason: reason(kind, scope.daily),
					department_id: scope.department_id.clone(),
					root_id: scope.item.as_ref().map(|item| item.root_id.clone()),
					resets_at,
				};
				let body = EventBody::LimitReached(body);
				match &scope.item {
					Some(item) => {
						let about = self.item(&item.id).await?;
						self.emit_about(&about, body).await?;
					}
					None => {
						let about = scope
							.department_id
							.as_ref()
							.map_or_else(|| self.workspace_id().to_string(), ToString::to_string);
						self.emit(&about, BTreeSet::new(), body).await?;
					}
				}
			}
			self.tx.put(&meter).await?;
			self.meters.insert(scope.key, meter);
		}
		Ok(())
	}

	/// Whether a limit on the period keeps the work item from starting now, or a question to the coordinator.
	pub async fn used_up(&mut self, doc: Option<&ItemDoc>) -> Result<Option<UsedUp>, Fault> {
		let now = self.now_ms();
		let mut found: Option<UsedUp> = None;
		for scope in self.scopes(doc.map(|doc| &*doc.item)).await? {
			let meter = self.meter(&scope.key).await?;
			for kind in KINDS {
				let Some(most) = scope.used_up(kind, doc, meter, now) else { continue };
				let new = scope.stop(kind, most, meter, now);
				if found.as_ref().is_none_or(|old| new.lasts_longer_than(old)) {
					found = Some(new);
				}
			}
		}
		Ok(found)
	}

	/// The limit, if the spend of the period or the day is used up for this work item.
	pub async fn period_spent(&mut self, doc: &ItemDoc) -> Result<Option<StopReason>, Fault> {
		let now = self.now_ms();
		for scope in self.scopes(Some(&doc.item)).await? {
			if scope.used_up(Kind::Spend, Some(doc), self.meter(&scope.key).await?, now).is_some() {
				return Ok(Some(reason(Kind::Spend, scope.daily)));
			}
		}
		Ok(None)
	}

	/// A yes to go on, for each limit on the spend of a period that stops this work item now. There is none for the
	/// day of the deployment.
	pub async fn yes_for_period(&mut self, doc: &ItemDoc) -> Result<BTreeMap<String, Yes>, Fault> {
		let at_ms = self.now_ms();
		let scopes = self.scopes(Some(&doc.item)).await?.into_iter().filter(|scope| !scope.daily);
		let mut found = BTreeMap::new();
		// An older version stored one yes for all limits. It ends now, so each limit that is used up gets its own.
		let doc = Some(doc).filter(|doc| doc.yes.contains_key(&word(StopReason::SpendPerPeriod)));
		for scope in scopes {
			let meter = self.meter(&scope.key).await?;
			if scope.used_up(Kind::Spend, doc, meter, at_ms).is_some() {
				found.insert(scope.key, meter.yes_at(at_ms));
			}
		}
		Ok(found)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn meter() -> MeterDoc {
		let workspace_id = crate::vault::new_id(jiff::Timestamp::now());
		MeterDoc { workspace_id, of: "workspace".into(), parts: vec![], told: BTreeMap::new(), sweep: None }
	}

	/// One run whenever there is room, and never more than the limit in any window.
	#[test]
	fn no_window_has_more_than_the_limit() {
		let (period, most) = (600_000, 7);
		let (mut meter, mut starts) = (meter(), Vec::new());
		let mut now = 0;
		while now < 5 * period {
			if meter.used(Kind::Runs, now, period) < most {
				meter.add(1, 0, now, period);
				starts.push(now);
			} else {
				let room = meter.room_at(Kind::Runs, most, now, period).unwrap();
				assert!(meter.used(Kind::Runs, room - 1, period) >= most, "there was room before {room}");
				assert!(meter.used(Kind::Runs, room, period) < most, "there is no room at {room}");
			}
			now += 1_700;
		}
		for start in &starts {
			let window = starts.iter().filter(|at| (*start..start + period).contains(at)).count();
			assert!(window <= most as usize, "{window} runs from {start} on");
		}
		assert!(starts.len() >= 4 * most as usize, "room does not come back: {}", starts.len());
		assert!(meter.parts.len() <= guild_rules::PARTS as usize + 1, "{} parts", meter.parts.len());
	}

	/// Also while what was used before is on its way out.
	#[test]
	fn what_is_spent_after_a_yes_is_known_for_a_whole_period() {
		let period = 600_000;
		let (mut meter, mut spent, mut now) = (meter(), Vec::new(), 0);
		while now < 4 * period {
			let used = meter.yes_at(now).used;
			let (mut later, mut after, mut at) = (meter.clone(), 0, now);
			while at + 1_900 < now + period {
				assert_eq!(later.yes_at(now).used - used, after, "from {now} to {at}");
				later.add(0, 3, at, period);
				after += 3;
				at += 1_900;
			}
			spent.push(after);
			meter.add(1, 7, now, period);
			now += 7_300;
		}
		assert!(spent.iter().all(|after| *after > 900), "{spent:?}");
	}

	#[test]
	fn a_limit_of_nothing_never_has_room() {
		let meter = meter();
		assert_eq!(meter.used(Kind::Spend, 5, 60_000), 0);
		assert_eq!(meter.room_at(Kind::Spend, 0, 5, 60_000), None);
	}

	#[test]
	fn every_version_stores_the_parts_in_the_same_form() {
		let mut old = serde_json::to_value(meter()).unwrap();
		old["parts"] = serde_json::json!([{ "end_ms": 60_000, "runs": 2, "spend": 7 }]);
		let mut read: MeterDoc = serde_json::from_value(old.clone()).unwrap();
		assert_eq!(serde_json::to_value(&read).unwrap(), old);
		read.add(1, 3, 59_000, 60_000);
		assert_eq!(read.parts, [Part { end_ms: 60_000, runs: 3, spend: 10 }]);
	}

	#[test]
	fn a_sum_that_does_not_fit_gives_no_room_too_early() {
		let mut meter = meter();
		meter.add(0, u64::MAX, 1_000, 60_000);
		meter.add(0, u64::MAX, 31_000, 60_000);
		let room = meter.room_at(Kind::Spend, 5, 31_000, 60_000).unwrap();
		assert_eq!(room, 92_000);
		assert_eq!(meter.used(Kind::Spend, room, 60_000), 0);
	}

	#[test]
	fn a_clock_that_is_behind_loses_nothing() {
		let mut meter = meter();
		meter.add(1, 10, 50_000, 60_000);
		meter.add(1, 10, 48_000, 60_000);
		assert_eq!((meter.used(Kind::Runs, 48_000, 60_000), meter.used(Kind::Spend, 50_000, 60_000)), (2, 20));
	}
}
