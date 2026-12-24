//! Long queues. A request looks at the first work items of a queue in its own transaction. What is left is
//! looked at in the background, in steps, so that no queue is ever too long for a request.

use serde::{Deserialize, Serialize};

use crate::{
	app::Shared,
	background::{in_time, own, report},
	cx::Cx,
	docs::*,
	fault::Fault,
	store::{Doc, Query},
};
use guild_contract::{ids::WorkspaceId, runtime::AgentState};

/// So many work items at most are looked at in one transaction because of a queue.
pub const AT_ONCE: usize = 100;

/// The rest of a queue that somebody still has to look at.
#[derive(Clone, Serialize, Deserialize)]
pub struct QueueDoc {
	pub workspace_id: WorkspaceId,
	/// The agent, the person or the department.
	pub of: String,
	/// The last work item that was looked at. None to begin at the start.
	pub after: Option<String>,
	/// Set if whoever had the queue is gone, so that the work goes to someone else. It is the reason.
	pub gone: Option<String>,
}

impl Cx<'_> {
	/// The queue of an agent, a person or a department.
	pub async fn recheck_queue_of(&mut self, whose: &str) -> Result<(), Fault> {
		self.recheck_queue_after(whose, None).await
	}

	async fn recheck_queue_after(&mut self, whose: &str, after: Option<String>) -> Result<(), Fault> {
		let room = AT_ONCE.saturating_sub(self.recheck.len());
		let queued = Query::default().is("queued_for", whose).after(after.clone()).limit(room + 1);
		let mut queued: Vec<ItemDoc> = self.tx.find(queued).await?;
		let more = queued.len() > room;
		queued.truncate(room);
		self.recheck.extend(queued.iter().map(Doc::key));
		if more {
			let after = queued.last().map(Doc::key).or(after);
			let mut doc = self.rest_of_queue(whose).await?;
			doc.after = after;
			self.tx.put(&doc).await?;
		}
		Ok(())
	}

	/// Takes the open work away from an agent or a person who is gone.
	pub async fn empty_queue_of(&mut self, whose: &str, why: &str) -> Result<(), Fault> {
		let room = AT_ONCE.saturating_sub(self.taken_away);
		let open = Query::default().is("assignee", whose).is("open", 1).limit(room + 1);
		let mut open: Vec<ItemDoc> = self.tx.find(open).await?;
		let more = open.len() > room;
		open.truncate(room);
		self.taken_away += open.len();
		self.take_away(open, why).await?;
		if more {
			let mut doc = self.rest_of_queue(whose).await?;
			doc.gone = Some(why.to_owned());
			self.tx.put(&doc).await?;
		}
		Ok(())
	}

	async fn rest_of_queue(&mut self, whose: &str) -> Result<QueueDoc, Fault> {
		let workspace_id = self.workspace_id();
		let rest: Option<QueueDoc> = self.tx.get(&within(&workspace_id, whose)).await?;
		Ok(rest.unwrap_or_else(|| QueueDoc { workspace_id, of: whose.to_owned(), after: None, gone: None }))
	}

	/// Whether the offers of this work item may be out of date, because a queue that it is in is not done.
	pub async fn waits_for_a_look(&mut self, doc: &ItemDoc) -> Result<bool, Fault> {
		let workspace = self.workspace_id();
		for whose in doc.queued_for() {
			if self.tx.get::<QueueDoc>(&within(&workspace, whose)).await?.is_some() {
				return Ok(true);
			}
		}
		Ok(false)
	}

	/// They can be back before all of their work was taken away. Then they keep the rest.
	async fn is_gone(&mut self, whose: &str) -> Result<bool, Fault> {
		let agent: Option<AgentDoc> = self.tx.get(&within(&self.workspace_id(), whose)).await?;
		if let Some(doc) = agent {
			return Ok(doc.agent.state == AgentState::Archived);
		}
		let members: Vec<MemberDoc> = self.tx.find(Query::default().is("id", whose)).await?;
		Ok(members.iter().all(|doc| !doc.member.active))
	}
}

pub async fn go_on(app: &Shared) -> Result<(), Fault> {
	let mut look = Cx::begin(app, None).await?;
	let due: Vec<QueueDoc> = in_time(look.tx.find(own(app, Query::default().is("due", 1)).limit(AT_ONCE))).await?;
	drop(look);
	for seen in due {
		report("queue", in_time(step(app, &seen)).await);
	}
	Ok(())
}

async fn step(app: &Shared, seen: &QueueDoc) -> Result<(), Fault> {
	let _turn = app.turns.take(seen.workspace_id.as_str()).await;
	let mut cx = Cx::begin(app, None).await?;
	cx.load_workspace(seen.workspace_id.as_str()).await?;
	let Some(rest) = cx.tx.get::<QueueDoc>(&seen.key()).await? else { return Ok(()) };
	cx.tx.delete::<QueueDoc>(&seen.key());
	match &rest.gone {
		Some(why) if cx.is_gone(&rest.of).await? => cx.empty_queue_of(&rest.of, why).await?,
		Some(_) => cx.recheck_queue_of(&rest.of).await?,
		None => cx.recheck_queue_after(&rest.of, rest.after).await?,
	}
	cx.commit().await
}
