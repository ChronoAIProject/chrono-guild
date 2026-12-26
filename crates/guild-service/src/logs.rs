//! What an agent did during a run, line by line. It is apart from the run and from the order of events,
//! so a long log slows down nothing else.

use guild_contract::{ask::StopReason, work::*};

use crate::{
	cx::{Cx, Reply},
	docs::*,
	fault::{Fault, not_found},
	store::Query,
	streams::Opening,
	work::at_limit,
};

/// The most entries in one request.
const AT_ONCE: u64 = 100;
/// For one run.
const MOST_ENTRIES: u64 = 10_000;
const MOST_BYTES: u64 = 10_000_000;
/// How long a runtime can still bring the last lines of a run that ended.
const LATE_SECONDS: i64 = 60;
/// One stored part can hold 800 kB and more.
const PARTS_AT_ONCE: usize = 8;
/// An answer stops growing here.
const ENOUGH_BYTES: usize = 1 << 20;

impl Cx<'_> {
	/// The next lines of the run in the path that the caller may see, and whether the run is over.
	pub async fn log_after(&mut self, after: u64, limit: usize) -> Result<(LogSlice, bool), Fault> {
		let who = self.enter().await?;
		let run = self.run(&self.path_id("run_id")?).await?;
		let item = self.item(&run.run.work_item_id).await?;
		if !self.may_see(&who, &item).await? {
			return Err(not_found());
		}
		let workspace = self.workspace_id();
		let key = within(&workspace, &run.run.id);
		let end = self.tx.get::<LogEndDoc>(&key).await?.map_or(0, |end| end.through);
		let mut slice = LogSlice { items: vec![], through: after, more: false };
		// A part that starts earlier has nothing after this position.
		let mut last = Some(LogDoc::key_at(&workspace, &run.run.id, after.saturating_sub(AT_ONCE)));
		let mut bytes = 0;
		'parts: while slice.through < end && limit > 0 {
			let query = Query::default().starting(format!("{key}/")).after(last).limit(PARTS_AT_ONCE);
			let parts: Vec<LogDoc> = self.tx.find(query).await?;
			let Some(part) = parts.last() else { break };
			last = Some(LogDoc::key_at(&workspace, &run.run.id, part.first));
			for entry in parts.into_iter().flat_map(|part| part.entries).filter(|entry| entry.number > after) {
				if slice.items.len() == limit || bytes >= ENOUGH_BYTES {
					break 'parts;
				}
				bytes += entry.text.len();
				slice.through = entry.number;
				slice.items.push(entry);
			}
		}
		slice.more = slice.through < end;
		Ok((slice, run.run.state != RunState::Active))
	}
}

pub async fn append_run_log(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let run = cx.held_until(LATE_SECONDS).await?.1;
	let mut wanted: AppendLog = cx.body()?;
	let key = within(&run.workspace_id, &run.run.id);
	let end: Option<LogEndDoc> = cx.tx.get(&key).await?;
	let mut end = end.unwrap_or_else(|| LogEndDoc {
		workspace_id: run.workspace_id.clone(),
		run_id: run.run.id.clone(),
		through: 0,
		bytes: 0,
	});
	wanted.entries.sort_by_key(|entry| entry.number);
	let first = end.through + 1;
	let mut entries = Vec::new();
	for entry in wanted.entries {
		if entry.number == end.through + 1 {
			end.through += 1;
			end.bytes += (entry.text.len() + entry.tool.as_ref().map_or(0, String::len)) as u64;
			entries.push(entry);
		}
	}
	if !entries.is_empty() {
		if end.through > MOST_ENTRIES || end.bytes > MOST_BYTES {
			return Err(Fault::Refused(at_limit("The log of this run is full.", StopReason::RunLog)));
		}
		cx.tx.put(&end).await?;
		let holder = party_id(&run.run.holder).to_owned();
		cx.tx
			.put(&LogDoc { workspace_id: run.workspace_id, run_id: run.run.id.clone(), holder, first, entries })
			.await?;
		cx.told.insert(run.run.id.to_string());
	}
	Reply::json(200, &LogPosition { stored_through: end.through })
}

pub async fn list_run_log(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let query: LogQuery = cx.query()?;
	let limit = query.limit.unwrap_or(100) as usize;
	let (slice, _) = cx.log_after(query.after.unwrap_or(0), limit).await?;
	Reply::json(200, &slice)
}

pub async fn stream_run_log(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let after = cx.header("last-event-id").map(str::parse).transpose();
	let after = after.map_err(|_| Fault::field("Last-Event-ID", "is not the number of a log entry"))?.unwrap_or(0);
	cx.log_after(after, 0).await?;
	Ok(Reply::stream(Opening::Log { id: cx.path_id("run_id")?, after }))
}
