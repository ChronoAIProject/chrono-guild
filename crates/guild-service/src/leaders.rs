//! What the leader of a department does: chooses who works, reviews, and decides.

use guild_contract::{ask::*, common::*, error::ErrorCode, ids::*, lifecycle::*, org::*, runtime::*, work::*};

use crate::{
	cx::{Cx, Who},
	docs::*,
	fault::{Fault, refuse},
	store::Query,
	work::passes,
};

impl Cx<'_> {
	pub async fn leader_of(&mut self, item: &WorkItem) -> Result<Option<Party>, Fault> {
		match &item.department_id {
			Some(id) => Ok(Some(self.department(id).await?.department.leader)),
			None => Ok(None),
		}
	}

	pub async fn leads(&mut self, who: &Who, item: &WorkItem) -> Result<bool, Fault> {
		let party = who.party();
		Ok(party.is_some() && self.leader_of(item).await? == party)
	}

	/// The leader, if it is a person who can decide.
	pub async fn leading_person(&mut self, item: &WorkItem) -> Result<Option<Member>, Fault> {
		match self.leader_of(item).await? {
			Some(Party::Member(id)) => Ok(self.member(&id).await?.filter(|m| m.active && m.role >= Role::Member)),
			_ => Ok(None),
		}
	}

	/// Whether an ask can go to this leader. Its agent must be at work, and `access` must allow to start it.
	pub async fn can_lead(&mut self, doc: &ItemDoc, leader: &Party) -> Result<bool, Fault> {
		let id = match leader {
			Party::Member(id) => return Ok(self.member(id).await?.is_some_and(|m| m.active && m.role >= Role::Member)),
			Party::Agent(id) => id,
		};
		let agent = self.agent(id).await?.agent;
		if !agent.enabled || agent.state != AgentState::Active || !self.can_work(&agent).await? {
			return Ok(false);
		}
		let by = doc.given_by.clone().unwrap_or(Actor::System);
		let giver = self.giver(&by, &doc.item.originator).await?;
		let originator = self.giver(&Actor::System, &doc.item.originator).await?;
		Ok(giver.may_start(&agent) && originator.may_start(&agent))
	}

	/// Asks who should do the work. Settling calls this when nothing else holds it.
	pub async fn ask_for_worker(&mut self, doc: &mut ItemDoc, department: &DepartmentId) -> Result<(), Fault> {
		// A replica that does not know this field yet may have dropped it.
		let asks: Vec<AskDoc> = self.tx.find(Query::default().is("item", doc.item.id.as_str())).await?;
		let open = |ask: &&AskDoc| ask.ask.state == AskState::Open && matches!(ask.ask.body, AskBody::Routing { .. });
		if let Some(ask) = asks.iter().find(open) {
			doc.route_ask = Some(ask.ask.id.clone());
			return self.tx.put(doc).await;
		}
		let leader = self.department(department).await?.department.leader;
		let (to, escalated_from) = if self.can_lead(doc, &leader).await? {
			(leader, None)
		} else {
			(Party::Member(self.workspace().workspace.escalation_contact.clone()), Some(leader))
		};
		let Back { declined_reason, unclaimed } = doc.back.clone().unwrap_or_default();
		let ask = self.put_ask(doc, to, AskBody::Routing { declined_reason, unclaimed }, escalated_from).await?;
		doc.route_ask = Some(ask.id);
		self.tx.put(doc).await
	}

	/// The work item moves on without an answer.
	pub async fn withdraw_route(&mut self, doc: &mut ItemDoc) -> Result<(), Fault> {
		let Some(id) = doc.route_ask.take() else { return Ok(()) };
		let mut ask = self.ask(&id).await?;
		if ask.ask.state == AskState::Open {
			self.cancel(doc, &mut ask).await?;
		}
		Ok(())
	}

	/// The department that must find someone else, if it can.
	pub async fn department_for(&mut self, item: &WorkItem) -> Result<Option<Assignee>, Fault> {
		let Some(id) = &item.department_id else { return Ok(None) };
		let active = self.department(id).await?.department.state == Lifecycle::Active;
		Ok(active.then(|| Assignee::Department(id.clone())))
	}

	/// Nobody does the queued work, so a leader chooses someone else. Without one, a person decides.
	pub async fn send_back(&mut self, doc: &mut ItemDoc, back: Back) -> Result<(), Fault> {
		let (cause, reason) = match back.declined_reason {
			Some(_) => (Cause::Declined, StopReason::Declined),
			None => (Cause::Unclaimed, StopReason::Unclaimed),
		};
		let Some(department) = self.department_for(&doc.item).await? else {
			return self.stop(doc, cause, reason, back.declined_reason).await;
		};
		doc.item.returns += 1;
		let most = self.limits(&doc.item).await?.max_returns;
		let note = back.declined_reason.clone();
		// Whoever gave the work still answers for whom it starts.
		let given_by = doc.given_by.take();
		self.set_assignee(doc, Some(department)).await?;
		(doc.given_by, doc.back) = (given_by, Some(back));
		if most.is_some_and(|most| doc.item.returns >= most.saturating_mul(1 + passes(doc, StopReason::Returns))) {
			return self.stop(doc, Cause::LimitReached, StopReason::Returns, note).await;
		}
		self.go(doc, Cause::Reassign, note).await
	}

	pub async fn answer_route(
		&mut self,
		who: &Who,
		doc: &mut ItemDoc,
		mut ask: AskDoc,
		answer: Answer,
		usage: Option<Usage>,
	) -> Result<Ask, Fault> {
		let Answer::Routing { assignee, note } = answer.clone() else {
			return Err(Fault::field("/answer/kind", "must be `routing`, like the ask"));
		};
		if doc.item.status != Status::Queued {
			return Err(refuse(ErrorCode::InvalidState, "The work item is not in the queue.").current(doc.item.status));
		}
		let assignee = match assignee {
			Party::Agent(id) => Assignee::Agent(id),
			Party::Member(id) => Assignee::Member(id),
		};
		self.may_give_as(who, doc, &assignee, "/answer/assignee/id").await?;
		self.add_usage(doc, usage).await?;
		ask.ask.answered_by = Some(ask.ask.to.clone());
		self.answered(doc, &mut ask, answer).await?;
		doc.route_ask = None;
		self.give(doc, Some(assignee), note).await?;
		Ok(ask.ask)
	}

	/// The department has another leader or another way to route. Whoever leads it now is asked, and sees
	/// its open work.
	pub async fn new_leader(&mut self, department: &Department) -> Result<(), Fault> {
		let open = Query::default().is("department", department.id.as_str()).is("open", 1);
		for mut doc in self.tx.find::<ItemDoc>(open).await? {
			self.withdraw_route(&mut doc).await?;
			doc.involved.insert(party_id(&department.leader).to_owned());
			self.tx.put(&doc).await?;
			if doc.item.status == Status::InReview && doc.item.review == ReviewPolicy::Leader {
				self.replace_reviewer(&mut doc).await?;
			}
			self.recheck.insert(crate::store::Doc::key(&doc));
		}
		Ok(())
	}
}
