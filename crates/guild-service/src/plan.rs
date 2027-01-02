//! Changes to what a work item is and to when and by whom it is done.

use guild_contract::{ask::StopReason, common::*, error::ErrorCode, ids::*, lifecycle::*, work::*};

use crate::{
	app::fits,
	boxed::boxed,
	cx::{Cx, Reply, Who},
	docs::*,
	fault::{Fault, not_found, refuse},
	labels::mark_labels,
	org::forbidden,
	store::Query,
	teams::take,
	texts::Clean,
	work::{at_limit, open_decision, passes, raises},
};

const MAX_BLOCKERS: usize = 50;

impl Cx<'_> {
	/// The work item that the caller may plan and that is still open. While it waits for a decision, an agent
	/// that changed it could take the question away from the person.
	pub async fn planned(&mut self, participants: bool) -> Result<(Who, ItemDoc), Fault> {
		let who = self.enter().await?;
		let doc = self.visible_item(&who).await?;
		self.may_plan(&who, &doc).await?;
		if !participants && (doc.item.contract.is_some() || doc.item.step.is_some()) {
			return Err(refuse(ErrorCode::InvalidState, "A contract controls this work item."));
		}
		if doc.item.status.is_terminal() {
			return Err(refuse(ErrorCode::InvalidState, "The work item is closed.").is(doc.item.status));
		}
		if open_decision(&doc.item).is_some() {
			self.need_member(&who)?;
		}
		Ok((who, doc))
	}
}

pub async fn update_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (mut wanted, sent): (UpdateWorkItem, _) = cx.body_with_fields()?;
	let (who, mut doc) = cx.planned(false).await?;
	cx.if_match(doc.item.revision)?;
	if let Some(review) = &mut wanted.review {
		crate::review::keep_role(review, &doc.item.review, &sent["review"]);
	}
	drop(sent);
	let new_review = wanted.review.as_ref().filter(|review| **review != doc.item.review);
	if let Some(review) = new_review {
		if doc.item.review != ReviewPolicy::None {
			cx.need_member(&who)?;
		}
		if doc.item.status == Status::InReview && *review == ReviewPolicy::None {
			let why = "A result waits for its review. Name another reviewer instead.";
			return Err(refuse(ErrorCode::InvalidState, why).is(doc.item.status));
		}
		let originator = doc.item.originator.clone();
		cx.check_review(
			&who,
			&originator,
			review,
			doc.item.parent_id.as_ref(),
			Some(&doc),
			doc.item.department_id.as_ref(),
		)
		.await?;
	}
	if let Some(Some(id)) = wanted.project_id.as_ref().filter(|id| **id != doc.item.project_id) {
		cx.open_project(id, "/project_id").await?;
	}
	let old = &doc.item;
	if doc.must_keep_holder() && wanted.on_failure == Some(OnFailure::Ask) {
		let why = "After the first claim, `on_failure` cannot change from `end` to `ask`.";
		return Err(refuse(ErrorCode::InvalidState, why).is(old.status));
	}
	let clean = Clean::default().keeps([&old.title]).keeps(&old.labels).keeps_resources(&old.resources);
	wanted.title.iter().try_for_each(|title| clean.name("/title", title))?;
	clean.labels(wanted.labels.as_deref().unwrap_or_default())?;
	clean.resources(wanted.resources.as_deref().unwrap_or_default())?;
	let pin = old.fence.is_some() && old.on_failure != OnFailure::End && wanted.on_failure == Some(OnFailure::End);
	if let Some(expected) = &wanted.expected_values {
		if pin {
			crate::values::check_list(expected)?;
		} else {
			cx.check_new_list(&doc, expected).await?;
		}
	}
	let old = doc.item.limits.clone();
	let mut fields = take!(wanted into doc.item, title goal acceptance_criteria expected_values priority labels project_id due_at not_before resources limits review blocker_failed on_failure extensions);
	fits(&doc.item.extensions)?;
	if raises(&old, &doc.item.limits) {
		cx.need_member(&who)?;
	}
	if pin {
		let item = &mut doc.item;
		if open_decision(item).is_some() || doc.route_ask.is_some() || doc.back.is_some() {
			let why = "After a claim, `on_failure` cannot change while a decision or routing is pending.";
			return Err(refuse(ErrorCode::InvalidState, why).is(item.status));
		}
		let latest = Query::default().is("item", item.id.as_str()).newest(1);
		let run = cx.tx.find::<RunDoc>(latest).await?.pop().map(|doc| doc.run);
		let cannot = || refuse(ErrorCode::InvalidState, "The latest run has no holder who can continue.");
		let run = run.filter(|run| Some(run.fence) == item.fence).ok_or_else(cannot)?;
		if doc.claimed_as.is_none() || doc.claimed_as != item.assignee {
			let why = "The assignment at the last claim has changed or is unknown.";
			return Err(refuse(ErrorCode::InvalidState, why).is(item.status));
		}
		let holder = Some(assignee_of(&run.holder));
		if item.assignee != holder {
			if !matches!(item.assignee, Some(Assignee::Department { .. })) {
				return Err(cannot().is(item.status));
			}
			item.assignee = holder;
			fields.push("assignee");
		}
		let resumable = match run.state {
			RunState::Active | RunState::Submitted => true,
			RunState::Paused => doc.paused_run.as_ref() == Some(&run.id) && doc.has_continuation(),
			_ => false,
		};
		if !resumable || !boxed(|| cx.holder_can_return(&doc)).await? {
			return Err(cannot().is(doc.item.status));
		}
	}
	if fields.contains(&"labels") {
		mark_labels(&mut cx.tx, &mut doc).await?;
	}
	if !fields.is_empty() {
		cx.edited(&mut doc, &fields).await?;
		if fields.contains(&"review") && doc.item.status == Status::InReview {
			cx.replace_reviewer(&mut doc).await?;
		}
		if fields.contains(&"review") {
			// A department does not offer the work, or a part of it, to the new reviewer.
			cx.recheck_tree(doc.item.root_id.as_str()).await?;
		}
		if fields.contains(&"limits") {
			cx.changed_fields.push("limits".into());
			cx.recheck_line(doc.item.root_id.as_str()).await?;
		}
	}
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn start_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let mut doc = cx.visible_item(&who).await?;
	cx.may_plan(&who, &doc).await?;
	if doc.item.step.is_some() || doc.item.contract.is_some() {
		return Err(refuse(ErrorCode::InvalidState, "A contract controls this work item."));
	}
	if doc.item.status == Status::Failed {
		if doc.item.on_failure == OnFailure::End {
			let why = "Failed work with `on_failure` set to `end` cannot start again.";
			return Err(refuse(ErrorCode::InvalidState, why).is(doc.item.status));
		}
		cx.need_member(&who)?;
		if let Some(parent) = &doc.item.parent_id
			&& cx.item(parent).await?.item.status.is_terminal()
		{
			return Err(refuse(ErrorCode::InvalidState, "Its parent is closed.").is(doc.item.status));
		}
		doc.item.failure = None;
		doc.ready_ms = 0;
	} else if doc.item.status == Status::Backlog && doc.item.parent_id.is_none() {
		cx.room_here::<ItemDoc>(StopReason::QueuedWorkItems).await?;
	}
	cx.go(&mut doc, Cause::Start, None).await?;
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn shelve_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let mut doc = cx.visible_item(&who).await?;
	if !matches!(who, Who::Member(_)) && !cx.leads(&who, &doc.item).await? {
		return Err(forbidden("Only the originator, the leader or an admin may do this."));
	}
	cx.may_plan(&who, &doc).await?;
	if doc.item.contract.is_some() || doc.item.step.is_some() {
		return Err(refuse(ErrorCode::InvalidState, "A contract controls this work item."));
	}
	cx.go(&mut doc, Cause::Shelve, None).await?;
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn decline_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: Decline = cx.body()?;
	let mut doc = cx.visible_item(&who).await?;
	let assignee = match &doc.item.assignee {
		Some(Assignee::Agent(id)) => Some(Party::Agent(id.clone())),
		Some(Assignee::Member(id)) => Some(Party::Member(id.clone())),
		_ => None,
	};
	if assignee.is_none() || who.party() != assignee {
		return Err(forbidden("Only the assignee may decline."));
	}
	if doc.item.status != Status::Queued {
		return Err(refuse(ErrorCode::InvalidState, "Only queued work can be declined.").is(doc.item.status));
	}
	if doc.item.step.as_ref().is_some_and(|s| s.kind == guild_contract::contracts::StepKind::Decide) {
		return Err(refuse(
			ErrorCode::InvalidState,
			"Answer the contract question or close the work item to cancel it.",
		));
	}
	boxed(|| cx.send_back(&mut doc, Back { declined_reason: Some(wanted.reason), unclaimed: false })).await?;
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn put_blocker(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (who, mut doc) = cx.planned(false).await?;
	let id: WorkItemId = cx.path_id("blocker_id")?;
	let blocker = cx.item(&id).await?;
	if !cx.may_see(&who, &blocker).await? {
		return Err(not_found());
	}
	if !doc.item.blocked_by.contains(&id) {
		if doc.item.blocked_by.len() >= MAX_BLOCKERS {
			let why = format!("A work item can wait for at most {MAX_BLOCKERS} others.");
			return Err(Fault::Refused(at_limit(&why, StopReason::BlockersPerWorkItem)));
		}
		cx.no_loop(&id, &doc.item.id).await?;
		if matches!(who, Who::Agent(..)) {
			doc.agent_blockers.insert(id.to_string());
		}
		cx.change_blockers(&mut doc, vec![id], vec![]).await?;
	} else if matches!(who, Who::Member(..)) && doc.agent_blockers.remove(id.as_str()) {
		// A person wants it too, so from now on only a person may remove it.
		cx.tx.put(&doc).await?;
	}
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn remove_blocker(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (who, mut doc) = cx.planned(false).await?;
	let id: WorkItemId = cx.path_id("blocker_id")?;
	if doc.item.blocked_by.contains(&id) {
		let by_agent = doc.agent_blockers.contains(id.as_str());
		if matches!(who, Who::Agent(..)) && !by_agent {
			return Err(forbidden("An agent may remove only a blocker that an agent added."));
		}
		cx.change_blockers(&mut doc, vec![], vec![id]).await?;
	}
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn list_history(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: PageQuery = cx.query()?;
	let doc = cx.visible_item(&who).await?;
	let entries = Query::default().is("item", doc.item.id.as_str());
	cx.page(entries, query.limit, query.cursor, |doc: HistoryDoc| Some(doc.entry)).await
}

pub async fn hand_off_run(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (who, run, mut doc) = cx.held().await?;
	let wanted: HandOff = cx.body()?;
	if doc.item.step.is_some() {
		return Err(refuse(ErrorCode::InvalidState, "A contract controls this assignment."));
	}
	doc.may_replace_run()?;
	cx.may_give_as(&who, &doc, &wanted.to, "/to/id").await?;
	let most = cx.limits(&doc.item).await?.max_handoffs;
	let tree = Query::default().is("root", doc.item.root_id.as_str());
	let done: u64 = cx.tx.sift(tree, |doc: ItemDoc| Some(u64::from(doc.item.handoffs))).await?.into_iter().sum();
	let allowed = 1 + u64::from(passes(&doc, StopReason::Handoffs));
	let refusal = most
		.filter(|most| done >= u64::from(*most) * allowed)
		.map(|_| at_limit("The work was handed off as often as it may be.", StopReason::Handoffs));
	if matches!(who, Who::Member(_))
		&& let Some(refusal) = refusal
	{
		return Err(Fault::Refused(refusal));
	}
	let over = cx.report(&mut doc, run, wanted.usage).await?;
	let note = Some(wanted.note);
	let state = if refusal.is_some() { RunState::Revoked } else { RunState::HandedOff };
	cx.end_run(&mut doc, state, |run| run.note = note.clone()).await?;
	// Also when it stops here, so that `continue` gives the work to whom the holder chose.
	cx.set_assignee(&mut doc, Some(wanted.to)).await?;
	doc.ready_ms = 0;
	if let Some(mut refusal) = refusal {
		refusal.run_ended = true;
		cx.stop(&mut doc, Cause::LimitReached, StopReason::Handoffs, note).await?;
		return Reply::json(409, &refusal.problem(&cx.call().request_id));
	}
	doc.item.handoffs += 1;
	if let Some(reason) = over {
		cx.stop(&mut doc, Cause::LimitReached, reason, note).await?;
	} else {
		cx.go(&mut doc, Cause::HandOff, note).await?;
	}
	cx.item_reply(200, &who, &doc.item.id).await
}
