//! Who checks a result, by answering an ask or doing separate work.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{ask::*, common::*, error::ErrorCode, ids::*, lifecycle::*, runtime::*, work::*};

use crate::{
	boxed::boxed,
	cx::{Cx, ENOUGH_BYTES, Who},
	docs::*,
	fault::{Fault, refuse},
	leaders::is_up,
	store::Query,
	work::passes,
};

/// A client that only knows the leader policy can send it back without the role.
pub fn keep_role(review: &mut ReviewPolicy, old: &ReviewPolicy, sent: &serde_json::Value) {
	if let (ReviewPolicy::Leader { role }, ReviewPolicy::Leader { role: kept }) = (review, old)
		&& sent.get("role").is_none()
	{
		role.clone_from(kept);
	}
}

fn not_independent(detail: &str) -> Fault {
	refuse(ErrorCode::NotIndependent, detail)
}

/// The part workers of one order, and everyone to leave out when checking it.
#[derive(Default)]
pub(crate) struct StepWorkers {
	parts: BTreeMap<String, Party>,
	assigned: BTreeMap<WorkItemId, Party>,
	pub holder: Option<Party>,
	busy: BTreeSet<String>,
}

impl StepWorkers {
	pub fn assigned_and_parts(&self) -> impl Iterator<Item = &Party> {
		self.assigned.values().chain(self.parts.values())
	}

	fn busy(&self) -> BTreeSet<String> {
		let mut busy = self.busy.clone();
		busy.extend(self.assigned.values().map(|p| party_id(p).to_owned()));
		busy
	}

	fn ran(&mut self, party: Party, part: bool) {
		let id = party_id(&party).to_owned();
		self.busy.insert(id.clone());
		if part {
			self.parts.insert(id, party);
		}
	}
}

pub(crate) fn named(assignee: &Assignee) -> Option<Party> {
	match assignee {
		Assignee::Member(id) => Some(Party::Member(id.clone())),
		Assignee::Agent(id) => Some(Party::Agent(id.clone())),
		Assignee::Department { .. } => None,
	}
}

const REVIEWS_PER_ITEM: usize = 20;

impl Cx<'_> {
	/// Each source has its own limit. Fewer than 20 reviews can show because Guild
	/// checks which work items the caller may see after it applies the limit.
	pub async fn reviews<'a>(
		&mut self,
		who: &Who,
		items: impl IntoIterator<Item = &'a WorkItemId>,
		open_to: Option<(&Party, &BTreeMap<WorkItemId, (String, Status)>)>,
	) -> Result<BTreeMap<WorkItemId, Vec<ItemReview>>, Fault> {
		let mut reviews: BTreeMap<_, Vec<_>> = items.into_iter().map(|id| (id.clone(), vec![])).collect();
		if reviews.is_empty() {
			return Ok(reviews);
		}
		let limit = (reviews.len() * REVIEWS_PER_ITEM).min(200);
		let mut checks = Query::default().one_of("checks", reviews.keys().map(WorkItemId::as_str)).newest(limit);
		let asks = if let Some((who, targets)) = open_to {
			checks = checks.is("open", 1).is("assignee", party_id(who));
			let reviews: BTreeSet<_> =
				targets.iter().filter_map(|(id, (_, status))| (*status == Status::InReview).then_some(id)).collect();
			if reviews.is_empty() {
				None
			} else {
				let query = Query::default()
					.one_of("review", reviews.iter().copied().map(open_review_key))
					.limit(reviews.len());
				let mut open = self.tx.find_part::<AskDoc>(query, ENOUGH_BYTES).await?;
				// Each item in review has one open ask. An older writer can leave it without the search key.
				if open.docs.len() < reviews.len() && open.bytes < ENOUGH_BYTES {
					let indexed: BTreeSet<_> = open.docs.iter().filter_map(|d| d.ask.work_item_id.as_ref()).collect();
					let missing = reviews.iter().copied().filter(|id| !indexed.contains(id)).map(WorkItemId::as_str);
					let old = Query::default().one_of("item", missing).is("open_to", party_id(who)).newest(limit);
					let fallback = self.tx.find_part::<AskDoc>(old, ENOUGH_BYTES - open.bytes).await?;
					open.docs.extend(fallback.docs);
				}
				open.docs.retain(|doc| &doc.ask.to == who);
				Some(open)
			}
		} else {
			let old = Query::default().before(INDEX_VERSION, ASKS_VERSION).starting(self.workspace_id().as_str());
			if !self.tx.keys_of::<AskDoc>(old.limit(1)).await?.is_empty() {
				return Ok(BTreeMap::new());
			}
			// Ask ids follow workspace order even when replica clocks disagree.
			let query = Query::default().one_of("review", reviews.keys().map(WorkItemId::as_str)).newest(limit);
			Some(self.tx.find_part::<AskDoc>(query, ENOUGH_BYTES).await?)
		};
		let review = |AskDoc { ask, .. }: AskDoc| {
			let AskBody::Review { run_id, round } = ask.body else { return None };
			let verdict = match (ask.state, ask.answer) {
				(AskState::Open, _) => None,
				(AskState::Answered, Some(Answer::Review { verdict, .. })) => Some(verdict),
				_ => return None,
			};
			let review = ItemReview {
				kind: ReviewKind::Ask,
				ask_id: Some(ask.id),
				work_item_id: None,
				reviewer: Some(assignee_of(&ask.to)),
				since: ask.created_at,
				run_id: Some(run_id),
				round: Some(round),
				open: ask.state == AskState::Open,
				verdict,
				status: None,
				ended_at: ask.answered_at,
			};
			Some((ask.work_item_id?, review))
		};
		let checks = self.tx.find::<ItemDoc>(checks).await?;
		let full =
			checks.len() == limit || asks.as_ref().is_some_and(|asks| asks.next.is_some() || asks.docs.len() == limit);
		if let Some(asks) = asks {
			for (id, review) in asks.docs.into_iter().filter_map(review) {
				reviews.entry(id).or_default().push(review);
			}
		}
		let visible = self.visible_among(who, checks.iter().map(|doc| doc.item.id.clone()).collect()).await?;
		for check in checks {
			let item = check.item.bare();
			let Some(checked) = item.checks_id else { continue };
			if !visible.contains(&item.id) {
				continue;
			}
			let list = reviews.entry(checked).or_default();
			// Insert checks by start time without reordering asks when replica clocks disagree.
			let at = list.iter().position(|r| r.since > item.created_at).unwrap_or(list.len());
			list.insert(
				at,
				ItemReview {
					kind: ReviewKind::WorkItem,
					ask_id: None,
					work_item_id: Some(item.id),
					reviewer: item.assignee,
					since: item.created_at,
					run_id: None,
					round: None,
					open: !item.status.is_terminal(),
					verdict: None,
					status: Some(item.status),
					ended_at: item.closed_at,
				},
			);
		}
		reviews.retain(|_, list| {
			if open_to.is_none() {
				list.drain(..list.len().saturating_sub(REVIEWS_PER_ITEM));
			}
			!full || !list.is_empty()
		});
		Ok(reviews)
	}

	pub async fn review_notes(
		&mut self,
		caller: &Who,
		item: &StoredItem,
		targets: &BTreeMap<WorkItemId, (String, Status)>,
	) -> Result<Vec<Note>, Fault> {
		let mut notes = vec![];
		let reviewer = match &item.review {
			ReviewPolicy::Reviewer { reviewer } => Some(party_id(reviewer)),
			ReviewPolicy::Leader { .. } => Some("the reviewer"),
			_ => None,
		};
		if let Some(who) = reviewer {
			let detail = format!(
				"Guild automatically asks {who} to review {} as soon as a result is submitted, so no separate work is needed for the review.",
				item.key
			);
			notes.push(Note { code: NoteCode::ReviewByItself, detail, work_item_id: None, review: None });
		}
		let Some(who) = item.assignee.as_ref().and_then(named) else { return Ok(notes) };
		for (id, reviews) in self.reviews(caller, targets.keys(), Some((&who, targets))).await? {
			let others = reviews.into_iter().filter(|r| r.work_item_id.as_ref() != Some(&item.id));
			let Some(review) = others.max_by_key(|r| (r.kind == ReviewKind::Ask, r.since)) else { continue };
			let detail = format!(
				"{} has the open review of {}. The review began at {}. Guild created {} anyway.",
				party_id(&who),
				targets[&id].0,
				review.since.0,
				item.key
			);
			notes.push(Note { code: NoteCode::ReviewOpen, detail, work_item_id: Some(id), review: Some(review) });
		}
		Ok(notes)
	}

	/// Read the tree and its runs together for all orders in this transaction.
	/// A named assignment counts while open. Every actual run continues to count.
	pub(crate) async fn step_workers(
		&mut self,
		root: &WorkItemId,
	) -> Result<&BTreeMap<WorkItemId, StepWorkers>, Fault> {
		if !self.contract_workers.contains_key(root) {
			let tree = Query::default().is("root", root.as_str());
			let mut items = self
				.tx
				.sift(tree, |doc: ItemDoc| {
					let item = doc.item.bare();
					let who = item.assignee.as_ref().filter(|_| !item.status.is_terminal()).and_then(named);
					Some((item.depth, item.id, item.parent_id?, who, item.run_id))
				})
				.await?;
			// Parents first, so even the deepest part needs just one lookup.
			items.sort_unstable_by_key(|row| row.0);
			let mut above = BTreeMap::<_, (WorkItemId, _)>::new();
			let mut workers = BTreeMap::<_, StepWorkers>::new();
			for (_, id, parent, who, held) in items {
				let step = if parent == *root {
					id.clone()
				} else {
					let Some((step, _)) = above.get(&parent) else {
						return Err(Fault::Internal("A contract part has no parent.".into()));
					};
					step.clone()
				};
				let group = workers.entry(step.clone()).or_default();
				if let Some(who) = who {
					group.assigned.insert(id.clone(), who);
				}
				above.insert(id, (step, held));
			}
			if !above.is_empty() {
				let runs = Query::default().one_of("item", above.keys().map(WorkItemId::as_str));
				let holder = |doc: RunDoc| {
					let run = doc.run.bare();
					Some((run.work_item_id, run.id, run.holder))
				};
				for (id, run, who) in self.tx.sift(runs, holder).await? {
					let (step, held) = &above[&id];
					let group = workers.entry(step.clone()).or_default();
					if step == &id && held.as_ref() == Some(&run) {
						group.holder = Some(who.clone());
					}
					group.ran(who, step != &id);
				}
			}
			let agents = workers.values().flat_map(|g| g.assigned_and_parts().chain(&g.holder));
			let keys = agents
				.filter_map(|p| match p {
					Party::Agent(id) => Some(within(&self.workspace_id(), id)),
					Party::Member(_) => None,
				})
				.collect::<Vec<_>>();
			self.tx.load::<AgentDoc>(keys).await?;
			self.contract_workers.insert(root.clone(), workers);
		}
		Ok(&self.contract_workers[root])
	}

	/// Checks a reviewer who is named for the work item, or for one that is being created.
	pub async fn check_review(
		&mut self,
		who: &Who,
		originator: &MemberId,
		review: &ReviewPolicy,
		doc: Option<&ItemDoc>,
		department: Option<&DepartmentId>,
	) -> Result<(), Fault> {
		let reviewer = match review {
			ReviewPolicy::None => return Ok(()),
			ReviewPolicy::Leader { role } => {
				let Some(id) = department else {
					return Err(Fault::field("/review/type", "needs a work item in a department"));
				};
				return match role {
					Some(role) => self.role_is_there(id, role, "/review/role").await,
					None => Ok(()),
				};
			}
			ReviewPolicy::Unknown => return Err(Fault::field("/review/type", "is not known")),
			ReviewPolicy::Reviewer { reviewer } => reviewer,
		};
		self.check_party(who, originator, &assignee_of(reviewer), "/review/reviewer/id").await?;
		if let Some(doc) = doc
			&& self.busy_on(doc).await?.contains(party_id(reviewer))
		{
			return Err(not_independent("The reviewer has this work, or a part of it."));
		}
		Ok(())
	}

	/// Everyone who worked on it or on a part of it, or has one of these now.
	async fn busy_on(&mut self, doc: &ItemDoc) -> Result<BTreeSet<String>, Fault> {
		if let Some(step) = &doc.item.step {
			let workers = self.step_workers(&step.run_item_id).await?;
			return Ok(workers.get(&doc.item.id).map(StepWorkers::busy).unwrap_or_default());
		}
		let whole = self.whole(doc).await?;
		let open = Query::default().among(whole.clone()).is("open", 1);
		let mut busy = self.workers(whole).await?;
		let assigned = self.tx.fields_of::<ItemDoc>(open, "assignee").await?;
		busy.extend(
			assigned
				.into_values()
				.flatten()
				.filter(|id| id.starts_with(AgentId::PREFIX) || id.starts_with(MemberId::PREFIX)),
		);
		Ok(busy)
	}

	/// The same for the work item that another one checks. None of them can get that one.
	pub async fn who_did(&mut self, checked: Option<&WorkItemId>) -> Result<BTreeSet<String>, Fault> {
		let Some(checked) = checked else { return Ok(BTreeSet::new()) };
		if let Some(known) = self.checked_trees.get(checked) {
			return Ok(known.clone());
		}
		let original = self.item(checked).await?;
		let busy = self.busy_on(&original).await?;
		self.checked_trees.insert(checked.clone(), busy.clone());
		Ok(busy)
	}

	/// A named worker changed or somebody took a department's offer. Checks of any ancestor may change too.
	pub async fn workers_changed(&mut self, doc: &ItemDoc, run: Option<&Run>) -> Result<(), Fault> {
		// During issue the step link is attached just after create. If preparing
		// the batch already read the tree, record its new named orders too.
		let issuing = doc.item.depth == 1 && self.contract_workers.contains_key(&doc.item.root_id);
		let mut step = (doc.item.step.is_some() || issuing).then(|| doc.item.id.clone());
		let (mut id, mut parent) = (doc.item.id.clone(), doc.item.parent_id.clone());
		loop {
			self.checked_trees.remove(&id);
			self.recheck_queue_of(id.as_str()).await?;
			let Some(above) = parent else { break };
			id = above;
			let above = self.item(&id).await?;
			if above.item.step.is_some() {
				step = Some(id.clone());
			}
			parent = above.item.parent_id.clone();
		}
		if let Some(step) = step {
			let root = &doc.item.root_id;
			// The assignment or claim can follow a check in this same call.
			// Keep that snapshot current without reading the run tree again.
			if let Some(tree) = self.contract_workers.get_mut(root) {
				let part = step != doc.item.id;
				let group = tree.entry(step).or_default();
				group.assigned.remove(&doc.item.id);
				if !doc.item.status.is_terminal()
					&& let Some(who) = doc.item.assignee.as_ref().and_then(named)
				{
					group.assigned.insert(doc.item.id.clone(), who);
				}
				if let Some(run) = run {
					group.ran(run.holder.clone(), part);
				}
				if !part {
					group.holder = run.filter(|r| Some(&r.id) == doc.item.run_id.as_ref()).map(|r| r.holder.clone());
				}
			}
			// A part can change a department offer even on a different order.
			let queued = Query::default().is("root", root.as_str()).is("status", word(Status::Queued));
			self.recheck.extend(self.tx.keys_of::<ItemDoc>(queued).await?);
		}
		Ok(())
	}

	/// Refuses to give work to whoever did what it checks.
	pub async fn did_not_do_it(&mut self, assignee: &Assignee, checked: Option<&WorkItemId>) -> Result<(), Fault> {
		if !matches!(assignee, Assignee::Department { .. })
			&& self.who_did(checked).await?.contains(assignee_id(assignee))
		{
			return Err(not_independent("The assignee worked on what this work checks, or has a part of it."));
		}
		Ok(())
	}

	/// Checks the reviewers and the rules of any contract step above this work.
	pub async fn check_independence(
		&mut self,
		assignee: &Assignee,
		review: &ReviewPolicy,
		parent: Option<&WorkItemId>,
		field: &str,
	) -> Result<(), Fault> {
		let (reviewers, step) = self.reviewers_and_step(review, parent).await?;
		if reviewers.contains(assignee_id(assignee)) {
			return Err(not_independent("The assignee is named to review this work."));
		}
		if let Some(step) = step
			&& let Some(party) = named(assignee)
		{
			boxed(|| self.check_part(&step, &party, field)).await?;
		}
		Ok(())
	}

	/// Find the order on the same walk that checks the reviewers of ordinary work.
	pub(crate) async fn reviewers_and_step(
		&mut self,
		review: &ReviewPolicy,
		parent: Option<&WorkItemId>,
	) -> Result<(BTreeSet<String>, Option<WorkItemId>), Fault> {
		let (mut review, mut parent) = (review.clone(), parent.cloned());
		let mut found = BTreeSet::new();
		let mut step = None;
		loop {
			if let ReviewPolicy::Reviewer { reviewer } = &review {
				found.insert(party_id(reviewer).to_owned());
			}
			let Some(id) = parent else { return Ok((found, step)) };
			let above = self.item(&id).await?.item;
			if above.step.is_some() {
				step = Some(id);
			}
			(review, parent) = (above.review.clone(), above.parent_id.clone());
		}
	}

	/// The keys of the work item and of everything below it.
	async fn whole(&mut self, doc: &ItemDoc) -> Result<BTreeSet<String>, Fault> {
		let (mut all, mut level) = (BTreeSet::new(), vec![crate::store::Doc::key(doc)]);
		while !level.is_empty() {
			let below = Query::default().one_of("parent", level.iter().map(|key| id_of(key)));
			let below = self.tx.keys_of::<ItemDoc>(below).await?;
			all.extend(std::mem::replace(&mut level, below));
		}
		Ok(all)
	}

	/// Everyone who held a run of one of these work items.
	async fn workers(&mut self, items: BTreeSet<String>) -> Result<BTreeSet<String>, Fault> {
		let runs = Query::default().one_of("item", items.iter().map(|key| id_of(key)));
		let holder = |doc: RunDoc| Some(party_id(&doc.run.holder).to_owned());
		Ok(self.tx.sift(runs, holder).await?.into_iter().collect())
	}

	/// Whether this one can review the result now.
	async fn may_review(&mut self, doc: &ItemDoc, party: &Party) -> Result<bool, Fault> {
		Ok(self.why_not_review(doc, party).await?.is_none())
	}

	/// Why this one cannot review the result now.
	async fn why_not_review(&mut self, doc: &ItemDoc, party: &Party) -> Result<Option<PassReason>, Fault> {
		if let Some(why) = self.why_away_now(party).await? {
			return Ok(Some(why));
		}
		let whole = self.whole(doc).await?;
		let worked = self.workers(whole).await?.contains(party_id(party));
		Ok(worked.then_some(PassReason::NotIndependent))
	}

	/// Why this one can review nothing now. An agent whose runtime is away can still come back in time.
	async fn why_away_now(&mut self, party: &Party) -> Result<Option<PassReason>, Fault> {
		Ok(match party {
			Party::Agent(id) => {
				let found: Option<AgentDoc> = self.tx.get(&within(&self.workspace_id(), id)).await?;
				match found.map(|doc| doc.agent).filter(|agent| agent.state != AgentState::Archived) {
					Some(agent) if is_up(&agent) && self.owner_works(&agent).await? => None,
					Some(_) => Some(PassReason::AgentStopped),
					None => Some(PassReason::Gone),
				}
			}
			Party::Member(id) => (!self.works_here(id).await?).then_some(PassReason::Gone),
		})
	}

	/// Whoever has the role that the review names and can review now. Whoever sent the work back looks at it again, and
	/// otherwise it is the one with the least to do.
	async fn with_role(&mut self, doc: &ItemDoc) -> Result<Option<Party>, Fault> {
		let (ReviewPolicy::Leader { role: Some(role) }, Some(department)) = (&doc.item.review, &doc.item.department_id)
		else {
			return Ok(None);
		};
		let mut able = self.who_has(department, role).await?;
		let whole = self.whole(doc).await?;
		let worked = self.workers(whole).await?;
		able.retain(|party| !worked.contains(party_id(party)));
		let sent_back = |doc: AskDoc| {
			let verdict = matches!(doc.ask.answer, Some(Answer::Review { .. }));
			doc.ask.answered_by.filter(|_| verdict)
		};
		let before = self.tx.sift(Query::default().is("item", doc.item.id.as_str()), sent_back).await?.pop();
		if able.is_empty() {
			return Ok(None);
		}
		// Read both kinds of work for the whole pool, including changes in this transaction.
		let pool = |field| Query::default().one_of(field, able.iter().map(party_id));
		let asks = self.tx.fields_of::<AskDoc>(pool("open_to"), "open_to").await?;
		let runs = self.tx.fields_of::<RunDoc>(pool("active_holder"), "active_holder").await?;
		let mut load = BTreeMap::<String, usize>::new();
		for who in asks.into_values().chain(runs.into_values()).flatten() {
			*load.entry(who).or_default() += 1;
		}
		able.sort_by_key(|party| {
			(before.as_ref() != Some(party), load.get(party_id(party)).copied().unwrap_or_default())
		});
		for party in able {
			if self.why_away_now(&party).await?.is_some() {
				continue;
			}
			if let Party::Agent(id) = &party
				&& !self.can_lead(doc, id).await?
			{
				continue;
			}
			return Ok(Some(party));
		}
		Ok(None)
	}

	/// The work item is `in_review`. Puts the result to its reviewer. For a leader who cannot, the
	/// coordinator does it, and else the escalation contact.
	pub async fn ask_reviewer(&mut self, doc: &mut ItemDoc, run_id: RunId) -> Result<(), Fault> {
		let with_role = self.with_role(doc).await?;
		doc.keep_reviewer = with_role.is_some();
		let (reviewer, mut why) = match (doc.item.review.clone(), self.leader_of(&doc.item).await?) {
			(ReviewPolicy::Reviewer { reviewer }, _) => (Some(reviewer), None),
			(ReviewPolicy::Leader { .. }, _) if with_role.is_some() => (with_role, None),
			(ReviewPolicy::Leader { .. }, Some(leader)) => {
				let why = self.why_not_lead(doc, &leader).await?;
				(Some(Party::Agent(leader)), why)
			}
			(ReviewPolicy::Leader { .. }, None) => (None, None),
			_ => return Err(Fault::Internal("the work item has no reviewer".into())),
		};
		if let (Some(first), None) = (&reviewer, why) {
			why = self.why_not_review(doc, first).await?;
		}
		let contact = Party::Member(self.workspace().workspace.escalation_contact.clone());
		let coordinator = self.workspace().workspace.coordinator.clone();
		let coordinator = coordinator.filter(|_| matches!(doc.item.review, ReviewPolicy::Leader { .. }));
		let (to, instead_of) = if let (Some(first), None) = (&reviewer, why) {
			(first.clone(), None)
		} else if let Some(coordinator) = coordinator
			&& let party = Party::Agent(coordinator.clone())
			&& reviewer.as_ref() != Some(&party)
			&& self.can_lead(doc, &coordinator).await?
			&& self.may_review(doc, &party).await?
		{
			(party, reviewer.zip(why))
		} else if self.may_review(doc, &contact).await? {
			(contact, reviewer.zip(why))
		} else {
			return self.stop(doc, Cause::NoReviewer, StopReason::NoReviewer, None).await;
		};
		let body = AskBody::Review { run_id, round: doc.item.revisions_requested + 1 };
		// It counts and is not refused, so that finished work never waits for the period.
		self.put_ask(doc, to, body, instead_of).await?;
		self.tx.put(doc).await
	}

	/// The reviewer is gone or too late. `false` if the escalation contact worked on it too, and a person
	/// must decide.
	pub async fn contact_reviews(&mut self, ask: &mut AskDoc) -> Result<bool, Fault> {
		let Some(on) = &ask.ask.work_item_id else { return Ok(true) };
		let mut doc = self.item(on).await?;
		let contact = Party::Member(self.workspace().workspace.escalation_contact.clone());
		if self.may_review(&doc, &contact).await? {
			return Ok(true);
		}
		self.cancel(Some(&doc), ask).await?;
		self.stop(&mut doc, Cause::NoReviewer, StopReason::NoReviewer, None).await?;
		Ok(false)
	}

	/// The open ask for the review, and the run that it is about.
	async fn open_review(&mut self, doc: &ItemDoc) -> Result<(RunId, AskDoc), Fault> {
		let open = |ask: AskDoc| match &ask.ask.body {
			AskBody::Review { run_id, .. } if ask.ask.state == AskState::Open => Some((run_id.clone(), ask)),
			_ => None,
		};
		let open = self.tx.sift(Query::default().is("item", doc.item.id.as_str()), open).await?;
		let none = || Fault::Internal("a work item in review has no open ask for it".into());
		open.into_iter().next().ok_or_else(none)
	}

	/// A person named another reviewer during the review.
	pub async fn replace_reviewer(&mut self, doc: &mut ItemDoc) -> Result<(), Fault> {
		let (run_id, mut ask) = self.open_review(doc).await?;
		self.cancel(Some(doc), &mut ask).await?;
		self.ask_reviewer(doc, run_id).await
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
		let whole = self.whole(doc).await?;
		if self.workers(whole).await?.contains(party_id(&ask.ask.to)) {
			return Err(not_independent("You worked on this, so you cannot review it."));
		}
		self.add_usage(doc, &mut ask, usage).await?;
		ask.ask.answered_by = Some(ask.ask.to.clone());
		self.answered(Some(doc), &mut ask, answer).await?;
		match verdict {
			Verdict::Approve => self.go(doc, Cause::Approve, None).await?,
			Verdict::RequestChanges => {
				doc.item.revisions_requested += 1;
				doc.ready_ms = 0;
				let most = self.limits(&doc.item).await?.max_revisions;
				let allowed = 1 + passes(doc, StopReason::Revisions);
				if most.is_some_and(|most| doc.item.revisions_requested >= most.saturating_mul(allowed))
					&& (!doc.must_keep_holder() || boxed(|| self.holder_can_return(doc)).await?)
				{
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
