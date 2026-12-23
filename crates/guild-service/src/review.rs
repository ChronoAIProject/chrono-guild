//! Who checks a result. A review is an ask, and nobody reviews what they worked on.

use std::collections::BTreeSet;

use guild_contract::{
	ask::*, common::*, error::ErrorCode, event::*, ids::*, lifecycle::*, org::*, runtime::*, work::*,
};

use crate::{
	asks::DEFAULT_ESCALATION_SECONDS,
	cx::{Cx, Who},
	docs::*,
	fault::{Fault, refuse},
	store::Query,
	work::{ask_changed, not_built, passes},
};

fn not_independent(detail: &str) -> Fault {
	refuse(ErrorCode::NotIndependent, detail)
}

impl Cx<'_> {
	/// Checks a reviewer who is named for the work item, or for one that is being created.
	pub async fn check_review(
		&mut self,
		who: &Who,
		originator: &MemberId,
		review: &ReviewPolicy,
		doc: Option<&ItemDoc>,
	) -> Result<(), Fault> {
		let reviewer = match review {
			ReviewPolicy::None => return Ok(()),
			ReviewPolicy::Leader => return Err(not_built("departments")),
			ReviewPolicy::Reviewer { reviewer } => reviewer,
		};
		let to = match reviewer.clone() {
			Party::Agent(id) => Assignee::Agent(id),
			Party::Member(id) => Assignee::Member(id),
		};
		self.check_party(who, originator, &to, "/review/reviewer/id").await?;
		if let Some(doc) = doc {
			let (mut busy, below) = self.workers(doc).await?;
			busy.extend(
				below
					.iter()
					.filter(|d| !d.item.status.is_terminal())
					.filter_map(|d| d.item.assignee.as_ref().map(|a| assignee_id(a).to_owned())),
			);
			if busy.contains(party_id(reviewer)) {
				return Err(not_independent("The reviewer has this work, or a part of it."));
			}
		}
		Ok(())
	}

	/// Refuses to give work to whoever is named to review it or something above it.
	pub async fn not_the_reviewer(
		&mut self,
		assignee: &Assignee,
		review: &ReviewPolicy,
		parent: Option<&WorkItemId>,
	) -> Result<(), Fault> {
		if self.reviewers(review, parent).await?.contains(assignee_id(assignee)) {
			return Err(not_independent("The assignee is named to review this work."));
		}
		Ok(())
	}

	/// Whoever is named to review the work or something above it.
	pub async fn reviewers(
		&mut self,
		review: &ReviewPolicy,
		parent: Option<&WorkItemId>,
	) -> Result<BTreeSet<String>, Fault> {
		let (mut review, mut parent) = (review.clone(), parent.cloned());
		let mut found = BTreeSet::new();
		loop {
			if let ReviewPolicy::Reviewer { reviewer } = &review {
				found.insert(party_id(reviewer).to_owned());
			}
			let Some(id) = parent else { return Ok(found) };
			let above = self.item(&id).await?.item;
			(review, parent) = (above.review, above.parent_id);
		}
	}

	/// Everyone who held a run of the work item or of anything below it, and all those work items.
	async fn workers(&mut self, doc: &ItemDoc) -> Result<(BTreeSet<String>, Vec<ItemDoc>), Fault> {
		let (mut workers, mut all, mut left) = (BTreeSet::new(), vec![], vec![doc.clone()]);
		while let Some(doc) = left.pop() {
			let id = doc.item.id.as_str();
			let runs: Vec<RunDoc> = self.tx.find(Query::default().is("item", id)).await?;
			workers.extend(runs.iter().map(|d| party_id(&d.run.holder).to_owned()));
			left.extend(self.tx.find::<ItemDoc>(Query::default().is("parent", id)).await?);
			all.push(doc);
		}
		Ok((workers, all))
	}

	/// Whether this one can review the result now.
	async fn may_review(&mut self, doc: &ItemDoc, party: &Party) -> Result<bool, Fault> {
		let here = match party {
			Party::Agent(id) => {
				let found: Option<AgentDoc> = self.tx.get(&within(&self.workspace_id(), id)).await?;
				found.is_some_and(|d| d.agent.state == AgentState::Active)
			}
			Party::Member(id) => self.member(id).await?.is_some_and(|m| m.active && m.role >= Role::Member),
		};
		Ok(here && !self.workers(doc).await?.0.contains(party_id(party)))
	}

	/// The work item is `in_review`. Puts the result to its reviewer, or to the escalation contact.
	pub async fn ask_reviewer(&mut self, doc: &mut ItemDoc, run_id: RunId) -> Result<(), Fault> {
		let ReviewPolicy::Reviewer { reviewer } = doc.item.review.clone() else {
			return Err(Fault::Internal("the work item has no reviewer".into()));
		};
		let contact = Party::Member(self.workspace().workspace.escalation_contact.clone());
		let (to, escalated_from) = if self.may_review(doc, &reviewer).await? {
			(reviewer, None)
		} else if self.may_review(doc, &contact).await? {
			(contact, Some(reviewer))
		} else {
			return self.stop(doc, Cause::NoReviewer, StopReason::NoReviewer, None).await;
		};
		// A reviewer has to see the work.
		doc.involved.insert(party_id(&to).to_owned());
		self.tx.put(doc).await?;
		let late = matches!(to, Party::Agent(_)).then(|| self.after(DEFAULT_ESCALATION_SECONDS.into()));
		let ask = Ask {
			id: self.id(),
			revision: Revision(1),
			work_item_id: doc.item.id.clone(),
			from: Actor::System,
			to,
			body: AskBody::Review { run_id, round: doc.item.revisions_requested + 1 },
			state: AskState::Open,
			answer: None,
			answered_by: None,
			escalates_at: late,
			escalated_from,
			created_at: self.time(),
			answered_at: None,
		};
		let outages_before_ms = crate::outage::read(self).await?.total_ms();
		let stored = AskDoc { workspace_id: self.workspace_id(), ask: ask.clone(), line: None, outages_before_ms };
		self.tx.put(&stored).await?;
		if matches!(ask.to, Party::Agent(_)) {
			// It counts and is not refused, so that finished work never waits for the period.
			self.charge(&doc.item, 1, 0).await?;
		}
		self.emit_about(doc, EventBody::AskCreated(ask_changed(&ask))).await?;
		Ok(())
	}

	/// The reviewer is gone or too late. `false` if the escalation contact worked on it too, and a person
	/// must decide.
	pub async fn contact_reviews(&mut self, ask: &mut AskDoc) -> Result<bool, Fault> {
		let mut doc = self.item(&ask.ask.work_item_id).await?;
		let contact = Party::Member(self.workspace().workspace.escalation_contact.clone());
		if self.may_review(&doc, &contact).await? {
			return Ok(true);
		}
		self.cancel(&doc, ask).await?;
		self.stop(&mut doc, Cause::NoReviewer, StopReason::NoReviewer, None).await?;
		Ok(false)
	}

	/// A person named another reviewer during the review.
	pub async fn replace_reviewer(&mut self, doc: &mut ItemDoc) -> Result<(), Fault> {
		let asks: Vec<AskDoc> = self.tx.find(Query::default().is("item", doc.item.id.as_str())).await?;
		for mut ask in asks.into_iter().filter(|ask| ask.ask.state == AskState::Open) {
			if let AskBody::Review { run_id, .. } = ask.ask.body.clone() {
				self.cancel(doc, &mut ask).await?;
				return self.ask_reviewer(doc, run_id).await;
			}
		}
		Err(Fault::Internal("a work item in review has no open ask for it".into()))
	}

	pub async fn answer_review(
		&mut self,
		doc: &mut ItemDoc,
		mut ask: AskDoc,
		answer: Answer,
		usage: Option<Usage>,
	) -> Result<Ask, Fault> {
		let Answer::Review { verdict, feedback } = answer.clone() else {
			return Err(Fault::field("/answer/kind", "must be `review`, like the ask"));
		};
		if verdict == Verdict::RequestChanges && feedback.trim().is_empty() {
			return Err(Fault::field("/answer/feedback", "is required for `request_changes`"));
		}
		if self.workers(doc).await?.0.contains(party_id(&ask.ask.to)) {
			return Err(not_independent("You worked on this, so you cannot review it."));
		}
		self.add_usage(doc, usage).await?;
		ask.ask.answered_by = Some(ask.ask.to.clone());
		self.answered(doc, &mut ask, answer).await?;
		match verdict {
			Verdict::Approve => self.go(doc, Cause::Approve, None).await?,
			Verdict::RequestChanges => {
				doc.item.revisions_requested += 1;
				doc.ready_ms = 0;
				let most = self.limits(&doc.item).await?.max_revisions;
				let allowed = 1 + passes(doc, StopReason::Revisions);
				if most.is_some_and(|most| doc.item.revisions_requested >= most.saturating_mul(allowed)) {
					self.stop(doc, Cause::LimitReached, StopReason::Revisions, None).await?;
				} else {
					self.go(doc, Cause::RequestChanges, None).await?;
				}
			}
			Verdict::Unknown => return Err(Fault::field("/answer/verdict", "is not known")),
		}
		Ok(ask.ask)
	}
}
