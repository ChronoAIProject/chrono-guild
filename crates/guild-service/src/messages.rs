//! Messages to a running turn or to the next worker.

use guild_contract::{
	ask::StopReason,
	common::*,
	error::ErrorCode,
	event::*,
	ids::*,
	lifecycle::{Cause, Status},
	org::*,
	runtime::*,
	work::*,
};

use crate::{
	boxed::boxed,
	cx::{Cx, Reply, Who},
	docs::*,
	fault::{Fault, not_found, refuse},
	org::forbidden,
	store::Query,
	work::at_limit,
};

/// How many waiting messages one briefing holds.
const IN_BRIEFING: usize = 50;

/// A message that an older version stored has only `to`.
fn addressed(mut message: Guidance) -> Guidance {
	message.recipient = message.to.clone().map(Party::Agent);
	message
}

impl Cx<'_> {
	/// The work item that the caller holds. An agent proves it with `Acting-Run`.
	async fn held_by(&mut self, who: &Who, doc: &ItemDoc) -> Result<Option<ItemDoc>, Fault> {
		match who {
			Who::Agent(agent, _) => self.acting(agent).await,
			Who::Member(member) => {
				let holder = self.holder(&doc.item).await?;
				Ok((holder == Some(Party::Member(member.id.clone()))).then(|| doc.clone()))
			}
			Who::Runtime(_) => Ok(None),
		}
	}

	pub async fn holder(&mut self, item: &StoredItem) -> Result<Option<Party>, Fault> {
		let Some(run) = &item.run_id else { return Ok(None) };
		Ok(Some(self.run(run).await?.run.holder.clone()))
	}

	/// Why the caller may not do this. A work item that they may not see looks like one that is not there.
	async fn no_part_in(&mut self, who: &Who, doc: &ItemDoc, held: Option<&ItemDoc>, why: &str) -> Fault {
		let refusal = async {
			if !self.may_see(who, doc).await? {
				return Ok(not_found());
			}
			let party = who.party();
			let above = self.parent_holder(&doc.item).await?;
			let holds = self.holder(&doc.item).await? == party || above.is_some() && above == party;
			if held.is_none() && party.is_some() && holds {
				return Ok(refuse(ErrorCode::PreconditionRequired, "`Acting-Run` is required."));
			}
			Ok(forbidden(why))
		};
		refusal.await.unwrap_or_else(|fault| fault)
	}

	/// The agent that gave the work away: it holds the parent now, or else it created the work item.
	async fn requester(&mut self, doc: &ItemDoc) -> Result<AgentId, Fault> {
		let nobody = || refuse(ErrorCode::InvalidState, "No agent gave this work away that could get the message.");
		let id = match (self.parent_holder(&doc.item).await?, &doc.item.created_by) {
			(Some(Party::Agent(id)), _) => id,
			(_, Actor::Agent(id)) => id.clone(),
			_ => return Err(nobody()),
		};
		if self.agent(&id).await?.agent.state == AgentState::Archived {
			return Err(nobody());
		}
		Ok(id)
	}

	/// The run whose turn should read the message now.
	async fn turn_for(&mut self, doc: &ItemDoc, to: Option<&AgentId>) -> Result<Option<RunId>, Fault> {
		let Some(agent) = to else {
			let Some(id) = &doc.item.run_id else { return Ok(None) };
			let run = self.run(id).await?.run;
			return Ok(run.accepts_guidance.then_some(run.id.clone()));
		};
		let runs: Vec<RunDoc> = self.tx.find(Query::default().is("active_holder", agent.as_str())).await?;
		let runs = runs.into_iter().map(|d| d.run).filter(|run| run.accepts_guidance);
		let best = runs.max_by_key(|run| (Some(&run.work_item_id) == doc.item.parent_id.as_ref(), run.id.clone()));
		Ok(best.map(|run| run.id.clone()))
	}

	/// The sender hears about its message too, also when it works beside this work item.
	async fn emit_message(
		&mut self,
		doc: &ItemDoc,
		guidance: &Guidance,
		run_id: Option<RunId>,
		body: fn(GuidanceChanged) -> EventBody,
	) -> Result<(), Fault> {
		let mut also: Vec<String> = guidance.to.iter().map(|id| id.to_string()).collect();
		if let Actor::Agent(id) = &guidance.from {
			also.push(id.to_string());
		}
		let changed = GuidanceChanged {
			id: guidance.id.clone(),
			work_item_id: doc.item.id.clone(),
			run_id,
			to: guidance.to.clone(),
			recipient: guidance.recipient.clone(),
			creator_ref: None,
			state: guidance.state,
		};
		self.emit_also(doc, also, body(changed)).await?;
		Ok(())
	}

	/// The oldest messages that nobody has confirmed, for whoever claims this work item or for this holder.
	pub async fn waiting_messages(&mut self, doc: &ItemDoc, holder: &Party) -> Result<Vec<Guidance>, Fault> {
		let mut to = vec![("for_item", doc.item.id.as_str())];
		if let Party::Agent(id) = holder {
			to.push(("for_agent", id.as_str()));
		}
		let found: Vec<GuidanceDoc> = self.tx.find(Query::default().either(to).limit(IN_BRIEFING)).await?;
		Ok(found.into_iter().map(|d| addressed(d.guidance)).collect())
	}
}

pub async fn send_guidance(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: SendGuidance = cx.body()?;
	let mut doc = cx.named_item().await?;
	let held = cx.held_by(&who, &doc).await?;
	let holds = held.as_ref().map(|held| &held.item);
	let above = holds.is_some_and(|held| Some(&held.id) == doc.item.parent_id.as_ref());
	let leads = wanted.to == Recipient::Worker && cx.leads(&who, &doc.item).await?;
	let allowed = match (wanted.to, &who) {
		_ if leads => true,
		(Recipient::Requester, _) => holds.is_some_and(|held| held.id == doc.item.id),
		(Recipient::Worker, Who::Member(member)) => member.role >= Role::Admin || member.id == doc.item.originator,
		(Recipient::Worker, Who::Agent(..)) => {
			let beside = holds.is_some_and(|held| {
				held.id != doc.item.id && held.parent_id.is_some() && held.parent_id == doc.item.parent_id
			});
			above || beside || doc.item.created_by == who.actor()
		}
		(Recipient::Worker, Who::Runtime(_)) | (Recipient::Unknown, _) => false,
	};
	if !allowed {
		return Err(cx.no_part_in(&who, &doc, held.as_ref(), "You cannot send this message here.").await);
	}
	let member = matches!(who, Who::Member(_));
	let wakes = wanted.restart
		&& wanted.to == Recipient::Worker
		&& doc.item.status == Status::Waiting
		&& matches!(doc.item.waiting_for, Some(WaitFor::Time { .. }));
	// For a time pause, this check and `allowed` together admit the same callers as `may_plan`.
	if wanted.restart && !(leads || member && wanted.to == Recipient::Worker || wakes && above) {
		return Err(forbidden("Only the originator, the leader or an admin may restart the work."));
	}
	if doc.item.status.is_terminal() {
		return Err(refuse(ErrorCode::InvalidState, "The work item is closed.").is(doc.item.status));
	}
	let to = match wanted.to {
		Recipient::Requester => Some(cx.requester(&doc).await?),
		_ => None,
	};
	let mut line = None;
	if !member {
		let mut first = cx.line_of(&doc).await?;
		let sent = cx.tx.count::<GuidanceDoc>(Query::default().is("line", first.item.id.as_str())).await?;
		let most = cx.limits(&first.item).await?.max_messages;
		if let Some(most) = most.filter(|most| sent >= u64::from(*most)) {
			let refusal = at_limit("Agents sent as many messages about this work as they may.", StopReason::Messages);
			if !cx.tell_limit(&mut first, StopReason::Messages, most).await? {
				return Err(Fault::Refused(refusal));
			}
			return Reply::json(409, &refusal.problem(&cx.call().request_id));
		}
		line = Some(first.item.id.clone());
	}
	let change = if wanted.restart && doc.item.run_id.is_some() {
		doc.may_replace_run()?;
		cx.end_run(&mut doc, RunState::Revoked, |_| {}).await?;
		cx.again(&mut doc, Cause::Restart, false, None).await?;
		Some(GuidanceEffect::Restarted)
	} else if wakes {
		let by_person = member && cx.call().caller.person_present;
		cx.end_wait(&mut doc, by_person, !by_person, None).await?;
		Some(GuidanceEffect::Woken)
	} else {
		None
	};
	let from_work_item_id = held.map(|held| held.item.id.clone()).filter(|_| !member || to.is_some());
	let guidance = Guidance {
		id: cx.id(),
		work_item_id: doc.item.id.clone(),
		from: who.actor(),
		from_work_item_id,
		recipient: to.clone().map(Party::Agent),
		to,
		text: wanted.text,
		state: GuidanceState::Pending,
		taken_by: None,
		created_at: cx.time(),
	};
	let turn = cx.turn_for(&doc, guidance.to.as_ref()).await?;
	let told = turn.is_some();
	cx.tx.put(&GuidanceDoc { workspace_id: cx.workspace_id(), guidance: guidance.clone(), line }).await?;
	cx.emit_message(&doc, &guidance, turn, EventBody::GuidanceSent).await?;
	let effect = if let Some(change) = change {
		boxed(|| cx.settle_all()).await?;
		let item = cx.item(&doc.item.id).await?.item;
		// The return delay sets the hold but leaves the item's own start time alone.
		let on_offer = item.status == Status::Queued
			&& matches!(item.holds.as_slice(), [] | [Hold::NotBefore])
			&& item.not_before.is_none_or(|start| start <= cx.time());
		Some(if on_offer { change } else { GuidanceEffect::NextStart })
	} else if told {
		Some(GuidanceEffect::Told)
	} else {
		(wanted.to == Recipient::Worker).then_some(GuidanceEffect::NextStart)
	};
	Reply::json(201, &SentGuidance { guidance, effect })
}

pub async fn take_guidance(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let doc = cx.named_item().await?;
	let held = cx.held_by(&who, &doc).await?;
	let id: GuidanceId = cx.path_id("guidance_id")?;
	let found: Option<GuidanceDoc> = cx.tx.get(&within(&cx.workspace_id(), &id)).await?;
	let mut found = found.filter(|d| d.guidance.work_item_id == doc.item.id).ok_or_else(not_found)?;
	found.guidance = addressed(found.guidance);
	let receiver = match &found.guidance.to {
		Some(agent) => who.party() == Some(Party::Agent(agent.clone())),
		None => held.as_ref().is_some_and(|held| held.item.id == doc.item.id),
	};
	if !receiver {
		return Err(cx.no_part_in(&who, &doc, held.as_ref(), "The message is for someone else.").await);
	}
	if found.guidance.state == GuidanceState::Pending {
		let run = held.and_then(|held| held.item.run_id.clone());
		found.guidance.state = GuidanceState::Taken;
		found.guidance.taken_by = run.clone();
		cx.tx.put(&found).await?;
		cx.emit_message(&doc, &found.guidance, run, EventBody::GuidanceTaken).await?;
	}
	Reply::json(200, &found.guidance)
}

pub async fn list_guidance(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: GuidanceQuery = cx.query()?;
	let doc = cx.visible_item(&who).await?;
	let messages = Query::default().is("item", doc.item.id.as_str());
	let wanted = |message: &Guidance| query.state.is_none_or(|state| state == message.state);
	let show = |doc: GuidanceDoc| Some(addressed(doc.guidance)).filter(wanted);
	cx.page(messages, query.limit, query.cursor, show).await
}
