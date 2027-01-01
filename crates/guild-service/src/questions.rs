//! Questions to the coordinator about the workspace as a whole. Such an ask belongs to no work item.

use std::collections::BTreeSet;

use guild_contract::{
	ask::*,
	common::*,
	error::ErrorCode,
	event::{AskChanged, EventBody},
	org::*,
	runtime::*,
};

use crate::{
	asks::DEFAULT_ESCALATION_SECONDS,
	bills::no_spend_from_holder,
	cx::{Cx, Reply, Who},
	docs::*,
	fault::{Fault, not_found, refuse},
	org::{forbidden, next},
	store::Query,
	work::{ask_changed, at_limit},
};

/// Questions to the coordinator that can be open in one workspace.
const MAX_OPEN: usize = 20;

impl Cx<'_> {
	/// Tells whoever may see the work item, or, without one, whoever asked and whoever was asked.
	pub async fn emit_ask(
		&mut self,
		doc: Option<&ItemDoc>,
		ask: &Ask,
		body: fn(AskChanged) -> EventBody,
	) -> Result<(), Fault> {
		let body = body(ask_changed(ask));
		if let Some(doc) = doc {
			self.emit_about(doc, body).await?;
		} else {
			let visible = parties(ask).into_iter().map(str::to_owned).collect();
			self.emit(ask.id.as_str(), visible, body).await?;
		}
		Ok(())
	}

	pub async fn may_see_ask(&mut self, who: &Who, ask: &Ask) -> Result<bool, Fault> {
		if let Some(id) = &ask.work_item_id {
			let doc = self.item(id).await?;
			return self.may_see(who, &doc).await;
		}
		let Some(connection) = who.connection() else { return Ok(true) };
		if connection.scopes.contains(&Scope::WorkspaceRead) {
			return Ok(true);
		}
		let own = self.own_ids(who).await?;
		Ok(parties(ask).iter().any(|id| own.contains(*id)))
	}

	/// The coordinator, if it can answer whoever asks. Else the person who stands in for everyone, and why.
	async fn who_answers(&mut self, from: &Actor) -> Result<Option<(Party, Option<(Party, PassReason)>)>, Fault> {
		let workspace = &self.workspace().workspace;
		let contact = workspace.escalation_contact.clone();
		let Some(id) = workspace.coordinator.clone() else { return Ok(None) };
		let agent = self.agent(&id).await?.agent;
		let why = match self.why_away(&agent).await? {
			None if self.may_ask(&agent, from).await? => return Ok(Some((Party::Agent(id), None))),
			away => away.unwrap_or(PassReason::NoAccess),
		};
		let is_them = *from == Actor::Member(contact.clone());
		Ok((!is_them).then_some((Party::Member(contact), Some((Party::Agent(id), why)))))
	}

	/// Another coordinator has to answer now. The ask keeps its id.
	pub async fn ask_new_coordinator(&mut self, mut doc: AskDoc) -> Result<(), Fault> {
		let asks_itself = self.workspace().workspace.coordinator.as_ref().map(|id| Actor::Agent(id.clone()));
		if asks_itself.as_ref() == Some(&doc.ask.from) {
			return self.cancel(None, &mut doc).await;
		}
		let Some((to @ Party::Agent(_), _)) = self.who_answers(&doc.ask.from.clone()).await? else {
			return self.escalate(doc, PassReason::NotCoordinator, None).await;
		};
		// It starts an agent, like a new question.
		if self.used_up(None).await?.is_some() {
			return self.escalate(doc, PassReason::NotCoordinator, None).await;
		}
		let ask = &mut doc.ask;
		ask.to = to;
		ask.escalates_at = Some(self.after(DEFAULT_ESCALATION_SECONDS.into()));
		ask.revision = next(ask.revision);
		doc.outages_before_ms = self.away_ms().await?;
		doc.counted = self.count_ask(None, &doc.ask.to).await?;
		self.bill_ask(&mut doc).await?;
		self.put_to_them(None, &mut doc).await
	}

	/// Whoever asked is gone, or everyone is.
	pub async fn withdraw_questions(&mut self, from: Option<&str>) -> Result<(), Fault> {
		for mut doc in self.open_questions().await? {
			if from.is_none_or(|id| actor_id(&doc.ask.from) == Some(id)) {
				self.cancel(None, &mut doc).await?;
			}
		}
		Ok(())
	}

	async fn open_questions(&mut self) -> Result<Vec<AskDoc>, Fault> {
		let here = self.workspace_id();
		self.tx.find(Query::default().is("open_on", here.as_str())).await
	}

	pub async fn withdraw_question(&mut self, who: &Who, mut doc: AskDoc) -> Result<Reply, Fault> {
		if !self.may_see_ask(who, &doc.ask).await? {
			return Err(not_found());
		}
		let is_admin = matches!(who, Who::Member(member) if member.role >= Role::Admin);
		if !is_admin && doc.ask.from != who.actor() {
			return Err(forbidden("Only whoever asked or an admin may do this."));
		}
		if doc.ask.state != AskState::Open {
			let why = "Only an open question can be withdrawn.";
			return Err(refuse(ErrorCode::InvalidState, why).is(doc.ask.state));
		}
		self.cancel(None, &mut doc).await?;
		Reply::json(200, &doc.ask)
	}

	/// Adds what an agent used for a question that is about no work item.
	pub async fn add_usage_for_all(&mut self, doc: &mut AskDoc, usage: Option<Usage>) -> Result<(), Fault> {
		no_spend_from_holder(doc.ask.spend_reporter.is_some(), usage.as_ref())?;
		let Some(usage) = usage else { return Ok(()) };
		self.count_use(None, &doc.ask.to, usage, &mut doc.counted).await
	}

	pub async fn answer_for_all(
		&mut self,
		mut doc: AskDoc,
		answer: Answer,
		usage: Option<Usage>,
	) -> Result<Ask, Fault> {
		if matches!(answer, Answer::Question { note: Some(_), .. }) {
			return Err(Fault::field("/answer/note", "only a request for another plan can carry feedback"));
		}
		if !matches!(answer, Answer::Question { .. }) {
			return Err(Fault::field("/answer/kind", "must be `question`, like the ask"));
		}
		self.add_usage_for_all(&mut doc, usage).await?;
		doc.ask.answered_by = Some(doc.ask.to.clone());
		self.answered(None, &mut doc, answer).await?;
		Ok(doc.ask)
	}
}

/// Whoever asked, and whoever is or was asked.
fn parties(ask: &Ask) -> BTreeSet<&str> {
	let asked = ask.escalated_from.iter().chain([&ask.to]).map(party_id);
	asked.chain(actor_id(&ask.from)).collect()
}

pub async fn ask_coordinator(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: AskCoordinator = cx.body()?;
	cx.open_workspace()?;
	match &who {
		Who::Member(member) if member.role >= Role::Member => {}
		Who::Member(_) => return Err(forbidden("This needs the role `member` or higher.")),
		Who::Agent(agent, _) if cx.workspace().workspace.coordinator.as_ref() == Some(&agent.id) => {
			return Err(forbidden("The coordinator cannot ask itself."));
		}
		Who::Agent(_, connection) if connection.scopes.contains(&Scope::WorkspaceRead) => {}
		Who::Agent(..) => {
			return Err(forbidden("The answer can tell about all work, so an agent needs `workspace_read` to ask."));
		}
		Who::Runtime(_) => return Err(forbidden("A runtime asks for one of its agents.")),
	}
	let from = who.actor();
	let open = cx.open_questions().await?;
	if open.iter().any(|doc| doc.ask.from == from) {
		let why = "Your last question is still open. Wait for its answer or withdraw it.";
		return Err(Fault::Refused(at_limit(why, StopReason::OpenAsks)));
	}
	if open.len() >= MAX_OPEN {
		let why = "As many questions wait for the coordinator as may.";
		return Err(Fault::Refused(at_limit(why, StopReason::OpenAsks)));
	}
	let Some((to, instead_of)) = cx.who_answers(&from).await? else {
		return Err(refuse(ErrorCode::InvalidState, "There is no coordinator that can answer you now."));
	};
	let starts_agent = matches!(to, Party::Agent(_));
	if starts_agent && let Some(used) = cx.used_up(None).await? {
		return Err(used.refusal("No more agents can start in this period.", &who));
	}
	let (escalated_from, pass_reason) = instead_of.unzip();
	let ask = Ask {
		id: cx.id(),
		revision: Revision(1),
		work_item_id: None,
		from,
		to,
		meant_for: None,
		body: AskBody::Question { text: wanted.text, choices: vec![], closed: false },
		state: AskState::Open,
		answer: None,
		answered_by: None,
		escalates_at: starts_agent.then(|| cx.after(DEFAULT_ESCALATION_SECONDS.into())),
		escalated_from,
		pass_reason,
		pass_note: None,
		spend_reporter: None,
		extensions: wanted.extensions,
		created_at: cx.time(),
		answered_at: None,
	};
	let outages_before_ms = cx.away_ms().await?;
	let (workspace_id, counted) = (cx.workspace_id(), cx.count_ask(None, &ask.to).await?);
	let mut stored =
		AskDoc { workspace_id, ask, line: None, outages_before_ms, untold: false, counted, bills: vec![], begun: None };
	cx.bill_ask(&mut stored).await?;
	cx.put_to_them(None, &mut stored).await?;
	Reply::json(201, &stored.ask)
}
