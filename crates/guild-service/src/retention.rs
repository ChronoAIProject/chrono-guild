//! Deletes events and audit records when they are a year old, and what says how far a run was after 30 days. An
//! event stays longer while a connected runtime still has to receive it.

use std::{
	collections::{BTreeMap, BTreeSet},
	time::Duration,
};

use guild_contract::{
	ids::{AuditId, RuntimeId},
	inbox::InboxReason,
};
use guild_valkey::{SHARDS, shard_of};

use crate::{
	app::Shared,
	background::{drained, in_time, interval, report},
	cx::Cx,
	docs::*,
	fault::Fault,
	store::{Doc, Query},
	vault::first_id,
};

const DAY_MS: i64 = 86_400_000;
const KEPT_MS: i64 = 365 * DAY_MS;
const PROGRESS_KEPT_MS: i64 = 30 * DAY_MS;
const PROGRESS: &str = "run.progressed";
const LOOK: Duration = Duration::from_secs(3600);
/// How soon it sees that another replica's share became its own, and tries again what did not work.
const AGAIN: Duration = Duration::from_secs(5);
const AT_ONCE: usize = 200;
/// Requests go first.
const BREATH: Duration = Duration::from_millis(20);
/// The deletion of old audit records belongs to no workspace, so it goes with this shard.
const AUDIT_SHARD: u8 = 0;

/// For each shard that was looked at in this hour, how many connections keep old events there.
type Looked = BTreeMap<u8, usize>;

pub async fn watch(app: Shared) {
	let mut draining = app.draining.subscribe();
	tokio::select! {
		() = app.keys.ready() => {}
		() = drained(&mut draining) => return,
	}
	let mut look = interval(LOOK);
	let mut again = interval(AGAIN);
	let mut looked = Looked::new();
	loop {
		tokio::select! {
			biased;
			() = drained(&mut draining) => return,
			_ = look.tick() => looked.clear(),
			_ = again.tick() => {}
		}
		let held = app.shards.held().unwrap_or_else(|| (0..SHARDS).collect());
		let due: BTreeSet<u8> = held.iter().copied().filter(|shard| !looked.contains_key(shard)).collect();
		if due.is_empty() {
			continue;
		}
		// What one step does is done, so it may stop anywhere.
		tokio::select! {
			found = look_at(&app, &due) => looked.extend(found),
			() = drained(&mut draining) => return,
		}
		let holding: usize = held.iter().filter_map(|shard| looked.get(shard)).sum();
		metrics::gauge!("guild_connections_holding_events").set(holding as f64);
	}
}

/// Returns the shards that need no other look in this hour.
async fn look_at(app: &Shared, due: &BTreeSet<u8>) -> Looked {
	let mut looked: Looked = due.iter().map(|shard| (*shard, 0)).collect();
	let mut failed = BTreeSet::new();
	if due.contains(&AUDIT_SHARD)
		&& let Err(fault) = audit(app).await
	{
		failed.extend(passes(&fault).then_some(AUDIT_SHARD));
		report("old audit records", Err(fault));
	}
	let mut last: Option<String> = None;
	loop {
		let next = async {
			let mut look = app.store.look().await?;
			look.find::<WorkspaceDoc>(Query::default().after(last.clone()).limit(AT_ONCE)).await
		};
		let workspaces = match in_time(next).await {
			Ok(workspaces) => workspaces,
			Err(fault) => {
				report("old events", Err(fault));
				return Looked::new();
			}
		};
		for id in workspaces.iter().map(Doc::key) {
			let shard = shard_of(&id);
			let Some(holding) = looked.get_mut(&shard) else { continue };
			match events(app, &id).await {
				Ok(held) => *holding += held,
				Err(fault) => {
					failed.extend(passes(&fault).then_some(shard));
					report("old events", Err(fault));
				}
			}
		}
		last = workspaces.last().map(Doc::key);
		if workspaces.len() < AT_ONCE {
			break;
		}
	}
	looked.retain(|shard, _| !failed.contains(shard));
	looked
}

/// Whether it can work a moment later. Someone else may just write the same records.
fn passes(fault: &Fault) -> bool {
	matches!(fault, Fault::Conflict | Fault::Unreachable)
}

/// Returns how many connections keep old events here.
async fn events(app: &Shared, workspace: &str) -> Result<usize, Fault> {
	loop {
		let step = in_time(some_events(app, workspace)).await?;
		if !step.more {
			return Ok(step.holding);
		}
		tokio::time::sleep(BREATH).await;
	}
}

struct Step {
	more: bool,
	holding: usize,
}

async fn some_events(app: &Shared, workspace: &str) -> Result<Step, Fault> {
	let mut cx = Cx::begin(app, None).await?;
	cx.load_workspace(workspace).await?;
	let mut kept = cx.kept().await?;
	let from = Some(within(&kept.workspace_id, String::from(kept.gone)));
	let every = || Query::default().starting(format!("{workspace}/")).after(from.clone());
	let mut found = cx.older(every, KEPT_MS).await?;
	let all_go = !found.is_empty();
	if !all_go {
		let progress = || every().is("type", within(&kept.workspace_id, PROGRESS));
		found = cx.older(progress, PROGRESS_KEPT_MS).await?;
	}
	if found.is_empty() && kept.held_by.is_empty() {
		return Ok(Step { more: false, holding: 0 });
	}
	let connections: Vec<ConnectionDoc> = cx.tx.find(Query::default().starting(format!("{workspace}/"))).await?;
	let mut held_by = BTreeSet::new();
	let mut last = u64::MAX;
	for doc in connections.iter().filter(|doc| doc.connected) {
		if cx.holds_old_events(doc).await? {
			held_by.insert(doc.connection.runtime_id.clone());
		}
		last = last.min(doc.connection.acknowledged.get());
	}
	let old: Vec<_> = found.iter().take_while(|doc| doc.event.sequence.get() <= last).collect();
	let (count, holding) = (old.len(), held_by.len());
	for doc in &old {
		cx.tx.delete::<EventDoc>(&doc.key());
	}
	if let Some(doc) = old.last().filter(|_| all_go) {
		kept.gone = doc.event.sequence;
		// A runtime that is no longer connected keeps nothing. It goes on with what is left for it.
		for mut doc in connections.into_iter().filter(|doc| !doc.connected && doc.closing.is_some()) {
			if doc.connection.acknowledged < kept.gone {
				doc.connection.acknowledged = kept.gone;
				doc.closing = doc.closing.filter(|last| *last > kept.gone);
				doc.batch = None;
				cx.tx.put(&doc).await?;
			}
		}
	}
	let new: Vec<RuntimeId> = held_by.difference(&kept.held_by).cloned().collect();
	for runtime in &new {
		tracing::warn!(workspace, %runtime, "a runtime does not take its events, so old ones are kept for it");
		cx.tell_admins(InboxReason::EventsHeld, Some(runtime)).await?;
	}
	if count > 0 || kept.held_by != held_by {
		kept.held_by = held_by;
		kept.writes += 1;
		cx.tx.put(&kept).await?;
		cx.commit().await?;
		metrics::counter!("guild_events_deleted_total").increment(count as u64);
	}
	Ok(Step { more: count > 0, holding })
}

impl Cx<'_> {
	fn is_older(&self, doc: &EventDoc, ms: i64) -> bool {
		doc.event.time.0.as_millisecond() < self.now_ms() - ms
	}

	/// The first events that this finds, as far as they are older than this. Mostly none is, so it asks for one.
	async fn older(&mut self, events: impl Fn() -> Query, ms: i64) -> Result<Vec<EventDoc>, Fault> {
		let first: Vec<EventDoc> = self.tx.find(events().limit(1)).await?;
		if !first.first().is_some_and(|doc| self.is_older(doc, ms)) {
			return Ok(vec![]);
		}
		let mut found: Vec<EventDoc> = self.tx.find(events().limit(AT_ONCE)).await?;
		found.truncate(found.iter().take_while(|doc| self.is_older(doc, ms)).count());
		Ok(found)
	}

	/// Whether the next event that the runtime has to receive is past its time.
	pub async fn holds_old_events(&mut self, doc: &ConnectionDoc) -> Result<bool, Fault> {
		let workspace = &doc.connection.workspace_id;
		let position = within(workspace, String::from(doc.connection.acknowledged));
		let next = Query::default().starting(format!("{workspace}/")).after(Some(position)).limit(1);
		let next: Vec<EventDoc> = self.tx.find(next).await?;
		Ok(next.first().is_some_and(|event| self.is_older(event, KEPT_MS)))
	}
}

async fn audit(app: &Shared) -> Result<(), Fault> {
	while in_time(some_audit(app)).await? == AT_ONCE {
		tokio::time::sleep(BREATH).await;
	}
	Ok(())
}

async fn some_audit(app: &Shared) -> Result<usize, Fault> {
	let limit = jiff::Timestamp::now() - jiff::SignedDuration::from_millis(KEPT_MS);
	let limit: AuditId = first_id(limit);
	let mut tx = app.store.begin().await?;
	let old: Vec<AuditDoc> = tx.find(Query::default().after(Some(limit.to_string())).newest(AT_ONCE)).await?;
	for doc in &old {
		tx.delete::<AuditDoc>(&doc.key());
	}
	if !old.is_empty() {
		tx.commit().await?;
	}
	Ok(old.len())
}
