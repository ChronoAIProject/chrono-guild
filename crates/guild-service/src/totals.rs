//! What was used on each day, for the workspace, each department, each root and each agent.
//!
//! The numbers change in the transaction that starts the run or stores the report, like the meters of the
//! limits. That transaction writes the workspace document anyway, so counting adds no conflict of its own.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{common::*, ids::*, usage::*, work::WorkItem};
use serde::{Deserialize, Serialize};

use crate::{
	cx::{Cx, Reply, open_cursor, seal_cursor},
	docs::*,
	fault::Fault,
	org::forbidden,
	store::{Doc, Query, Scalar},
	views::reads_all,
};

/// Whole months that stay after the current one.
const MONTHS_KEPT: i32 = 13;
/// With more, only owners and admins see the spend.
const MOST_SPENDERS: usize = 100;
/// 92 days can touch this many.
const MOST_MONTHS: usize = 5;

/// What one of them used in one month.
#[derive(Clone, Serialize, Deserialize)]
pub struct TotalDoc {
	pub workspace_id: WorkspaceId,
	by: UsageBy,
	id: String,
	/// The first day of the month.
	month: Date,
	days: BTreeMap<i8, Amount>,
	/// Who caused it. None if there are too many to name.
	spenders: Option<BTreeSet<String>>,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Amount {
	runs: u64,
	unknown: u64,
	input: u64,
	output: u64,
	spend: u64,
}

/// Where a run of an agent was counted, until its cost is known.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Counted {
	on: Date,
	department_id: Option<DepartmentId>,
}

impl TotalDoc {
	pub fn key_of(&self) -> String {
		within(&self.workspace_id, format_args!("{}/{}/{}", word(self.by), self.id, month_name(self.month)))
	}

	pub fn month_key(&self) -> String {
		month_key(&self.workspace_id, self.by, self.month)
	}

	pub fn expires(&self) -> Scalar {
		let end = self.month.0.saturating_add(jiff::Span::new().months(MONTHS_KEPT + 1));
		Scalar::Time(start_of(end).as_millisecond())
	}
}

fn month_key(workspace: &WorkspaceId, by: UsageBy, month: Date) -> String {
	within(workspace, format_args!("{}/{}", word(by), month_name(month)))
}

fn month_name(month: Date) -> String {
	month.0.strftime("%Y-%m").to_string()
}

fn start_of(day: jiff::civil::Date) -> jiff::Timestamp {
	jiff::tz::TimeZone::UTC.to_timestamp(day.at(0, 0, 0, 0)).unwrap_or(jiff::Timestamp::MAX)
}

impl Cx<'_> {
	pub(crate) fn today(&self) -> Date {
		Date(jiff::tz::TimeZone::UTC.to_datetime(self.time().0).date())
	}

	/// Counts a run, or an ask that starts an agent. Keep what it returns until the cost is known. The caller stores
	/// the work item.
	pub async fn count_start(&mut self, mut item: Option<&mut WorkItem>, by: &Party) -> Result<Counted, Fault> {
		self.charge(item.as_deref(), 1, 0).await?;
		let department_id = item.as_ref().and_then(|item| item.department_id.clone());
		let counted = Counted { on: self.today(), department_id };
		let unknown = u64::from(matches!(by, Party::Agent(_)));
		if let Some(here) = item.as_mut().and_then(|item| item.usage.runs_of_unknown_cost.as_mut()) {
			*here = here.saturating_add(unknown);
		}
		self.tally(&counted, item.as_deref(), by, unknown > 0, |day| {
			day.runs = day.runs.saturating_add(1);
			day.unknown = day.unknown.saturating_add(unknown);
		})
		.await?;
		Ok(counted)
	}

	/// Counts what someone used since the last report. The first spend makes the cost of a run known. The caller
	/// stores the work item.
	pub async fn count_use(
		&mut self,
		mut item: Option<&mut WorkItem>,
		by: &Party,
		used: Usage,
		started: &mut Option<Counted>,
	) -> Result<(), Fault> {
		if used == Usage::default() {
			return Ok(());
		}
		self.charge(item.as_deref(), 0, used.spend_micros).await?;
		if used.spend_micros > 0 {
			self.cost_is_known(item.as_deref_mut(), by, started).await?;
		}
		let department_id = item.as_ref().and_then(|item| item.department_id.clone());
		let now = Counted { on: self.today(), department_id };
		self.tally(&now, item.as_deref(), by, used.spend_micros > 0, |day| {
			day.input = plus(day.input, used.input_tokens);
			day.output = plus(day.output, used.output_tokens);
			day.spend = plus(day.spend, used.spend_micros);
		})
		.await
	}

	pub async fn cost_is_known(
		&mut self,
		mut item: Option<&mut WorkItem>,
		by: &Party,
		started: &mut Option<Counted>,
	) -> Result<(), Fault> {
		let Some(started) = started.take() else { return Ok(()) };
		if let Some(here) = item.as_mut().and_then(|item| item.usage.runs_of_unknown_cost.as_mut()) {
			*here = here.saturating_sub(1);
		}
		self.tally(&started, item.as_deref(), by, true, |day| day.unknown = day.unknown.saturating_sub(1)).await
	}

	async fn tally(
		&mut self,
		counted: &Counted,
		item: Option<&WorkItem>,
		by: &Party,
		is_spender: bool,
		change: impl Fn(&mut Amount),
	) -> Result<(), Fault> {
		let now = self.time();
		self.change_workspace().counted_since.get_or_insert(now);
		let workspace_id = self.workspace_id();
		let agent = if let Party::Agent(id) = by { Some(id.to_string()) } else { None };
		let rows = [
			(UsageBy::Workspace, Some(workspace_id.to_string())),
			(UsageBy::Department, counted.department_id.as_ref().map(ToString::to_string)),
			(UsageBy::Root, item.map(|item| item.root_id.to_string())),
			(UsageBy::Agent, agent),
		];
		let new = |(by, id): (UsageBy, Option<String>)| {
			Some(TotalDoc {
				workspace_id: workspace_id.clone(),
				by,
				id: id?,
				month: Date(counted.on.0.first_of_month()),
				days: BTreeMap::new(),
				spenders: Some(BTreeSet::new()),
			})
		};
		let totals: Vec<TotalDoc> = rows.into_iter().filter_map(new).collect();
		self.tx.load::<TotalDoc>(totals.iter().map(Doc::key)).await?;
		for mut total in totals {
			if let Some(stored) = self.tx.get(&total.key()).await? {
				total = stored;
			}
			change(total.days.entry(counted.on.0.day()).or_default());
			if is_spender {
				total.note_spender(party_id(by));
			}
			self.tx.put(&total).await?;
		}
		Ok(())
	}

	/// Since when the counts have everything.
	fn counted_since(&self) -> Timestamp {
		let kept = self.today().0.first_of_month().saturating_sub(jiff::Span::new().months(MONTHS_KEPT));
		self.workspace().counted_since.unwrap_or(self.time()).max(Timestamp(start_of(kept)))
	}

	/// What was spent under each of these roots, without a look at the work, because its results can be large.
	/// A root that began before the counts is missing here.
	pub async fn counted_spend(&mut self, roots: &BTreeSet<WorkItemId>) -> Result<BTreeMap<WorkItemId, u64>, Fault> {
		let workspace_id = self.workspace_id();
		self.tx.load::<ItemDoc>(roots.iter().map(|id| within(&workspace_id, id))).await?;
		let since = self.counted_since();
		let mut keys: Vec<(&WorkItemId, String)> = vec![];
		let mut spent = BTreeMap::new();
		for id in roots {
			let root: Option<ItemDoc> = self.tx.get(&within(&workspace_id, id)).await?;
			let Some(began) = root.map(|root| root.item.created_at).filter(|at| *at >= since) else { continue };
			spent.insert(id.clone(), 0);
			let day = |at: Timestamp| jiff::tz::TimeZone::UTC.to_datetime(at.0).date();
			// The clock of another replica can already be in the next month, or still in the one before.
			let mut month = day(began).saturating_sub(jiff::Span::new().days(1)).first_of_month();
			let last = self.today().0.saturating_add(jiff::Span::new().days(1));
			while month <= last {
				let place = format_args!("{}/{id}/{}", word(UsageBy::Root), month_name(Date(month)));
				keys.push((id, within(&workspace_id, place)));
				month = month.saturating_add(jiff::Span::new().months(1));
			}
		}
		self.tx.load::<TotalDoc>(keys.iter().map(|(_, key)| key.clone())).await?;
		for (id, key) in keys {
			let total: Option<TotalDoc> = self.tx.get(&key).await?;
			let days = total.iter().flat_map(|total| total.days.values());
			let sum = spent.entry(id.clone()).or_default();
			*sum = days.map(|day| day.spend).fold(*sum, u64::saturating_add);
		}
		Ok(spent)
	}
}

pub async fn get_usage(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	if !reads_all(&who) {
		return Err(forbidden("The runtime needs the `workspace_read` scope."));
	}
	let query: UsageQuery = cx.query()?;
	let (from, to) = (query.from.0, query.to.0);
	let days = from.duration_until(to).as_hours() / 24 + 1;
	if days < 1 {
		return Err(Fault::field("to", "is before `from`"));
	}
	if days > MOST_USAGE_DAYS {
		return Err(Fault::field("to", format!("is more than {MOST_USAGE_DAYS} days after `from`")));
	}
	let workspace = cx.workspace_id();
	let mut months = vec![];
	let mut month = from.first_of_month();
	while month <= to {
		months.push(Date(month));
		month = month.saturating_add(jiff::Span::new().months(1));
	}
	debug_assert!(months.len() <= MOST_MONTHS);
	let limit = query.limit.map_or(crate::cx::PAGE, |n| n as usize);
	let after = query.cursor.map(|cursor| open_cursor(&cursor)).transpose()?;
	let find = match &query.id {
		// It has one for each month that is kept.
		Some(id) => Query::default().starting(within(&workspace, format_args!("{}/{id}/", word(query.by)))),
		None => {
			let months = months.iter().map(|month| month_key(&workspace, query.by, *month));
			// Enough to see where the row after the last one begins.
			Query::default().one_of("month", months).after(after).limit(limit * MOST_MONTHS + 1)
		}
	};
	let found: Vec<TotalDoc> = cx.tx.find(find).await?;
	// Each with the key of its last month.
	let mut rows: Vec<(TotalDoc, String)> = vec![];
	let mut more = false;
	for doc in found.into_iter().filter(|doc| months.contains(&doc.month)) {
		if rows.last().is_none_or(|(row, _)| row.id != doc.id) {
			if rows.len() == limit {
				more = true;
				break;
			}
			let empty = TotalDoc { days: BTreeMap::new(), spenders: Some(BTreeSet::new()), ..doc.clone() };
			rows.push((empty, String::new()));
		}
		if let Some((row, key)) = rows.last_mut() {
			*key = doc.key();
			row.join(doc, from, to);
		}
	}
	let next_cursor = rows.last().filter(|_| more).map(|(_, key)| seal_cursor(key));
	let names = cx.names(query.by, rows.iter().map(|(row, _)| row.id.clone())).await?;
	let purse = cx.purse(&who).await?;
	let items = rows.into_iter().filter_map(|(row, _)| {
		// It is all under one day now.
		let used = row.days.into_values().next()?;
		let (name, key) = names.get(&row.id).cloned().unwrap_or_default();
		Some(UsageRow {
			id: row.id,
			name,
			key,
			runs: used.runs,
			runs_of_unknown_cost: used.unknown,
			input_tokens: used.input,
			output_tokens: used.output,
			spend_micros: purse.sees_all(row.spenders.as_ref()).then_some(used.spend),
		})
	});
	Reply::json(200, &UsageReport { items: items.collect(), counted_since: cx.counted_since(), next_cursor })
}

impl TotalDoc {
	fn note_spender(&mut self, id: &str) {
		if let Some(spenders) = &mut self.spenders {
			spenders.insert(id.to_owned());
		}
		self.spenders.take_if(|spenders| spenders.len() > MOST_SPENDERS);
	}

	/// Adds the days that were asked for.
	fn join(&mut self, other: Self, from: jiff::civil::Date, to: jiff::civil::Date) {
		let first = other.month.0;
		for (day, amount) in other.days {
			let wanted = first.with().day(day).build().is_ok_and(|day| (from..=to).contains(&day));
			if !wanted {
				continue;
			}
			let sum = self.days.entry(0).or_default();
			sum.runs = sum.runs.saturating_add(amount.runs);
			sum.unknown = sum.unknown.saturating_add(amount.unknown);
			sum.input = plus(sum.input, amount.input);
			sum.output = plus(sum.output, amount.output);
			sum.spend = plus(sum.spend, amount.spend);
		}
		self.spenders = match (self.spenders.take(), other.spenders) {
			(Some(mut all), Some(more)) => {
				all.extend(more);
				Some(all)
			}
			_ => None,
		};
	}
}

impl Cx<'_> {
	pub(crate) async fn names(
		&mut self,
		by: UsageBy,
		ids: impl Iterator<Item = String>,
	) -> Result<BTreeMap<String, (String, Option<String>)>, Fault> {
		Ok(match by {
			UsageBy::Workspace => {
				let workspace = &self.workspace().workspace;
				BTreeMap::from([(workspace.id.to_string(), (workspace.name.clone(), None))])
			}
			UsageBy::Department => {
				let found = self.load::<DepartmentDoc>(ids).await?.into_values().map(|doc| doc.department);
				found.map(|one| (one.id.to_string(), (one.name, None))).collect()
			}
			UsageBy::Root => {
				let found = self.load::<ItemDoc>(ids).await?.into_values().map(|doc| doc.item.bare());
				found.map(|one| (one.id.to_string(), (one.title, Some(one.key)))).collect()
			}
			UsageBy::Agent => {
				let found = self.load::<AgentDoc>(ids).await?.into_values().map(|doc| doc.agent);
				found.map(|one| (one.id.to_string(), (one.name, None))).collect()
			}
		})
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn too_many_spenders_are_unknown_and_stay_so() {
		let mut total = TotalDoc {
			workspace_id: WorkspaceId::try_from("wsp_00000000000000000000000001".to_owned()).unwrap(),
			by: UsageBy::Workspace,
			id: String::new(),
			month: Date(jiff::civil::date(2026, 12, 1)),
			days: BTreeMap::new(),
			spenders: Some(BTreeSet::new()),
		};
		for n in 0..MOST_SPENDERS {
			total.note_spender(&n.to_string());
		}
		assert_eq!(total.spenders.as_ref().map(BTreeSet::len), Some(MOST_SPENDERS));
		total.note_spender("0");
		assert!(total.spenders.is_some(), "it is no new one");
		total.note_spender("one more");
		assert!(total.spenders.is_none());
		total.note_spender("0");
		assert!(total.spenders.is_none(), "the others are forgotten, so nobody can say that this is all");
	}
}
