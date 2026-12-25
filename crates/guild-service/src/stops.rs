//! A platform administrator stops all work in one workspace, and can undo that. What would have started
//! meanwhile is stored and begins after the undo.
//!
//! The gate is where a request enters a workspace. Each operation of the contract says whether it passes. Runs
//! end with their next heartbeat or with their lease. The queue is held like at a limit, by the same sweep.

use guild_contract::{common::*, error::ErrorCode, event::EventBody, lifecycle::Cause, org::*, work::*};

use crate::{
	asks::DEFAULT_ESCALATION_SECONDS,
	background::AT_ONCE,
	costs::Costly,
	cx::{Cx, Reply},
	docs::*,
	erasure::need_operator,
	fault::{Fault, refuse},
	org::workspace_changed,
	outage::Seen,
	store::{Doc, Query},
};

/// How often an ask whose time would be over is looked at while the workspace is stopped.
pub const LOOK_AGAIN_MS: i64 = 60_000;

impl Cx<'_> {
	pub fn is_stopped(&self) -> bool {
		self.workspace().workspace.stopped.is_some()
	}

	/// Refuses the request if a stopped workspace does not allow it.
	pub fn may_go_on(&self) -> Result<(), Fault> {
		if self.held_back() {
			let why = "A platform administrator stopped this workspace. Until they end that, nothing starts or changes here. `stopped` in the workspace says why.";
			return Err(refuse(ErrorCode::InvalidState, why).current("stopped"));
		}
		Ok(())
	}

	/// Whether the request is about a stopped workspace that does not allow it. Then its refusal must not be
	/// remembered, because the same request works after the undo.
	pub fn held_back(&self) -> bool {
		self.has_workspace() && self.is_stopped() && !self.call().operation.works_while_stopped()
	}

	/// How long all stops of this workspace were so far.
	fn stopped_ms(&self) -> i64 {
		let doc = self.workspace();
		let now = doc.workspace.stopped.as_ref().map_or(0, |stop| self.now_ms() - stop.at.0.as_millisecond());
		doc.stopped_ms + now
	}

	/// How long nobody could work here so far, because of outages and stops. The difference of two such numbers
	/// is what lies between.
	pub async fn away_ms(&mut self) -> Result<i64, Fault> {
		let outages = crate::outage::read(self).await?;
		Ok(self.away_with(&outages))
	}

	pub fn away_with(&self, outages: &Seen) -> i64 {
		outages.total_ms() + self.stopped_ms()
	}

	/// Ends the run on this work. That is nobody's fault, so it counts as no attempt and no return.
	pub async fn end_for_stop(&mut self, doc: &mut ItemDoc) -> Result<Costly<Run>, Fault> {
		let ended = self.end_run(doc, RunState::Revoked, |_| {}).await?;
		let mut run = self.run(&ended.id).await?;
		run.ended_by_stop = self.workspace().workspace.stopped.as_ref().map(|stop| stop.at);
		self.tx.put(&run).await?;
		doc.ready_ms = 0;
		self.go(doc, Cause::Restart, Some("A platform administrator stopped the workspace.".into())).await?;
		Ok(ended)
	}

	/// Stores why this work is not on offer. Everything else about it is decided after the undo.
	pub async fn hold_for_stop(&mut self, doc: &mut ItemDoc) -> Result<(), Fault> {
		if doc.item.holds == [Hold::Stopped] && doc.candidates.is_empty() && doc.wake_ms.is_none() {
			return Ok(());
		}
		doc.item.holds = vec![Hold::Stopped];
		doc.candidates.clear();
		doc.wake_ms = None;
		self.tx.put(doc).await
	}

	/// Stores an ask that someone has to answer now, and tells them. In a stopped workspace they hear of it
	/// after the undo, and their time begins then.
	pub async fn put_to_them(&mut self, doc: Option<&ItemDoc>, ask: &mut AskDoc) -> Result<(), Fault> {
		ask.untold = self.is_stopped();
		if ask.untold {
			ask.ask.escalates_at = None;
			return self.tx.put(ask).await;
		}
		self.tx.put(ask).await?;
		self.emit_ask(doc, &ask.ask, EventBody::AskCreated).await
	}

	/// Tells of the asks that a stop held back, so many at most. Returns whether there can be more.
	pub async fn tell_held_asks(&mut self) -> Result<bool, Fault> {
		if self.is_stopped() {
			return Ok(false);
		}
		let held = Query::default().is("untold", self.workspace_id().as_str()).limit(AT_ONCE);
		let held: Vec<AskDoc> = self.tx.find(held).await?;
		let away = if held.is_empty() { 0 } else { self.away_ms().await? };
		let more = held.len() == AT_ONCE;
		for mut ask in held {
			if matches!(ask.ask.to, Party::Agent(_)) {
				ask.ask.escalates_at = Some(self.after(DEFAULT_ESCALATION_SECONDS.into()));
				ask.outages_before_ms = away;
			}
			let doc = match &ask.ask.work_item_id {
				Some(id) => Some(self.item(id).await?),
				None => None,
			};
			self.put_to_them(doc.as_ref(), &mut ask).await?;
		}
		Ok(more)
	}
}

pub async fn stop_workspace(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	need_operator(cx)?;
	let StopWorkspace { reason } = cx.body()?;
	cx.load_workspace(cx.segment("workspace_id")).await?;
	let old = cx.workspace().workspace.stopped.clone();
	let stopped = Stopped { at: old.as_ref().map_or(cx.time(), |stop| stop.at), reason };
	if old.is_none() {
		// Each one ends with its next heartbeat. If the database goes away before that, nobody may go on with it.
		let held = Query::default().starting(format!("{}/", cx.workspace_id())).at_most("lease", i64::MAX);
		let held = cx.tx.keys(RunDoc::NAME, &held).await?;
		cx.ended.extend(held.iter().filter_map(|key| key.split_once('/')).map(|(_, run)| run.to_owned()));
	}
	if old.as_ref() != Some(&stopped) {
		cx.change_workspace().workspace.stopped = Some(stopped.clone());
		cx.reason = Some(stopped.reason.clone());
		changed(cx).await?;
	}
	Reply::json(200, &StoppedWorkspace { workspace_id: cx.workspace_id(), stopped })
}

pub async fn resume_workspace(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	need_operator(cx)?;
	cx.load_workspace(cx.segment("workspace_id")).await?;
	if cx.is_stopped() {
		let stopped_ms = cx.stopped_ms();
		let doc = cx.change_workspace();
		doc.workspace.stopped = None;
		doc.stopped_ms = stopped_ms;
		cx.release_schedules().await?;
		changed(cx).await?;
	}
	Ok(Reply::empty())
}

async fn changed(cx: &mut Cx<'_>) -> Result<(), Fault> {
	cx.changed_fields.push("stopped".into());
	workspace_changed(cx, &["stopped"]).await?;
	cx.look_at_queue_again().await
}

pub async fn list_stopped_workspaces(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	need_operator(cx)?;
	let query: PageQuery = cx.query()?;
	let stopped = Query::default().is("stopped", 1);
	let row = |WorkspaceDoc { workspace: Workspace { id: workspace_id, stopped, .. }, .. }: WorkspaceDoc| {
		stopped.map(|stopped| StoppedWorkspace { workspace_id, stopped })
	};
	cx.page(stopped, query.limit, query.cursor, row).await
}
