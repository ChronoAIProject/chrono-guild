use std::collections::BTreeMap;

use guild_contract::{error::ErrorCode, lifecycle::Status, usage::*};
use serde::Deserialize;

use crate::{
	cx::{Cx, PAGE, Reply, open_cursor, seal_cursor},
	docs::{INDEX_VERSION, ITEMS_WITH_TIMING, ItemDoc, UNATTRIBUTED, within},
	fault::{Fault, refuse, unavailable},
	org::forbidden,
	store::Query,
	views::reads_all,
};

#[derive(Deserialize)]
struct Closed {
	status: Status,
	#[serde(alias = "credited", alias = "department")]
	id: Option<String>,
	started_ms: Option<i64>,
	closed_ms: i64,
}

#[derive(Default)]
struct Group {
	completed: u32,
	failed: u32,
	canceled: u32,
	rejected: u32,
	times: Vec<i64>,
}

impl Group {
	fn count(&mut self, item: Closed) -> Result<(), Fault> {
		match item.status {
			Status::Completed => {
				self.completed += 1;
				if let Some(start) = item.started_ms.filter(|&s| s <= item.closed_ms) {
					self.times.push(item.closed_ms - start);
				}
			}
			Status::Failed => self.failed += 1,
			Status::Canceled => self.canceled += 1,
			Status::Rejected => self.rejected += 1,
			_ => return Err(unavailable("A closed work item has an unknown outcome.")),
		}
		Ok(())
	}

	fn row(mut self, id: String) -> WorkStatsRow {
		let n = self.times.len();
		let (mean_ms, median_ms) = if n == 0 {
			(None, None)
		} else {
			self.times.sort_unstable();
			let sum: i64 = self.times.iter().sum();
			let middle = self.times[(n - 1) / 2] + self.times[n / 2];
			(Some(sum as f64 / n as f64), Some(middle as f64 / 2.0))
		};
		WorkStatsRow {
			id,
			name: String::new(),
			completed: self.completed,
			timed: n as u32,
			failed: self.failed,
			canceled: self.canceled,
			rejected: self.rejected,
			mean_ms,
			median_ms,
		}
	}
}

fn dates(query: &WorkStatsQuery, today: Date) -> Result<(i64, i64), Fault> {
	let (from, to) = match (query.all.unwrap_or(false), query.from, query.to) {
		(true, None, None) => return Ok((i64::MIN, i64::MAX)),
		(true, _, _) => return Err(Fault::field("all", "cannot be combined with dates")),
		(false, None, None) => (today.0.saturating_sub(jiff::Span::new().days(6)), today.0),
		(false, Some(from), Some(to)) if from <= to => (from.0, to.0),
		(false, Some(_), Some(_)) => return Err(Fault::field("to", "is before `from`")),
		(false, None, _) => return Err(Fault::field("from", "is required with `to`")),
		(false, _, None) => return Err(Fault::field("to", "is required with `from`")),
	};
	let midnight = |day: jiff::civil::Date, field| {
		jiff::tz::TimeZone::UTC
			.to_timestamp(day.at(0, 0, 0, 0))
			.map(|t| t.as_millisecond())
			.map_err(|_| Fault::field(field, "is outside the range of timestamps"))
	};
	Ok((midnight(from, "from")?, midnight(to, "to")? + 86_399_999))
}

pub async fn get_work_stats(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	if !reads_all(&who) {
		return Err(forbidden("The runtime needs the `workspace_read` scope."));
	}
	let query: WorkStatsQuery = cx.query()?;
	let (from, to) = dates(&query, cx.today())?;
	let (field, group, by, prefix) = match query.by {
		WorkStatsBy::Agent => ("credited", "closed_agent", UsageBy::Agent, "agt_"),
		WorkStatsBy::Department => ("department", "closed_department", UsageBy::Department, "dep_"),
	};
	let workspace = cx.workspace_id();
	let limit = query.limit.map_or(PAGE, |n| n as usize);
	let cursor = query.cursor.as_deref().map(open_cursor).transpose()?;
	let find = match query.id.as_deref() {
		None => Query::default().is("workspace", workspace.as_str()),
		Some(id) if id == UNATTRIBUTED || id.starts_with(prefix) => Query::default().is(group, within(&workspace, id)),
		Some(_) => return Err(Fault::field("id", "does not match `by`")),
	}
	.between("closed_ms", from, to);
	let old = Query::default().before(INDEX_VERSION, ITEMS_WITH_TIMING).starting(workspace.as_str()).limit(1);
	if !cx.app.work_stats || !cx.tx.keys_of::<ItemDoc>(old).await?.is_empty() {
		return Err(unavailable("The work report is not ready. Try again after the upgrade."));
	}
	let fields = ["status", field, "started_ms", "closed_ms"];
	let items = cx.tx.project::<ItemDoc, Closed>(&find.limit(MOST_WORK_STATS_ITEMS + 1), &fields).await?;
	if items.len() > MOST_WORK_STATS_ITEMS {
		return Err(refuse(ErrorCode::RangeTooLarge, "More than 10,000 tasks match. Ask for fewer days or one id."));
	}
	let mut groups = BTreeMap::<String, Group>::new();
	for mut item in items {
		let id = item.id.take().unwrap_or_else(|| UNATTRIBUTED.into());
		groups.entry(id).or_default().count(item)?;
	}
	let mut rows = groups
		.into_iter()
		.map(|(id, group)| group.row(id))
		.filter(|row| cursor.as_ref().is_none_or(|after| row.id > *after));
	let mut items: Vec<_> = rows.by_ref().take(limit).collect();
	let next_cursor = rows.next().and_then(|_| items.last()).map(|row| seal_cursor(&row.id));
	let ids = items.iter().filter(|row| row.id != UNATTRIBUTED).map(|row| row.id.clone());
	let mut names = cx.names(by, ids).await?;
	for row in &mut items {
		if let Some((name, _)) = names.remove(&row.id) {
			row.name = name;
		}
	}
	Reply::json(200, &WorkStatsReport { items, next_cursor })
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_valid_completions_enter_the_mean_and_median() {
		let mut group = Group::default();
		for started_ms in [None, Some(110), Some(99), Some(20), Some(90)] {
			group.count(Closed { id: None, status: Status::Completed, started_ms, closed_ms: 100 }).unwrap();
		}
		let row = group.row(UNATTRIBUTED.into());
		assert_eq!((row.completed, row.timed), (5, 3));
		assert_eq!((row.mean_ms, row.median_ms), (Some(91.0 / 3.0), Some(10.0)));
	}

	#[test]
	fn the_default_range_includes_today_and_the_six_previous_utc_dates() {
		let today = Date(jiff::civil::date(2028, 3, 1));
		let query = WorkStatsQuery {
			by: WorkStatsBy::Agent,
			all: None,
			from: None,
			to: None,
			id: None,
			limit: None,
			cursor: None,
		};
		let (from, to) = dates(&query, today).unwrap();
		let ms = |utc: &str| utc.parse::<jiff::Timestamp>().unwrap().as_millisecond();
		assert_eq!((from, to), (ms("2028-02-24T00:00:00Z"), ms("2028-03-01T23:59:59.999Z")));
	}
}
