//! Questions that need one answer, and what happens when nobody gives it.

use std::collections::BTreeSet;

use guild_contract::{
	ask::*,
	common::*,
	error::{Conflict, ErrorCode},
	event::EventBody,
	org::*,
	runtime::{Agent, AgentState},
};

use crate::{
	bills::no_spend_from_holder,
	cx::{Cx, Pages, Reply, Who},
	docs::*,
	fault::{Fault, not_found, refuse},
	org::{forbidden, next},
	stops::LOOK_AGAIN_MS,
	store::Query,
	switches::waits_for_owner,
	texts::Clean,
	totals::Counted,
	work::at_limit,
};

pub const DEFAULT_ESCALATION_SECONDS: u32 = 3600;
/// Questions from agents that can be open on one work item. A pause can wait for as many.
const MAX_OPEN: u32 = 20;

impl Cx<'_> {
	/// Guild puts something to an agent or a person, who can then see the work. The caller stores `doc`.
	pub async fn put_ask(
		&mut self,
		doc: &mut ItemDoc,
		to: Party,
		body: AskBody,
		instead_of: Option<(Party, PassReason)>,
	) -> Result<Ask, Fault> {
		doc.involved.insert(party_id(&to).to_owned());
		let starts_agent = matches!(to, Party::Agent(_));
		let (escalated_from, pass_reason) = instead_of.unzip();
		let ask = Ask {
			id: self.id(),
			revision: Revision(1),
			work_item_id: Some(doc.item.id.clone()),
			from: Actor::System,
			to,
			meant_for: None,
			body,
			state: AskState::Open,
			answer: None,
			answered_by: None,
			escalates_at: starts_agent.then(|| self.after(DEFAULT_ESCALATION_SECONDS.into())),
			escalated_from,
			pass_reason,
			pass_note: None,
			spend_reporter: None,
			extensions: Extensions::default(),
			created_at: self.time(),
			answered_at: None,
		};
		let outages_before_ms = self.away_ms().await?;
		let counted = self.count_ask(Some(doc), &ask.to).await?;
		let workspace_id = self.workspace_id();
		let mut stored = AskDoc {
			workspace_id,
			ask,
			line: None,
			outages_before_ms,
			untold: false,
			counted,
			bills: vec![],
			begun: None,
		};
		self.bill_ask(&mut stored).await?;
		self.put_to_them(Some(doc), &mut stored).await?;
		self.reviewer_changed(doc, &stored.ask).await?;
		Ok(stored.ask)
	}

	pub async fn cancel(&mut self, doc: Option<&ItemDoc>, ask: &mut AskDoc) -> Result<(), Fault> {
		ask.ask.state = AskState::Canceled;
		ask.ask.revision = next(ask.ask.revision);
		self.tx.put(ask).await?;
		if let Some(doc) = doc {
			self.reviewer_changed(doc, &ask.ask).await?;
		}
		if ask.untold {
			return Ok(());
		}
		self.emit_ask(doc, &ask.ask, EventBody::AskCanceled).await
	}

	/// Puts the ask to the person whom it is meant for, or else to the one whom the workspace names for that. If they
	/// asked it themselves, nobody is left who could tell them, and it is canceled. `note` is what an agent says that
	/// passes it on.
	pub async fn escalate(&mut self, mut ask: AskDoc, why: PassReason, note: Option<String>) -> Result<(), Fault> {
		(ask.ask.pass_reason, ask.ask.pass_note) = (Some(why), note);
		if matches!(ask.ask.body, AskBody::Review { .. }) && !self.contact_reviews(&mut ask).await? {
			return Ok(());
		}
		let to = match &ask.ask.meant_for {
			Some(id) if self.works_here(id).await? => id.clone(),
			_ => self.workspace().workspace.escalation_contact.clone(),
		};
		let mut doc = match &ask.ask.work_item_id {
			Some(id) => Some(self.item(id).await?),
			None => None,
		};
		// A long queue can still contain a decision when its member
		// leaves. It cannot be answered by a substitute.
		if matches!(ask.ask.body, AskBody::Question { closed: true, .. })
			&& let Some(item) = &doc
			&& item.item.step.is_some()
		{
			return crate::boxed::boxed(|| self.take_away(item.clone(), "The decision maker can no longer work here."))
				.await;
		}
		if let Some(item) = &mut doc
			&& item.item.step.is_some()
			&& matches!(ask.ask.body, AskBody::Routing { .. })
			&& !self.works_here(&to).await?
		{
			self.cancel(Some(item), &mut ask).await?;
			item.route_ask = None;
			self.recheck.insert(crate::store::Doc::key(item));
			return self.tx.put(item).await;
		}
		if ask.ask.from == Actor::Member(to.clone()) {
			self.cancel(doc.as_ref(), &mut ask).await?;
			return match &mut doc {
				Some(doc) => self.look_at_wait(doc).await,
				None => Ok(()),
			};
		}
		ask.ask.escalated_from = Some(std::mem::replace(&mut ask.ask.to, Party::Member(to)));
		ask.ask.escalates_at = None;
		ask.ask.revision = next(ask.ask.revision);
		self.tx.put(&ask).await?;
		if let Some(doc) = &doc {
			self.reviewer_changed(doc, &ask.ask).await?;
		}
		if ask.untold {
			return Ok(());
		}
		self.emit_ask(doc.as_ref(), &ask.ask, EventBody::AskEscalated).await
	}

	/// The keys of what these have to answer. Each can be large, so whoever goes through them holds one at a time.
	pub async fn asks_to(&mut self, them: impl IntoIterator<Item = &str>) -> Result<Vec<String>, Fault> {
		let keys = self.tx.keys_of::<AskDoc>(Query::default().one_of("open_to", them)).await?;
		self.tx.load::<AskDoc>(keys.clone()).await?;
		Ok(keys)
	}

	/// The agent or person is gone and cannot answer any more.
	pub async fn pass_on_asks(&mut self, gone: &str) -> Result<(), Fault> {
		for key in self.asks_to([gone]).await? {
			let Some(ask) = self.tx.get(&key).await? else { continue };
			self.escalate(ask, PassReason::Gone, None).await?;
		}
		self.withdraw_questions(Some(gone)).await
	}

	/// They answer nobody for now. What they asked themselves goes on.
	pub async fn pass_on_asks_to(&mut self, them: Vec<String>, why: PassReason) -> Result<(), Fault> {
		for key in self.asks_to(them.iter().map(String::as_str)).await? {
			let Some(ask) = self.tx.get(&key).await? else { continue };
			self.escalate(ask, why, None).await?;
		}
		Ok(())
	}

	/// The agent is paused or switched off, so nothing may start it. A person answers for it, unless it finishes an
	/// answer that it has begun. After a new owner of the workspace it finishes none, as its runs end then too.
	pub async fn pass_on_asks_of(&mut self, agent: &Agent) -> Result<(), Fault> {
		for key in self.asks_to([agent.id.as_str()]).await? {
			let Some(mut ask) = self.tx.get::<AskDoc>(&key).await? else { continue };
			let begun = Begun { agent: agent.id.clone(), revision: ask.ask.revision };
			ask.begun = (!ask.untold && !waits_for_owner(agent)).then_some(begun);
			self.escalate(ask, PassReason::AgentStopped, None).await?;
		}
		Ok(())
	}

	/// The agent's `access` changed, and does not allow some who wait for its answer.
	pub async fn pass_on_asks_without_access(&mut self, agent: &Agent) -> Result<(), Fault> {
		for key in self.asks_to([agent.id.as_str()]).await? {
			let Some(ask) = self.tx.get::<AskDoc>(&key).await? else { continue };
			if !self.may_answer(agent, &ask.ask).await? {
				self.escalate(ask, PassReason::NoAccess, None).await?;
			}
		}
		Ok(())
	}

	/// Whether the agent's `access` allows it to answer this.
	async fn may_answer(&mut self, agent: &Agent, ask: &Ask) -> Result<bool, Fault> {
		let Some(id) = &ask.work_item_id else { return self.may_ask(agent, &ask.from).await };
		let doc = self.item(id).await?;
		match &ask.from {
			Actor::System => self.may_do(agent, &doc).await,
			// The worker did not choose this agent. Guild did, as for a review.
			_ if ask.meant_for.is_some() => self.may_do(agent, &doc).await,
			from => self.may_start(agent, from, &doc.item.originator).await,
		}
	}

	/// Called by the background worker when the time to answer has run out. That time moves by the length
	/// of every outage and every stop in it.
	pub async fn ask_is_late(&mut self, key: &str) -> Result<(), Fault> {
		let Some(mut ask) = self.tx.get::<AskDoc>(key).await? else { return Ok(()) };
		let Some(at) = ask.ask.escalates_at.filter(|_| ask.ask.state == AskState::Open) else { return Ok(()) };
		let outages = crate::outage::read(self).await?;
		if at.0 > self.now || !outages.steady() {
			return Ok(());
		}
		let mut away = self.away_with(&outages) - ask.outages_before_ms;
		if self.is_stopped() {
			away = away.max(self.now_ms() + LOOK_AGAIN_MS - at.0.as_millisecond());
		}
		if away > 0 {
			ask.outages_before_ms += away;
			ask.ask.escalates_at = Some(Timestamp(at.0 + jiff::SignedDuration::from_millis(away)));
			if ask.ask.escalates_at > Some(self.time()) {
				return self.tx.put(&ask).await;
			}
		}
		self.escalate(ask, PassReason::NoAnswerInTime, None).await
	}

	/// The ask in the path, if the caller can see it.
	async fn seen_ask(&mut self, who: &Who) -> Result<AskDoc, Fault> {
		let ask = self.ask(&self.path_id("ask_id")?).await?;
		if self.may_see_ask(who, &ask.ask).await? { Ok(ask) } else { Err(not_found()) }
	}

	/// The ask in the path, if it is put to the caller.
	async fn asked(&mut self, who: &Who) -> Result<AskDoc, Fault> {
		let ask = self.seen_ask(who).await?;
		if who.party().as_ref() == Some(&ask.ask.to) { Ok(ask) } else { Err(someone_else()) }
	}

	/// The ask that the caller answers, and the revision that it has to have read. An agent that was paused or
	/// switched off meanwhile takes the ask back with its answer.
	pub async fn ask_to_answer(&mut self, who: &Who) -> Result<(AskDoc, Revision), Fault> {
		let mut ask = self.seen_ask(who).await?;
		if who.party().as_ref() == Some(&ask.ask.to) {
			let revision = ask.ask.revision;
			return Ok((ask, revision));
		}
		let Some(begun) = ask.begun.clone() else { return Err(someone_else()) };
		// Two could answer it, so whoever comes second hears what the answer was.
		need_open(&ask.ask)?;
		let Who::Agent(agent, _) = who else { return Err(someone_else()) };
		let read_before = begun.agent == agent.id && self.if_match(begun.revision).is_ok();
		// With a new reviewer or leader the ask is canceled. Without the coordinator it stays with the contact.
		let to_coordinator = match &ask.ask.work_item_id {
			Some(id) => matches!(ask.ask.body, AskBody::Routing { .. }) && self.item(id).await?.item.assignee.is_none(),
			None => true,
		};
		let has_place = !to_coordinator || self.workspace().workspace.coordinator.as_ref() == Some(&agent.id);
		if !read_before || !has_place || waits_for_owner(agent) || !self.may_answer(agent, &ask.ask).await? {
			return Err(someone_else());
		}
		ask.ask.to = Party::Agent(agent.id.clone());
		(ask.ask.escalated_from, ask.ask.pass_reason) = (None, None);
		Ok((ask, begun.revision))
	}

	/// Counts that an agent starts to answer this.
	pub async fn count_ask(&mut self, doc: Option<&mut ItemDoc>, to: &Party) -> Result<Option<Counted>, Fault> {
		if matches!(to, Party::Member(_)) {
			return Ok(None);
		}
		let item = doc.map(|doc| {
			doc.note_spender(to);
			&mut *doc.item
		});
		self.count_start(item, to).await.map(Some)
	}

	/// Adds what an agent used to answer.
	pub async fn add_usage(&mut self, doc: &mut ItemDoc, ask: &mut AskDoc, usage: Option<Usage>) -> Result<(), Fault> {
		no_spend_from_holder(ask.ask.spend_reporter.is_some(), usage.as_ref())?;
		let Some(usage) = usage else { return Ok(()) };
		let total = &mut doc.item.usage;
		total.input_tokens = plus(total.input_tokens, usage.input_tokens);
		total.output_tokens = plus(total.output_tokens, usage.output_tokens);
		doc.item.spend = plus(doc.item.spend, usage.spend_micros);
		doc.note_spender(&ask.ask.to);
		self.count_use(Some(&mut doc.item), &ask.ask.to, usage, &mut ask.counted).await?;
		// A run on this work item goes on. Queued work under the root waits.
		if self.spent(doc).await? {
			self.hold_tree(doc).await?;
		}
		self.tx.put(doc).await
	}

	pub async fn answer_question(
		&mut self,
		doc: &mut ItemDoc,
		mut ask: AskDoc,
		answer: Answer,
		usage: Option<Usage>,
	) -> Result<Ask, Fault> {
		if !matches!(answer, Answer::Question { .. }) {
			return Err(Fault::field("/answer/kind", "must be `question`, like the ask"));
		}
		if let (AskBody::Question { closed: true, choices, .. }, Answer::Question { text, .. }) =
			(&ask.ask.body, &answer)
			&& !choices.contains(text)
		{
			return Err(Fault::field("/answer/text", "must be one of the choices"));
		}
		if let Answer::Question { text, note: Some(_) } = &answer {
			self.check_plan_note(&doc.item, &ask.ask.id, text).await?;
		}
		self.add_usage(doc, &mut ask, usage).await?;
		ask.ask.answered_by = Some(ask.ask.to.clone());
		self.answered(Some(doc), &mut ask, answer).await?;
		self.look_at_wait(doc).await?;
		Ok(ask.ask)
	}
}

fn someone_else() -> Fault {
	forbidden("This ask is put to someone else.")
}

/// Work waits for an agent that is paused or switched off. A question cannot, because somebody waits for the answer.
fn need_on(agent: &Agent) -> Result<(), Fault> {
	let how = match agent {
		Agent { enabled: false, .. } => "switched off",
		Agent { state: AgentState::Paused, .. } => "paused",
		_ => return Ok(()),
	};
	let detail = format!("This agent is {how}. Ask somebody else, or give it work, which waits until it is back.");
	Err(refuse(ErrorCode::InvalidState, detail).is(AgentState::Paused))
}

pub fn need_open(ask: &Ask) -> Result<(), Fault> {
	if ask.state == AskState::Open {
		return Ok(());
	}
	Err(refuse(ErrorCode::AlreadyAnswered, "Someone was faster, or the work item closed.").conflict(Conflict {
		status: Some(word(ask.state)),
		answer: ask.answer.clone(),
		..Default::default()
	}))
}

/// The first refusal at a limit is stored, because its event tells people.
async fn refuse_ask(
	cx: &mut Cx<'_>,
	about: &mut ItemDoc,
	detail: &str,
	reason: StopReason,
	most: u32,
) -> Result<Reply, Fault> {
	let refusal = at_limit(detail, reason);
	if !cx.tell_limit(about, reason, most).await? {
		return Err(Fault::Refused(refusal));
	}
	Reply::json(409, &refusal.problem(&cx.call().request_id))
}

pub async fn create_ask(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: CreateAsk = cx.body()?;
	let mut doc = cx.visible_item(&who).await?;
	match &who {
		Who::Member(member) if member.role >= Role::Member => {}
		Who::Member(_) => return Err(forbidden("This needs the role `member` or higher.")),
		Who::Agent(agent, _) => {
			let held = cx.acting(agent).await?;
			let held = held.ok_or_else(|| refuse(ErrorCode::PreconditionRequired, "`Acting-Run` is required."))?;
			if held.item.id != doc.item.id {
				return Err(forbidden("An agent can ask only about the work item it holds."));
			}
		}
		Who::Runtime(_) => return Err(forbidden("A runtime asks for one of its agents.")),
	}
	if doc.item.status.is_terminal() {
		return Err(refuse(ErrorCode::InvalidState, "The work item is closed.").is(doc.item.status));
	}
	let originator = doc.item.originator.clone();
	cx.check_party(&who, &originator, &assignee_of(&wanted.to), "/to/id").await?;
	if let Party::Agent(id) = &wanted.to {
		need_on(&cx.agent(id).await?.agent)?;
	}
	let (to, meant_for, instead_of) = match wanted.to {
		Party::Member(_) if wanted.escalate_after_seconds.is_some() => {
			return Err(Fault::field("/escalate_after_seconds", "is for asks that are put to an agent"));
		}
		Party::Member(person) => {
			let (to, instead_of) = cx.who_hears(&doc, &who, &person).await?;
			let meant_for = matches!(to, Party::Agent(_)).then_some(person);
			(to, meant_for, instead_of)
		}
		agent => (agent, None, None),
	};
	let starts_agent = matches!(to, Party::Agent(_));
	let seconds = wanted.escalate_after_seconds.unwrap_or(DEFAULT_ESCALATION_SECONDS);
	let escalates_at = starts_agent.then(|| cx.after(seconds.into()));
	let (escalated_from, pass_reason) = instead_of.unzip();
	if starts_agent && let Some(used) = cx.used_up(Some(&doc)).await? {
		// People heard of it when the limit was reached.
		return Err(used.refusal("No more agents can start in this period.", &who));
	}
	let mut line = None;
	if matches!(who, Who::Agent(..)) {
		let open = cx.tx.count::<AskDoc>(Query::default().is("open_on", doc.item.id.as_str())).await?;
		if open >= u64::from(MAX_OPEN) {
			let detail = "Agents wait for as many answers about this work item as they may.";
			return refuse_ask(cx, &mut doc, detail, StopReason::OpenAsks, MAX_OPEN).await;
		}
		let mut first = cx.line_of(&doc).await?;
		let asked = cx.tx.count::<AskDoc>(Query::default().is("line", first.item.id.as_str())).await?;
		let most = cx.limits(&first.item).await?.max_asks;
		if let Some(most) = most.filter(|most| asked >= u64::from(*most)) {
			let detail = "Agents asked as many questions about this work as they may.";
			return refuse_ask(cx, &mut first, detail, StopReason::Asks, most).await;
		}
		line = Some(first.item.id.clone());
	}
	// Whoever must answer has to see the work.
	doc.involved.insert(party_id(&to).to_owned());
	doc.involved.extend(meant_for.iter().map(ToString::to_string));
	let ask = Ask {
		id: cx.id(),
		revision: Revision(1),
		work_item_id: Some(doc.item.id.clone()),
		from: who.actor(),
		to,
		meant_for,
		body: AskBody::Question { text: wanted.text, choices: wanted.choices, closed: false },
		state: AskState::Open,
		answer: None,
		answered_by: None,
		escalates_at,
		escalated_from,
		pass_reason,
		pass_note: None,
		spend_reporter: None,
		extensions: wanted.extensions,
		created_at: cx.time(),
		answered_at: None,
	};
	let outages_before_ms = cx.away_ms().await?;
	let counted = cx.count_ask(Some(&mut doc), &ask.to).await?;
	cx.tx.put(&doc).await?;
	let workspace_id = cx.workspace_id();
	let mut stored =
		AskDoc { workspace_id, ask, line, outages_before_ms, untold: false, counted, bills: vec![], begun: None };
	cx.bill_ask(&mut stored).await?;
	cx.put_to_them(Some(&doc), &mut stored).await?;
	Reply::json(201, &stored.ask)
}

pub async fn cancel_ask(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let mut ask = cx.ask(&cx.path_id("ask_id")?).await?;
	let Some(on) = &ask.ask.work_item_id else { return cx.withdraw_question(&who, ask).await };
	let mut doc = cx.item(on).await?;
	if !cx.may_see(&who, &doc).await? {
		return Err(not_found());
	}
	let allowed = match &who {
		_ if cx.leads(&who, &doc.item).await? => true,
		Who::Member(member) => member.role >= Role::Admin || member.id == doc.item.originator,
		Who::Agent(agent, _) => {
			let held = cx.acting(agent).await?;
			held.is_some_and(|held| held.item.id == doc.item.id) && ask.ask.from == who.actor()
		}
		Who::Runtime(_) => false,
	};
	if !allowed {
		return Err(forbidden(
			"Only the originator, the leader, an admin or the agent that asked and holds the work may do this.",
		));
	}
	if !matches!(ask.ask.body, AskBody::Question { .. }) || ask.ask.state != AskState::Open {
		return Err(refuse(ErrorCode::InvalidState, "Only an open question can be withdrawn.").is(ask.ask.state));
	}
	if matches!(ask.ask.body, AskBody::Question { closed: true, .. }) {
		return Err(refuse(ErrorCode::InvalidState, "Close the work item to cancel the decision."));
	}
	cx.cancel(Some(&doc), &mut ask).await?;
	cx.look_at_wait(&mut doc).await?;
	Reply::json(200, &ask.ask)
}

/// The agent says that it cannot answer, so nobody waits until its time runs out.
pub async fn pass_ask(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: PassAsk = cx.body()?;
	wanted.note.iter().try_for_each(|note| Clean::default().name("/note", note))?;
	if !wanted.reason.is_of_agent() {
		return Err(Fault::field("/reason", "is one that only Guild says itself"));
	}
	let mut ask = cx.asked(&who).await?;
	if !matches!(who, Who::Agent(..)) {
		return Err(forbidden("Only an agent can pass an ask on."));
	}
	need_open(&ask.ask)?;
	cx.if_match(ask.ask.revision)?;
	let id = ask.ask.id.clone();
	match &ask.ask.work_item_id {
		Some(on) => {
			let mut doc = cx.item(on).await?;
			cx.add_usage(&mut doc, &mut ask, wanted.usage).await?;
			// A leader who passes a review on has decided that a person should take it.
			// Guild moving it because the leader is off leaves it for the next leader.
			if matches!(ask.ask.body, AskBody::Review { .. }) && !doc.keep_reviewer {
				doc.keep_reviewer = true;
				cx.tx.put(&doc).await?;
			}
		}
		None => cx.add_usage_for_all(&mut ask, wanted.usage).await?,
	}
	cx.escalate(ask, wanted.reason, wanted.note).await?;
	Reply::json(200, &cx.ask(&id).await?.ask)
}

pub async fn get_ask(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let ask = cx.ask(&cx.path_id("ask_id")?).await?.ask;
	if cx.may_see_ask(&who, &ask).await? { Reply::json(200, &ask) } else { Err(not_found()) }
}

pub async fn list_asks(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: AskQuery = cx.query()?;
	let workspace = cx.workspace_id().to_string();
	if query.to_coordinator && query.work_item_id.is_some() {
		return Err(Fault::field("work_item_id", "does not go with `to_coordinator`"));
	}
	let about = if query.to_coordinator { Some(workspace.clone()) } else { query.work_item_id.map(String::from) };
	let mut find = Query::default().is("workspace", workspace).in_order(query.order);
	let filters = [("state", query.state.map(word)), ("item", about), ("to", query.to_id)];
	for (field, value) in filters {
		if let Some(value) = value {
			find = find.is(field, value);
		}
	}
	let mut pages = Pages::new(find, query.limit, query.cursor)?;
	let (mut known, mut visible) = (BTreeSet::new(), BTreeSet::new());
	while let Some(AskDoc { ask, .. }) = pages.next(cx).await? {
		let may_see = match &ask.work_item_id {
			None => query.to_coordinator && cx.may_see_ask(&who, &ask).await?,
			Some(id) => {
				if !known.contains(id) {
					let ahead = pages.ahead().iter().filter_map(|doc| doc.ask.work_item_id.as_ref());
					let new: BTreeSet<_> = ahead.chain([id]).filter(|id| !known.contains(*id)).cloned().collect();
					known.extend(new.iter().cloned());
					visible.extend(cx.visible_among(&who, new).await?);
				}
				visible.contains(id)
			}
		};
		if may_see {
			pages.add(ask);
		}
	}
	pages.reply(cx)
}
