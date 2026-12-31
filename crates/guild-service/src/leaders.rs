//! What the leader of a department does: chooses who works, reviews, and decides. The coordinator of the
//! workspace chooses who does the work that is in no department.

use guild_contract::{ask::*, common::*, error::ErrorCode, ids::*, lifecycle::*, org::*, runtime::*, work::*};

use crate::{
	boxed::boxed,
	cx::{Cx, Who},
	docs::*,
	fault::{Fault, refuse},
	store::Query,
	teams::Takers,
	work::passes,
};

/// Who chooses again when nobody does the work.
pub enum Router {
	Department(DepartmentId),
	Coordinator(AgentId),
}

impl Router {
	/// Whom the work is given to while it waits for the choice.
	pub fn assignee(&self) -> Option<Assignee> {
		match self {
			Self::Department(id) => Some(id.clone().into()),
			Self::Coordinator(_) => None,
		}
	}
}

/// Whether the agent takes work and asks, as far as it says itself.
pub fn is_up(agent: &Agent) -> bool {
	agent.enabled && agent.state == AgentState::Active && agent.takes_work
}

impl Cx<'_> {
	pub async fn leader_of(&mut self, item: &StoredItem) -> Result<Option<AgentId>, Fault> {
		match &item.department_id {
			Some(id) => Ok(self.department(id).await?.leader().cloned()),
			None => Ok(None),
		}
	}

	pub async fn leads(&mut self, who: &Who, item: &StoredItem) -> Result<bool, Fault> {
		let Some(Party::Agent(id)) = who.party() else { return Ok(false) };
		Ok(self.leader_of(item).await? == Some(id))
	}

	/// Whether an ask can go to this leader.
	pub async fn can_lead(&mut self, doc: &ItemDoc, id: &AgentId) -> Result<bool, Fault> {
		Ok(self.why_not_lead(doc, id).await?.is_none())
	}

	/// Why no ask can go to this leader. Its agent must be at work and in reach, and `access` must allow to start it.
	/// Whoever named an agent for a question or a review chose to wait for it, so this is not for them.
	pub async fn why_not_lead(&mut self, doc: &ItemDoc, id: &AgentId) -> Result<Option<PassReason>, Fault> {
		let agent = self.agent(id).await?.agent;
		match self.why_away(&agent).await? {
			None if !self.may_do(&agent, doc).await? => Ok(Some(PassReason::NoAccess)),
			None if !self.in_reach(&agent).await? => Ok(Some(PassReason::Disconnected)),
			away => Ok(away),
		}
	}

	/// Who gets a question for this person, which is one of the leads if the workspace wants that. If none of them can
	/// answer now, the person gets it, and the first of them is named with what is in its way.
	pub async fn who_hears(
		&mut self,
		doc: &ItemDoc,
		who: &Who,
		person: &MemberId,
	) -> Result<(Party, Option<(Party, PassReason)>), Fault> {
		let them = Party::Member(person.clone());
		let Who::Agent(asks, _) = who else { return Ok((them, None)) };
		let Workspace { questions_to_people, coordinator, .. } = &self.workspace().workspace;
		let coordinator = coordinator.clone();
		if *questions_to_people != QuestionsToPeople::ThroughLead || coordinator.as_ref() == Some(&asks.id) {
			return Ok((them, None));
		}
		let is_from_them = doc.given_by.as_ref() == Some(&Actor::Member(person.clone()));
		let straight = matches!(doc.assignment(), Some(Assignee::Agent(_))) && is_from_them;
		if straight || self.leads_somewhere(&asks.id).await? || self.used_up(Some(doc)).await?.is_some() {
			return Ok((them, None));
		}
		let giver = match &doc.given_by {
			Some(Actor::Agent(id)) => Some(id.clone()),
			_ => None,
		};
		let leader = match self.router_for(&doc.item).await? {
			Some(Router::Department(id)) => self.department(&id).await?.leader().cloned(),
			_ => None,
		};
		let above = match self.parent_holder(&doc.item).await? {
			Some(Party::Agent(id)) => Some(id),
			_ => None,
		};
		let mut missed = None;
		for lead in [giver, leader, above, coordinator].into_iter().flatten().filter(|id| *id != asks.id) {
			match self.why_not_lead(doc, &lead).await? {
				None => return Ok((Party::Agent(lead), None)),
				Some(why) => missed = missed.or(Some((Party::Agent(lead), why))),
			}
		}
		Ok((them, missed))
	}

	/// Whether the agent leads a department that is in use.
	async fn leads_somewhere(&mut self, id: &AgentId) -> Result<bool, Fault> {
		let with_it: Vec<DepartmentDoc> = self.tx.find(Query::default().is("member", id.as_str())).await?;
		Ok(with_it.iter().any(|doc| doc.department.state == Lifecycle::Active && doc.leader() == Some(id)))
	}

	/// Whether the agent can do something now, by what Guild stores. A claim also settles other work with this, and
	/// must not ask NyxID for it.
	pub async fn is_on(&mut self, agent: &Agent) -> Result<bool, Fault> {
		Ok(is_up(agent) && self.has_runtime(agent).await? && self.idle(&[agent]).await?.is_empty())
	}

	/// Why Guild cannot choose this agent to lead or to answer now. None if it can, whoever the ask is for.
	pub async fn why_away(&mut self, agent: &Agent) -> Result<Option<PassReason>, Fault> {
		if agent.state == AgentState::Archived {
			return Ok(Some(PassReason::Gone));
		}
		if is_up(agent) && !self.has_runtime(agent).await? {
			return Ok(Some(PassReason::Disconnected));
		}
		let there = self.is_on(agent).await? && self.owner_works(agent).await?;
		Ok((!there).then_some(PassReason::AgentStopped))
	}

	/// Asks who should do the work. Settling calls this when nothing else holds it.
	pub async fn ask_for_worker(&mut self, doc: &mut ItemDoc, router: Router) -> Result<(), Fault> {
		// A replica that does not know this field yet may have dropped it.
		let mut passed = None;
		let open = |AskDoc { ask, .. }: AskDoc| {
			if !matches!(ask.body, AskBody::Routing { .. }) {
				return None;
			}
			// A worker chosen by the contact may decline too. Keep that
			// choice with the contact until they return it to the department.
			if doc.item.step.is_some() {
				passed = match (ask.state, ask.to) {
					(AskState::Answered, Party::Member(_)) => ask.escalated_from.zip(ask.pass_reason),
					(AskState::Canceled, agent @ Party::Agent(_)) => Some(agent).zip(ask.pass_reason),
					_ => None,
				};
			}
			(ask.state == AskState::Open).then_some(ask.id)
		};
		let asks = self.tx.sift(Query::default().is("item", doc.item.id.as_str()), open).await?;
		if let Some(ask) = asks.into_iter().next() {
			doc.route_ask = Some(ask);
			return self.tx.put(doc).await;
		}
		let leader = match router {
			Router::Department(id) => self.department(&id).await?.leader().cloned(),
			Router::Coordinator(id) => Some(id),
		};
		let why = match (&leader, passed) {
			(Some(id), Some((Party::Agent(was), why))) if id == &was => Some(why),
			(Some(id), _) => self.why_not_lead(doc, id).await?,
			_ => None,
		};
		let (to, instead_of) = match leader.map(Party::Agent) {
			Some(leader) if why.is_none() => (leader, None),
			leader => {
				let contact = self.workspace().workspace.escalation_contact.clone();
				if doc.item.step.is_some() && !self.works_here(&contact).await? {
					return Ok(());
				}
				(Party::Member(contact), leader.zip(why))
			}
		};
		let Back { declined_reason, unclaimed } = doc.back.clone().unwrap_or_default();
		let ask = self.put_ask(doc, to, AskBody::Routing { declined_reason, unclaimed }, instead_of).await?;
		doc.route_ask = Some(ask.id);
		self.tx.put(doc).await
	}

	/// The work item moves on without an answer.
	pub async fn withdraw_route(&mut self, doc: &mut ItemDoc) -> Result<(), Fault> {
		let Some(id) = doc.route_ask.take() else { return Ok(()) };
		let mut ask = self.ask(&id).await?;
		if ask.ask.state == AskState::Open {
			self.cancel(Some(doc), &mut ask).await?;
		}
		Ok(())
	}

	/// An assignment without a worker returns the routing choice to
	/// the approved department. Only the person holding it may do so.
	pub async fn can_return_step(&mut self, who: &Who, doc: &ItemDoc) -> Result<bool, Fault> {
		let (Who::Member(person), Some(id)) = (who, &doc.route_ask) else { return Ok(false) };
		if !self.app.contracts || doc.item.step.is_none() || doc.item.status != Status::Queued {
			return Ok(false);
		}
		let ask = self.ask(id).await?.ask;
		Ok(ask.state == AskState::Open
			&& matches!(ask.body, AskBody::Routing { .. })
			&& ask.to == Party::Member(person.id.clone())
			&& self.step_department(&doc.item).await?.is_some_and(|dept| doc.item.assignee.as_ref() == Some(&dept)))
	}

	// A leader can name one member of a department. The approval still
	// determines which department and role may take the next offer.
	pub async fn step_assignment(&mut self, item: &StoredItem) -> Result<Option<Assignee>, Fault> {
		let Some(step) = &item.step else { return Ok(None) };
		let Some(name) = &step.role else { return Ok(None) };
		let run: ContractRunDoc =
			self.tx.get(&within(&self.workspace_id(), &step.run_item_id)).await?.ok_or_else(crate::fault::not_found)?;
		Ok(run.approval.roles.get(name).cloned())
	}

	pub async fn step_department(&mut self, item: &StoredItem) -> Result<Option<Assignee>, Fault> {
		let assignment = self.step_assignment(item).await?;
		if let Some(Assignee::Department { id, .. }) = &assignment
			&& self.department(id).await?.department.state == Lifecycle::Active
		{
			return Ok(assignment);
		}
		Ok(None)
	}

	/// Whoever must find someone else, if there is anyone: the department, else the coordinator.
	pub async fn router_for(&mut self, item: &StoredItem) -> Result<Option<Router>, Fault> {
		if let Some(id) = &item.department_id
			&& self.department(id).await?.department.state == Lifecycle::Active
		{
			return Ok(Some(Router::Department(id.clone())));
		}
		Ok(self.workspace().workspace.coordinator.clone().map(Router::Coordinator))
	}

	/// Whoever must say now who does the work. Work for a role goes to those who have it, whatever the `routing` is, so
	/// the leader is asked only if none of them could ever take it.
	pub async fn led(&mut self, doc: &ItemDoc, for_role: Option<&Takers>) -> Result<Option<Router>, Fault> {
		match &doc.item.assignee {
			None => Ok(self.workspace().workspace.coordinator.clone().map(Router::Coordinator)),
			Some(Assignee::Department { id, .. }) => {
				let led = doc.back.is_some()
					|| match for_role {
						Some(takers) => takers.candidates.is_empty() && !takers.busy,
						None => self.department(id).await?.department.routing == Routing::Leader,
					};
				Ok(led.then(|| Router::Department(id.clone())))
			}
			Some(_) => Ok(None),
		}
	}

	/// Nobody does the queued work, so a leader or the coordinator chooses someone else. Without
	/// one, a person decides.
	pub async fn send_back(&mut self, doc: &mut ItemDoc, back: Back) -> Result<(), Fault> {
		let (cause, reason) = match back.declined_reason {
			Some(_) => (Cause::Declined, StopReason::Declined),
			None => (Cause::Unclaimed, StopReason::Unclaimed),
		};
		if doc.must_keep_holder() {
			return boxed(|| self.stop(doc, cause, reason, back.declined_reason)).await;
		}
		let mut to = if doc.item.step.is_some() {
			let Some(department) = self.step_department(&doc.item).await? else {
				return boxed(|| self.stop(doc, cause, reason, back.declined_reason)).await;
			};
			Some(department)
		} else {
			let Some(router) = self.router_for(&doc.item).await? else {
				return boxed(|| self.stop(doc, cause, reason, back.declined_reason)).await;
			};
			router.assignee()
		};
		doc.item.returns += 1;
		let most = self.limits(&doc.item).await?.max_returns;
		let note = back.declined_reason.clone();
		// Whoever gave the work still answers for whom it starts.
		let given_by = doc.given_by.take();
		if let (Some(Assignee::Department { role, .. }), Some(was)) = (&mut to, doc.role()) {
			*role = Some(was.to_owned());
		}
		self.set_assignee(doc, to).await?;
		(doc.given_by, doc.back) = (given_by, Some(back));
		if most.is_some_and(|most| doc.item.returns >= most.saturating_mul(1 + passes(doc, StopReason::Returns))) {
			return boxed(|| self.stop(doc, Cause::LimitReached, StopReason::Returns, note)).await;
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
			return Err(refuse(ErrorCode::InvalidState, "The work item is not in the queue.").is(doc.item.status));
		}
		if matches!(assignee, Assignee::Department { .. }) && doc.item.assignee.is_some() {
			return Err(Fault::field("/answer/assignee/type", "must not be `department`, because the work is in one"));
		}
		self.may_give_as(who, doc, &assignee, "/answer/assignee/id").await?;
		if doc.item.step.is_some() {
			let party = match &assignee {
				Assignee::Agent(id) => Party::Agent(id.clone()),
				Assignee::Member(id) => Party::Member(id.clone()),
				_ => return Err(Fault::field("/answer/assignee", "must name a worker for this step")),
			};
			self.contract_worker(doc, &party).await?;
		}
		self.add_usage(doc, &mut ask, usage).await?;
		ask.ask.answered_by = Some(ask.ask.to.clone());
		self.answered(Some(doc), &mut ask, answer).await?;
		doc.route_ask = None;
		self.give(doc, Some(assignee), note).await?;
		Ok(ask.ask)
	}

	/// The workspace had this coordinator and has another one now, or none. What the old one was asked as the
	/// coordinator goes to the new one, or to the escalation contact.
	pub async fn new_coordinator(&mut self, old: &AgentId) -> Result<(), Fault> {
		let another = self.workspace().workspace.coordinator.is_some();
		for key in self.asks_to([old.as_str()]).await? {
			let Some(ask) = self.tx.get::<AskDoc>(&key).await? else { continue };
			let Some(on) = &ask.ask.work_item_id else {
				self.ask_new_coordinator(ask).await?;
				continue;
			};
			let mut doc = self.item(on).await?;
			match ask.ask.body {
				AskBody::Routing { .. } if doc.item.assignee.is_none() => {}
				// It stood in for a leader.
				AskBody::Review { .. } if ask.ask.escalated_from.is_some() => {}
				_ => continue,
			}
			if !another {
				self.escalate(ask, PassReason::NotCoordinator, None).await?;
			} else if matches!(ask.ask.body, AskBody::Review { .. }) {
				self.replace_reviewer(&mut doc).await?;
			} else {
				self.withdraw_route(&mut doc).await?;
				self.tx.put(&doc).await?;
				self.recheck.insert(crate::store::Doc::key(&doc));
			}
		}
		Ok(())
	}

	/// The department has another leader or another way to route. Whoever leads it now is asked, and sees
	/// its open work.
	pub async fn new_leader(&mut self, department: &DepartmentDoc, changed: bool) -> Result<(), Fault> {
		let open = Query::default().is("department", department.department.id.as_str()).is("open", 1);
		let open = self.tx.keys_of::<ItemDoc>(open).await?;
		self.tx.load::<ItemDoc>(open.clone()).await?;
		for key in open {
			let Some(mut doc) = self.tx.get::<ItemDoc>(&key).await? else { continue };
			self.withdraw_route(&mut doc).await?;
			doc.involved.extend(department.leader().map(ToString::to_string));
			self.tx.put(&doc).await?;
			if changed
				&& doc.item.status == Status::InReview
				&& !doc.keep_reviewer
				&& matches!(doc.item.review, ReviewPolicy::Leader { .. })
			{
				self.replace_reviewer(&mut doc).await?;
			}
			self.recheck.insert(crate::store::Doc::key(&doc));
		}
		Ok(())
	}
}
