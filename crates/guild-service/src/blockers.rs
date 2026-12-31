//! Work that waits for other work. However many wait for one work item, closing it takes no longer. The request looks
//! at the first of them, and the background work at the rest in steps.
//!
//! Until a step has reached one, the blocker still counts as open for it. So nobody can start it earlier, and it hears
//! once, in its own order.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{
	common::Actor,
	error::ErrorCode,
	event::{BlockersChanged, EventBody},
	ids::WorkItemId,
	lifecycle::Status,
};
use serde::{Deserialize, Serialize};
use tokio::time::{Duration, Instant};

use crate::{
	app::Shared,
	background::in_time,
	cx::{Cx, ENOUGH_BYTES},
	docs::*,
	fault::{Fault, refuse},
	queues::AT_ONCE,
	store::{Part, Query},
};

/// How many open work items a chain of blockers and children can have.
const MAX_CHAIN: usize = 1000;
/// One work item goes on for so long before others get a turn.
const LONGEST_TURN: Duration = Duration::from_secs(2);

/// How far those that wait for a closed work item have heard of it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Telling {
	/// The key of the last one that has, or empty if none has heard yet.
	pub after: String,
	/// Whoever closed it.
	pub by: Actor,
}

impl ItemDoc {
	/// The status, as it counts for this one that waits for it. None while it has not heard of the end.
	pub fn end_for(&self, waiting: &Self) -> Option<Status> {
		let heard = self.telling.as_ref().is_none_or(|telling| crate::store::Doc::key(waiting) <= telling.after);
		Some(self.item.status).filter(|status| status.is_terminal() && heard)
	}
}

impl Cx<'_> {
	/// How many blockers have not completed.
	pub async fn open_blockers(&mut self, doc: &ItemDoc) -> Result<u32, Fault> {
		let mut open = 0;
		for id in &doc.item.blocked_by {
			open += u32::from(self.item(id).await?.end_for(doc) != Some(Status::Completed));
		}
		Ok(open)
	}

	/// The work item was closed a moment ago, or a step before this one did not reach all that wait for it.
	pub async fn tell_waiting(&mut self, closed: &mut ItemDoc, after: Option<String>) -> Result<(), Fault> {
		// Also one from an earlier end, if somebody started it again before all had heard of that.
		if closed.telling.take().is_some() {
			self.tx.put(closed).await?;
		}
		let room = AT_ONCE.saturating_sub(self.told_waiting);
		let left = ENOUGH_BYTES.saturating_sub(self.waiting_bytes);
		let waiting = Query::default().is("blocker", closed.item.id.as_str()).after(after.clone());
		let Part { docs, bytes, next } = if room == 0 || left == 0 {
			if self.tx.keys_of::<ItemDoc>(waiting.limit(1)).await?.is_empty() {
				return Ok(());
			}
			Part { docs: vec![], bytes: 0, next: Some(after.unwrap_or_default()) }
		} else {
			self.tx.find_part::<ItemDoc>(waiting.limit(room), left).await?
		};
		self.told_waiting += if next.is_some() { room } else { docs.len() };
		self.waiting_bytes += bytes;
		for doc in &docs {
			self.recheck.insert(crate::store::Doc::key(doc));
			if closed.item.status == Status::Completed && !doc.item.status.is_terminal() {
				let (work_item, open) = (Self::state_of(&doc.item), self.open_blockers(doc).await?);
				let body = BlockersChanged { work_item, added: vec![], removed: vec![], open };
				self.emit_about(doc, EventBody::WorkItemBlockersChanged(body)).await?;
			}
		}
		if let Some(after) = next {
			closed.telling = Some(Telling { after, by: self.actor.clone() });
			self.tx.put(closed).await?;
		}
		Ok(())
	}

	/// Refuses `blocker` if it cannot complete before `waiting` does. A work item waits for its blockers and for its
	/// open children.
	pub async fn no_loop(&mut self, blocker: &WorkItemId, waiting: &WorkItemId) -> Result<(), Fault> {
		let workspace = self.workspace_id();
		let (mut seen, mut open) = (BTreeSet::new(), 0);
		let mut next = BTreeSet::from([blocker.to_string()]);
		while !next.is_empty() {
			if next.contains(waiting.as_str()) {
				return Err(refuse(ErrorCode::DependencyCycle, "The blocker itself waits for this work."));
			}
			let keys = next.iter().map(|id| within(&workspace, id)).collect();
			let of_level: BTreeMap<String, Vec<String>> =
				self.tx.fields_of::<ItemDoc>(Query::default().among(keys).is("open", 1), "blocker").await?;
			open += of_level.len();
			if open > MAX_CHAIN {
				return Err(refuse(ErrorCode::InvalidState, "Too many work items wait for each other here."));
			}
			seen.append(&mut next);
			let children = Query::default().one_of("parent", of_level.keys().map(|key| id_of(key))).is("open", 1);
			let children = self.tx.keys_of::<ItemDoc>(children).await?;
			next.extend(children.iter().map(|key| id_of(key).to_owned()).chain(of_level.into_values().flatten()));
			next.retain(|id| !seen.contains(id));
		}
		Ok(())
	}
}

/// Tells the next of those that wait for a closed work item.
pub async fn go_on(app: &Shared, key: &str, asks: bool) -> Result<(), Fault> {
	let until = Instant::now() + LONGEST_TURN;
	while in_time(step(app, key, asks)).await? && Instant::now() < until {}
	Ok(())
}

/// Whether there can be more.
async fn step(app: &Shared, key: &str, asks: bool) -> Result<bool, Fault> {
	let _turn = app.turns.take(workspace_of(key)).await;
	let mut cx = Cx::begin(app, None).await?;
	cx.asks = asks;
	cx.load_workspace(workspace_of(key)).await?;
	let Some(mut closed) = cx.tx.get::<ItemDoc>(key).await? else { return Ok(false) };
	let Some(telling) = closed.telling.clone() else { return Ok(false) };
	cx.actor = telling.by;
	cx.tell_waiting(&mut closed, Some(telling.after)).await?;
	let more = closed.telling.is_some();
	cx.commit().await?;
	Ok(more)
}
