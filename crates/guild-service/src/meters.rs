//! How many runs and how much spend there were in the last `period_seconds`.
//!
//! The counts are in MongoDB and change in the transaction that starts the run or stores the report.
//! That transaction writes the workspace document anyway, so counting adds no conflict of its own.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{
	ask::StopReason,
	common::*,
	event::*,
	ids::*,
	org::{PeriodLimit, PeriodUse, PeriodUseQuery, Role},
	runtime::Scope as AgentScope,
	work::*,
};
use serde::{Deserialize, Serialize};

use crate::{
	cx::{Cx, Reply, Who},
	docs::*,
	fault::Fault,
	org::forbidden,
	work::passes,
};

/// A period is counted in so many parts. One counts until all of it is over, so that no window of
/// `period_seconds` ever has more than the limit. Room can come back late by one part.
const PARTS: i64 = 60;
const SHORTEST_PART_MS: i64 = 1000;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Part {
	end_ms: i64,
	runs: u64,
	spend: u64,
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
	parts: Vec<Part>,
	/// When people were last told, by the limit.
	told: BTreeMap<String, Told>,
	/// Set while queued work still has to be looked at because a limit was reached or changed. It is the key of the
	/// last one that was.
	pub sweep: Option<String>,
}

#[derive(Clone, Copy)]
enum Kind {
	Runs,
	Spend,
}

impl Kind {
	const ALL: [Self; 2] = [Self::Runs, Self::Spend];

	fn reason(self, daily: bool) -> StopReason {
		match (self, daily) {
			(Self::Runs, false) => StopReason::RunsPerPeriod,
			(Self::Spend, false) => StopReason::SpendPerPeriod,
			(Self::Runs, true) => StopReason::RunsPerDay,
			(Self::Spend, true) => StopReason::SpendPerDay,
		}
	}

	fn of(self, part: &Part) -> u64 {
		match self {
			Self::Runs => part.runs,
			Self::Spend => part.spend,
		}
	}
}

impl MeterDoc {
	fn used(&self, kind: Kind, now: i64, period: i64) -> u64 {
		let recent = self.parts.iter().filter(|part| part.end_ms + period > now);
		recent.map(|part| kind.of(part)).fold(0, u64::saturating_add)
	}

	/// When less than `most` is left, if that ever happens by waiting.
	fn room_at(&self, kind: Kind, most: u64, now: i64, period: i64) -> Option<i64> {
		let counted = self.parts.iter().filter(|part| part.end_ms + period > now);
		// The sum can be more than fits into 64 bits.
		let mut left: u128 = counted.clone().map(|part| u128::from(kind.of(part))).sum();
		for part in counted {
			left -= u128::from(kind.of(part));
			if left < u128::from(most) {
				return Some(part.end_ms + period);
			}
		}
		None
	}

	/// When the oldest of what counts now stops counting.
	fn next_room_at(&self, kind: Kind, now: i64, period: i64) -> Option<i64> {
		let mut counted = self.parts.iter().filter(|part| part.end_ms + period > now && kind.of(part) > 0);
		counted.next().map(|part| part.end_ms + period)
	}

	/// The clocks of replicas differ a little, so a part can begin in the future. It counts all the same.
	fn add(&mut self, runs: u64, spend: u64, now: i64, period: i64) {
		self.parts.retain(|part| part.end_ms + period > now);
		if self.parts.last().is_none_or(|part| part.end_ms <= now) {
			let end_ms = now + (period / PARTS).max(SHORTEST_PART_MS);
			self.parts.push(Part { end_ms, runs: 0, spend: 0 });
		}
		if let Some(part) = self.parts.last_mut() {
			part.runs = part.runs.saturating_add(runs);
			part.spend = part.spend.saturating_add(spend);
		}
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
	item: Option<WorkItem>,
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

	/// Twice as much if a person let this work item go on past the stop.
	fn most_for(&self, kind: Kind, doc: &ItemDoc) -> Option<u64> {
		let past = if self.daily { 0 } else { passes(doc, kind.reason(false)) };
		self.most(kind).map(|most| most.saturating_mul(1 + u64::from(past)))
	}
}

/// The limit that stops new runs of a work item, and when there is room again.
pub struct UsedUp {
	pub reason: StopReason,
	pub until_ms: Option<i64>,
}

impl UsedUp {
	/// The last one to have room decides. None is never.
	fn lasts_longer_than(&self, other: &Self) -> bool {
		other.until_ms.is_some() && self.until_ms.is_none_or(|at| Some(at) > other.until_ms)
	}

	/// Missing if waiting alone never makes room.
	pub fn resets_at(&self) -> Option<Timestamp> {
		self.until_ms.and_then(moment)
	}
}

fn moment(at_ms: i64) -> Option<Timestamp> {
	jiff::Timestamp::from_millisecond(at_ms).ok().map(Timestamp)
}

pub async fn get_period_use(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	if who.connection().is_some_and(|connection| !connection.scopes.contains(&AgentScope::WorkspaceRead)) {
		return Err(forbidden("The connection has no `workspace_read` scope."));
	}
	let sees_spend = matches!(&who, Who::Member(member) if member.role >= Role::Admin);
	let query: PeriodUseQuery = cx.query()?;
	let mut scopes = cx.common_scopes();
	if let Some(id) = &query.department_id {
		scopes.push(cx.department_scope(id).await?);
	}
	let now = cx.now_ms();
	let (mut limits, mut longest) = (vec![], None::<UsedUp>);
	for scope in scopes {
		let meter = cx.meter(&scope.key).await?;
		let period = scope.period_ms;
		for kind in Kind::ALL {
			let Some(most) = scope.most(kind) else { continue };
			let (reason, used) = (kind.reason(scope.daily), meter.used(kind, now, period));
			let stop = (used >= most).then(|| UsedUp { reason, until_ms: meter.room_at(kind, most, now, period) });
			limits.push(PeriodLimit {
				reason,
				department_id: scope.department_id.clone(),
				period_seconds: u32::try_from(period / 1000).unwrap_or(u32::MAX),
				limit: most,
				used: (sees_spend || matches!(kind, Kind::Runs)).then_some(used),
				used_up: stop.is_some(),
				next_room_at: meter.next_room_at(kind, now, period).and_then(moment),
				resets_at: stop.as_ref().and_then(UsedUp::resets_at),
			});
			if let Some(stop) = stop
				&& longest.as_ref().is_none_or(|old| stop.lasts_longer_than(old))
			{
				longest = Some(stop);
			}
		}
	}
	let resets_at = longest.as_ref().and_then(UsedUp::resets_at);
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
	async fn scopes(&mut self, item: Option<&WorkItem>) -> Result<Vec<Scope>, Fault> {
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
			if scope.runs.is_some() || scope.spend.is_some() {
				scopes.push(Scope { item: Some(item), ..scope });
			}
			at = match &parent {
				Some(parent) => Some(self.item(parent).await?.item.bare()),
				None => None,
			};
		}
		Ok(scopes)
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
	pub async fn charge(&mut self, item: Option<&WorkItem>, runs: u64, spend: u64) -> Result<(), Fault> {
		if runs == 0 && spend == 0 {
			return Ok(());
		}
		let now = self.now_ms();
		for scope in self.scopes(item).await? {
			let period = scope.period_ms;
			let mut meter = self.meter(&scope.key).await?.clone();
			let before = Kind::ALL.map(|kind| meter.used(kind, now, period));
			meter.add(runs, spend, now, period);
			for (kind, before) in Kind::ALL.into_iter().zip(before) {
				let Some(most) = scope.most(kind) else { continue };
				if before >= most || meter.used(kind, now, period) < most {
					continue;
				}
				meter.sweep = Some(String::new());
				let name = word(kind.reason(scope.daily));
				// Room comes back in parts, and people hear of it once for each period.
				if meter.told.get(&name).is_some_and(|told| told.most == most && told.at_ms + period > now) {
					continue;
				}
				meter.told.insert(name, Told { most, at_ms: now });
				let resets_at = meter.room_at(kind, most, now, period).map(|at| self.after_ms(at - now));
				let body = LimitUsedUp {
					reason: kind.reason(scope.daily),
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
			let period = scope.period_ms;
			for kind in Kind::ALL {
				let Some(most) = doc.map_or_else(|| scope.most(kind), |doc| scope.most_for(kind, doc)) else {
					continue;
				};
				if meter.used(kind, now, period) < most {
					continue;
				}
				let until_ms = meter.room_at(kind, most, now, period);
				let new = UsedUp { reason: kind.reason(scope.daily), until_ms };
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
			let Some(most) = scope.most_for(Kind::Spend, doc) else { continue };
			if self.meter(&scope.key).await?.used(Kind::Spend, now, scope.period_ms) >= most {
				return Ok(Some(Kind::Spend.reason(scope.daily)));
			}
		}
		Ok(None)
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
		assert!(meter.parts.len() <= PARTS as usize + 1, "{} parts", meter.parts.len());
	}

	#[test]
	fn a_limit_of_nothing_never_has_room() {
		let meter = meter();
		assert_eq!(meter.used(Kind::Spend, 5, 60_000), 0);
		assert_eq!(meter.room_at(Kind::Spend, 0, 5, 60_000), None);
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
