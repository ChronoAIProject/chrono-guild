//! Pauses. A run ends until something else happens, and then the work is on offer again.

use guild_contract::{
	ask::{AskState, StopReason},
	common::*,
	error::ErrorCode,
	lifecycle::{Cause, Status},
	org::*,
	work::*,
};

use crate::{
	cx::{Cx, Reply, Who},
	docs::*,
	fault::{Fault, refuse},
	org::forbidden,
	store::Query,
	texts::sign_in_page,
	work::{RETURN_DELAY_SECONDS, passes},
};

/// After a pause this long, the work is on offer at once.
const LONG_PAUSE_MS: i64 = 60_000;
/// So many short pauses in a row bring the work back at once. Agents that help each other should not wait
/// for Guild, and those that go in circles should not go fast.
const QUICK_RETURNS: u32 = 2;
/// While a new version rolls out, a replica of one that knows no pauses can close the child that a pause
/// waits for. So Guild looks once more.
const SECOND_LOOK_MS: i64 = 300_000;

impl Cx<'_> {
	/// Whether what the work item waits for has happened. Someone must say so for an authorization.
	async fn is_over(&mut self, doc: &ItemDoc) -> Result<bool, Fault> {
		Ok(match &doc.item.waiting_for {
			Some(WaitFor::Asks { ask_ids }) => {
				for id in ask_ids {
					if self.ask(id).await?.ask.state == AskState::Open {
						return Ok(false);
					}
				}
				true
			}
			Some(WaitFor::Children { or_failed }) => {
				let or_failed = *or_failed;
				!self.has_open_child(doc).await? || or_failed && self.child_failed(doc).await?
			}
			Some(WaitFor::Time { until }) => until.0 <= self.now,
			_ => false,
		})
	}

	async fn has_open_child(&mut self, doc: &ItemDoc) -> Result<bool, Fault> {
		let open = Query::default().is("parent", doc.item.id.as_str()).is("open", 1);
		Ok(!self.tx.keys_of::<ItemDoc>(open.limit(1)).await?.is_empty())
	}

	/// Whether a child failed after the paused run began. The next run reads of it at its start.
	async fn child_failed(&mut self, doc: &ItemDoc) -> Result<bool, Fault> {
		let Some(run) = &doc.paused_run else { return Ok(false) };
		let began = self.run(run).await?.run.started_at;
		let failed = Query::default().is("parent", doc.item.id.as_str()).is("status", word(Status::Failed));
		let since = |child: ItemDoc| child.item.closed_at.is_some_and(|at| at > began).then_some(());
		Ok(!self.tx.sift(failed, since).await?.is_empty())
	}

	/// Ends the pause if its time has come. Whatever happened last was done by `self.actor`.
	pub async fn look_at_wait(&mut self, doc: &mut ItemDoc) -> Result<(), Fault> {
		if doc.item.status != Status::Waiting || !self.is_over(doc).await? {
			return Ok(());
		}
		let by_person = matches!(self.actor, Actor::Member(_));
		let counts = !by_person && !matches!(doc.item.waiting_for, Some(WaitFor::Children { .. }));
		self.end_wait(doc, by_person, counts, None).await
	}

	/// Work that goes round in short or long pauses, with no person in between, reaches `max_returns`.
	async fn end_wait(
		&mut self,
		doc: &mut ItemDoc,
		by_person: bool,
		counts: bool,
		note: Option<String>,
	) -> Result<(), Fault> {
		let long = self.now_ms() - doc.paused_ms >= LONG_PAUSE_MS;
		doc.short_waits = if by_person || long { 0 } else { doc.short_waits + u32::from(counts) };
		let slow = counts && doc.short_waits > QUICK_RETURNS;
		doc.ready_ms = if slow { self.now_ms() + RETURN_DELAY_SECONDS * 1000 } else { 0 };
		doc.item.returns += u32::from(counts);
		Box::pin(self.go(doc, Cause::Resume, note)).await?;
		let most = self.limits(&doc.item).await?.max_returns;
		let most = most.map(|most| most.saturating_mul(1 + passes(doc, StopReason::Returns)));
		if counts && most.is_some_and(|most| doc.item.returns >= most) {
			Box::pin(self.stop(doc, Cause::LimitReached, StopReason::Returns, None)).await?;
		}
		Ok(())
	}
}

pub async fn pause_run(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (who, run, mut doc) = cx.held().await?;
	let wanted: Pause = cx.body()?;
	match &wanted.until {
		WaitFor::Asks { ask_ids } => {
			for (i, id) in ask_ids.iter().enumerate() {
				let ask: Option<AskDoc> = cx.tx.get(&within(&cx.workspace_id(), id)).await?;
				if ask.is_none_or(|d| d.ask.work_item_id.as_ref() != Some(&doc.item.id)) {
					return Err(Fault::field(format!("/until/ask_ids/{i}"), "is not an ask about this work item"));
				}
			}
		}
		WaitFor::Authorization { url: Some(url), .. } => sign_in_page("/until/url", url)?,
		WaitFor::Children { .. } | WaitFor::Authorization { .. } | WaitFor::Time { .. } => {}
		WaitFor::Decision { .. } | WaitFor::Unknown => {
			return Err(Fault::field("/until/type", "is not something that a pause can wait for"));
		}
	}
	if let Some(continuation) = wanted.continuation {
		doc.continuations.insert(party_id(&run.run.holder).to_owned(), continuation);
	}
	let (run_id, resumed) = (run.run.id.clone(), run.resumed.clone());
	let over = cx.report(&mut doc, run, wanted.usage).await?;
	let paused = cx.end_run(&mut doc, RunState::Paused, |_| {}).await?;
	if let Some(reason) = over {
		cx.stop(&mut doc, Cause::LimitReached, reason, None).await?;
		return cx.item_reply(200, &who, &doc.item.id).await;
	}
	if doc.item.on_failure == OnFailure::End {
		doc.item.assignee = Some(assignee_of(&paused.holder));
	}
	let second_look = cx.now_ms() + SECOND_LOOK_MS;
	let wake = match &wanted.until {
		WaitFor::Time { until } => Some(until.0.as_millisecond()),
		WaitFor::Asks { .. } | WaitFor::Children { .. } => Some(second_look),
		_ => None,
	};
	let remembered = resumed.filter(|_| matches!(wanted.until, WaitFor::Authorization { .. } | WaitFor::Time { .. }));
	doc.item.waiting_for = Some(wanted.until);
	doc.paused_ms = cx.now_ms();
	doc.paused_run = Some(run_id);
	cx.go(&mut doc, Cause::Pause, None).await?;
	if let Some(Resumed { by_person, by, note }) = remembered {
		// The history names whoever said it, and not the agent that pauses.
		let holder = cx.actor.clone();
		cx.actor = by.unwrap_or_else(|| holder.clone());
		cx.end_wait(&mut doc, by_person, !by_person, note).await?;
		cx.actor = holder;
	} else if cx.is_over(&doc).await? {
		// If nothing was waited for, it counts, whatever it named. A child that failed during the run ends one pause.
		let or_failed = matches!(doc.item.waiting_for, Some(WaitFor::Children { or_failed: true }));
		let failed = or_failed && cx.has_open_child(&doc).await?;
		cx.end_wait(&mut doc, false, !failed, None).await?;
	} else {
		doc.wake_ms = wake;
		cx.tx.put(&doc).await?;
	}
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn resume_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: Resume = cx.body()?;
	let mut doc = cx.visible_item(&who).await?;
	let leads = cx.leads(&who, &doc.item).await?;
	let by_person = match &who {
		Who::Member(member) if leads || member.role >= Role::Admin || member.id == doc.item.originator => {
			cx.need_person()?;
			true
		}
		Who::Member(_) => return Err(forbidden("Only the originator, the leader or an admin may resume this.")),
		Who::Agent(_, connection) | Who::Runtime(connection) => {
			let id = wanted.run_id.as_ref().ok_or_else(|| Fault::field("/run_id", "is required from a runtime"))?;
			let run: Option<RunDoc> = cx.tx.get(&within(&cx.workspace_id(), id)).await?;
			let own = |d: RunDoc| {
				d.run.work_item_id == doc.item.id && d.run.runtime_id.as_ref() == Some(&connection.runtime_id)
			};
			if !run.is_some_and(own) {
				return Err(forbidden("Only the runtime that paused may resume this."));
			}
			false
		}
	};
	let note = Some(wanted.note).filter(|note| !note.is_empty());
	let not_paused = |doc: &ItemDoc| {
		refuse(ErrorCode::InvalidState, "It does not wait for an authorization or a time.").is(doc.item.status)
	};
	let later = || refuse(ErrorCode::StaleFence, "Another run has the work item, or paused since.");
	match (doc.item.status, &wanted.run_id) {
		(Status::Working, Some(id)) if doc.item.run_id.as_ref() == Some(id) => {
			let mut run = cx.run(id).await?;
			run.resumed = Some(Resumed { by_person, by: Some(who.actor()), note });
			cx.tx.put(&run).await?;
			return cx.item_reply(200, &who, &doc.item.id).await;
		}
		(Status::Waiting, _) if matches!(doc.item.waiting_for, Some(WaitFor::Decision { .. })) => {
			return Err(not_paused(&doc));
		}
		(Status::Waiting, Some(id)) if doc.paused_run.as_ref() != Some(id) => return Err(later()),
		(Status::Waiting, _) => {}
		(_, Some(_)) => return Err(later()),
		(_, None) => return Err(not_paused(&doc)),
	}
	if !matches!(doc.item.waiting_for, Some(WaitFor::Authorization { .. } | WaitFor::Time { .. })) {
		return Err(not_paused(&doc));
	}
	cx.end_wait(&mut doc, by_person, !by_person, note).await?;
	cx.item_reply(200, &who, &doc.item.id).await
}
