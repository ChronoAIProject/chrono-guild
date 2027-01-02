//! Work items and runs: the rules that decide who may hold what, and what happens next.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{
	ask::*,
	common::*,
	confirmation::RequestOperation,
	error::{Conflict, ErrorCode},
	event::*,
	ids::*,
	lifecycle::{Cause, Status},
	org::*,
	runtime::*,
	trigger::WorkTemplate,
	work::*,
};
use guild_rules::{Work, spend};
use serde_json::Value;

use crate::{
	asks::need_open,
	bills::no_spend_from_holder,
	boxed::boxed,
	costs::Costly,
	cx::{Cx, ENOUGH_BYTES, Pages, Reply, Who, Words, same_revision},
	docs::*,
	fault::{Fault, Refusal, not_found, refuse, unavailable},
	labels::{mark_labels, sought},
	meters::UsedUp,
	org::{forbidden, next},
	store::Query,
	teams::Teams,
	texts::Clean,
	values::check_list,
	views::reads_all,
};

/// An offer that nobody claimed is sent again after this long.
const REPEAT_OFFER_MS: i64 = 300_000;
pub const RETURN_DELAY_SECONDS: i64 = 10;
const DEFAULT_LEASE_SECONDS: u32 = 120;

fn retry_delay_seconds(attempts: u32) -> i64 {
	match attempts {
		0 | 1 => 10,
		2 => 60,
		_ => 300,
	}
}

/// For the results of other work in one briefing.
const RESULTS_BYTES: usize = 1 << 20;

/// What the queued work that is looked at together has in common, so that it is read once.
#[derive(Default)]
struct Round {
	teams: Teams,
	/// By root.
	spent: BTreeMap<WorkItemId, u64>,
	/// How long all outages and stops were so far.
	away_ms: Option<i64>,
}

/// Who has a limit that holds for a work item.
pub enum LimitOf {
	Workspace,
	Department(DepartmentId),
	WorkItem(WorkItemId),
}

impl Cx<'_> {
	pub async fn item(&mut self, id: &WorkItemId) -> Result<ItemDoc, Fault> {
		self.tx.get(&within(&self.workspace_id(), id)).await?.ok_or_else(not_found)
	}

	pub async fn agent(&mut self, id: &AgentId) -> Result<AgentDoc, Fault> {
		let doc = self.tx.get(&within(&self.workspace_id(), id)).await?.ok_or_else(not_found)?;
		Ok(self.with_new_owner(doc))
	}

	pub async fn run(&mut self, id: &RunId) -> Result<RunDoc, Fault> {
		self.tx.get(&within(&self.workspace_id(), id)).await?.ok_or_else(not_found)
	}

	/// Finds the work item in the path, by id or key. The caller must check who may know of it.
	pub async fn named_item(&mut self) -> Result<ItemDoc, Fault> {
		let name = self.segment("work_item_id");
		match WorkItemId::try_from(name.to_owned()) {
			Ok(id) => self.item(&id).await,
			Err(_) => {
				let key = within(&self.workspace_id(), name.to_ascii_uppercase());
				let found: Vec<ItemDoc> = self.tx.find(Query::default().is("key", key)).await?;
				found.into_iter().next().ok_or_else(not_found)
			}
		}
	}

	pub async fn visible_item(&mut self, who: &Who) -> Result<ItemDoc, Fault> {
		let doc = self.named_item().await?;
		if !self.may_see(who, &doc).await? {
			if (doc.item.step.is_some() || doc.contract_offer)
				&& self.call().operation.id == "claimWorkItem"
				&& matches!(who, Who::Agent(..))
				&& boxed(|| self.excluded_from_offer(&doc, who)).await?
			{
				return Err(refuse(ErrorCode::NotIndependent, "This work needs an independent worker."));
			}
			return Err(not_found());
		}
		// Compare the item in the transaction that will change it, also on a retry after a concurrent write.
		if self.call().operation.may_match && self.call().headers.contains_key("if-match") {
			self.if_match(doc.item.revision)?;
		}
		Ok(doc)
	}

	/// An agent can also fetch a direct blocker or an item named by its contract briefing.
	pub async fn readable_item(&mut self, who: &Who) -> Result<ItemDoc, Fault> {
		let mut doc = self.named_item().await?;
		if self.may_see(who, &doc).await? || self.waits_for(who, &doc).await? {
			return Ok(doc);
		}
		if self.call().operation.id != "getWorkItem" || !self.in_briefing(who, &doc.item).await? {
			return Err(not_found());
		}
		// An unaccepted submission may remain on a canceled step.
		if doc.item.status != Status::Completed {
			doc.item.result = None;
		}
		Ok(doc)
	}

	/// Whether the caller holds work that waited for this.
	async fn waits_for(&mut self, who: &Who, blocker: &ItemDoc) -> Result<bool, Fault> {
		let own = self.own_ids(who).await?;
		let held = Query::default().is("blocker", blocker.item.id.as_str()).is("status", word(Status::Working));
		let runs = self.tx.sift(held, |doc: ItemDoc| doc.item.run_id.clone()).await?;
		for run in runs {
			if own.contains(party_id(&self.run(&run).await?.run.holder)) {
				return Ok(true);
			}
		}
		Ok(false)
	}

	pub async fn may_see(&mut self, who: &Who, doc: &ItemDoc) -> Result<bool, Fault> {
		if reads_all(who) {
			return Ok(true);
		}
		let own = self.own_ids(who).await?;
		self.seen_by(&own, doc).await
	}

	/// The same for an agent that is not the caller.
	pub async fn agent_may_see(&mut self, id: &AgentId, doc: &ItemDoc) -> Result<bool, Fault> {
		let found: Option<AgentDoc> = self.tx.get(&within(&self.workspace_id(), id)).await?;
		let Some(agent) = found.map(|doc| doc.agent).filter(|agent| agent.state != AgentState::Archived) else {
			return Ok(false);
		};
		let Some(connection) = self.working_connection(&agent).await? else { return Ok(false) };
		if !self.owner_works(&agent).await? {
			return Ok(false);
		}
		let who = self.as_agent(agent, connection);
		self.may_see(&who, doc).await
	}

	async fn seen_by(&mut self, own: &BTreeSet<String>, doc: &ItemDoc) -> Result<bool, Fault> {
		if doc.concerns(own) || self.agents_that_speak(doc).await?.iter().any(|id| own.contains(id)) {
			return Ok(true);
		}
		Ok(self.parent_holder(&doc.item).await?.is_some_and(|above| own.contains(party_id(&above))))
	}

	/// Those of these work items that the caller may see, by the same rule. It reads them together, so many cost few
	/// round trips, and keeps only what decides, because each can be large.
	pub async fn visible_among(&mut self, who: &Who, ids: BTreeSet<WorkItemId>) -> Result<BTreeSet<WorkItemId>, Fault> {
		if ids.is_empty() || reads_all(who) {
			return Ok(ids);
		}
		let (own, workspace) = (self.own_ids(who).await?, self.workspace_id());
		let decides = |doc: ItemDoc| {
			let speaking: Vec<DepartmentId> = doc.speaking_departments().cloned().collect();
			(doc.item.id.clone(), doc.concerns(&own), speaking, doc.item.parent_id.clone())
		};
		let items = ids.iter().map(|id| within(&workspace, id));
		let items = self.tx.glance(items, ENOUGH_BYTES, decides).await?;
		let parents = items.iter().filter(|(_, concerned, ..)| !concerned).filter_map(|(.., parent)| parent.as_ref());
		let parents: BTreeSet<String> = parents.map(|id| within(&workspace, id)).collect();
		let run = |doc: ItemDoc| doc.item.run_id.as_ref().map(|id| within(&workspace, id));
		let runs = self.tx.glance(parents, ENOUGH_BYTES, run).await?;
		let held = |doc: RunDoc| own.contains(party_id(&doc.run.holder)).then(|| doc.run.work_item_id.clone());
		let held = self.tx.glance(runs.into_iter().flatten(), ENOUGH_BYTES, held).await?;
		let worked_on: BTreeSet<WorkItemId> = held.into_iter().flatten().collect();
		let mut visible = BTreeSet::new();
		for (id, concerned, speaking, parent) in items {
			let of_own_work = parent.is_some_and(|parent| worked_on.contains(&parent));
			if concerned || of_own_work || self.agents_in(&speaking).await?.iter().any(|agent| own.contains(agent)) {
				visible.insert(id);
			}
		}
		Ok(visible)
	}

	/// A work item that a request names. One that the caller may not see looks like one that is not there.
	pub async fn seen(&mut self, who: &Who, id: &WorkItemId, field: &str) -> Result<ItemDoc, Fault> {
		let missing = || Fault::field(field, "is not a work item you can see");
		let doc =
			self.item(id).await.map_err(|fault| if matches!(fault, Fault::Refused(_)) { missing() } else { fault })?;
		if self.may_see(who, &doc).await? { Ok(doc) } else { Err(missing()) }
	}

	/// The caller and the agents that it speaks for. An agent speaks only for itself.
	pub async fn own_ids(&mut self, who: &Who) -> Result<BTreeSet<String>, Fault> {
		match who {
			Who::Member(_) => Ok(BTreeSet::new()),
			Who::Agent(agent, _) => Ok(BTreeSet::from([agent.id.to_string()])),
			Who::Runtime(connection) => {
				let key = within(&self.workspace_id(), &connection.runtime_id);
				let agents: Vec<AgentDoc> = self.tx.find(Query::default().is("runtime", key)).await?;
				let own = agents.into_iter().map(|d| d.agent.id.to_string());
				Ok(own.chain([connection.runtime_id.to_string()]).collect())
			}
		}
	}

	/// The work item as the caller may read it.
	async fn shown(&mut self, who: &Who, doc: ItemDoc) -> Result<StoredItem, Fault> {
		let sees = self.purse(who).await?.sees_all(doc.spenders.as_ref());
		let paused = doc.paused_on().cloned();
		let used_up_limit = self.used_up_limits(who, [&doc]).await?.remove(&doc.item.id);
		let mut item = doc.item.shown(sees);
		(item.paused_run_id, item.used_up_limit) = (paused, used_up_limit);
		if let (Some(place), Some(connection)) = (&doc.place, who.connection()) {
			item.creator_ref = place.for_runtime(&connection.runtime_id, &self.own_ids(who).await?);
		}
		Ok(item)
	}

	pub async fn parent_holder(&mut self, item: &StoredItem) -> Result<Option<Party>, Fault> {
		let Some(parent) = &item.parent_id else { return Ok(None) };
		let parent = self.item(parent).await?.item;
		self.holder(&parent).await
	}

	pub fn state_of(item: &StoredItem) -> WorkState {
		WorkState {
			id: item.id.clone(),
			key: item.key.clone(),
			revision: item.revision,
			status: item.status,
			root_id: item.root_id.clone(),
			parent_id: item.parent_id.clone(),
			department_id: item.department_id.clone(),
			project_id: item.project_id.clone(),
			assignee: item.assignee.clone(),
			originator: item.originator.clone(),
			priority: item.priority,
			blocker_failed: item.blocker_failed,
			on_failure: item.on_failure,
			creator_ref: None,
			closed: item.status.is_terminal(),
		}
	}

	pub async fn emit_about(&mut self, doc: &ItemDoc, body: EventBody) -> Result<Sequence, Fault> {
		self.emit_also(doc, [], body).await
	}

	/// Tells these agents too, although they may not see the work item.
	pub async fn emit_also(
		&mut self,
		doc: &ItemDoc,
		also: impl IntoIterator<Item = String>,
		body: EventBody,
	) -> Result<Sequence, Fault> {
		let mut visible: BTreeSet<String> = doc.parties().into_iter().map(str::to_owned).collect();
		visible.extend(self.agents_that_speak(doc).await?);
		visible.extend(self.parent_holder(&doc.item).await?.map(|above| party_id(&above).to_owned()));
		visible.extend(also);
		self.emit_with(doc.item.id.as_str(), visible, doc.place.clone(), body).await
	}

	async fn record(
		&mut self,
		doc: &ItemDoc,
		sequence: Sequence,
		part: u32,
		change: HistoryChange,
		note: Option<String>,
	) -> Result<(), Fault> {
		let entry = HistoryEntry {
			sequence,
			at: self.time(),
			actor: self.actor.clone(),
			run_id: doc.item.run_id.clone(),
			change,
			note: note.filter(|n| !n.is_empty()),
		};
		let doc = HistoryDoc { workspace_id: self.workspace_id(), work_item_id: doc.item.id.clone(), part, entry };
		self.tx.put(&doc).await
	}

	/// Stores a change that is not a status change.
	pub async fn edited(&mut self, doc: &mut ItemDoc, fields: &[&str]) -> Result<(), Fault> {
		self.edited_as(doc, fields, |work_item, fields| EventBody::WorkItemUpdated(WorkUpdated { work_item, fields }))
			.await
	}

	pub async fn edited_as(
		&mut self,
		doc: &mut ItemDoc,
		fields: &[&str],
		body: impl FnOnce(WorkState, Vec<String>) -> EventBody,
	) -> Result<(), Fault> {
		let old = self.item(&doc.item.id).await?;
		doc.item.revision = next(doc.item.revision);
		doc.item.updated_at = self.time();
		self.tx.put(doc).await?;
		let body = body(Self::state_of(&doc.item), fields.iter().map(|f| (*f).to_owned()).collect());
		let sequence = self.emit_about(doc, body).await?;
		let (old, new) = (serde_json::to_value(&*old.item), serde_json::to_value(&*doc.item));
		let (old, new) = (old.map_err(Fault::internal)?, new.map_err(Fault::internal)?);
		for (part, field) in (0..).zip(fields) {
			let value = |item: &Value| item.get(field).cloned().unwrap_or(Value::Null);
			let change = HistoryChange::Edited { field: (*field).to_owned(), before: value(&old), after: value(&new) };
			self.record(doc, sequence, part, change, None).await?;
		}
		self.recheck.insert(crate::store::Doc::key(doc));
		Ok(())
	}

	pub async fn change_blockers(
		&mut self,
		doc: &mut ItemDoc,
		added: Vec<WorkItemId>,
		removed: Vec<WorkItemId>,
	) -> Result<(), Fault> {
		doc.item.blocked_by.retain(|id| !removed.contains(id));
		doc.agent_blockers.retain(|id| !removed.iter().any(|gone| gone.as_str() == id));
		doc.item.blocked_by.extend(added.iter().cloned());
		let open = self.open_blockers(doc).await?;
		self.edited_as(doc, &["blocked_by"], |work_item, _| {
			EventBody::WorkItemBlockersChanged(BlockersChanged { work_item, added, removed, open })
		})
		.await
	}

	/// Moves the work item, tells everyone, and lines up whatever depends on it.
	pub fn go<'b>(
		&'b mut self,
		doc: &'b mut ItemDoc,
		cause: Cause,
		note: Option<String>,
	) -> std::pin::Pin<Box<dyn Future<Output = Result<(), Fault>> + Send + 'b>> {
		boxed(|| async move {
			let next = next_step(&doc.item, cause)?;
			self.take_step(doc, cause, next, note).await
		})
	}

	/// Goes on to what [`next_step`] said. The run that ended or began is still named while the event is made.
	async fn take_step(
		&mut self,
		doc: &mut ItemDoc,
		cause: Cause,
		next_work: Work,
		note: Option<String>,
	) -> Result<(), Fault> {
		let (from, to) = (doc.item.status, Status::from(next_work.status));
		let run = match &doc.item.run_id {
			Some(id) => Some(self.run(id).await?.run),
			None => None,
		};
		// The proof is about the work item. Its run has to say the same, because calls are checked against it.
		let holds = run.as_ref().is_some_and(|run| run.state == RunState::Active);
		if holds != next_work.held || (holds && run.as_ref().is_some_and(|run| run.fence.0 != next_work.fence)) {
			return Err(Fault::Internal("the run does not fit the next step of its work item".into()));
		}
		// Named workers already count before they claim, and a run keeps them on the list after completion.
		let changed = match &doc.item.assignee {
			Some(Assignee::Department { .. }) => cause == Cause::Claim,
			Some(who) => {
				from.is_terminal() != to.is_terminal()
					&& run.as_ref().is_none_or(|r| party_id(&r.holder) != assignee_id(who))
			}
			None => false,
		};
		let closed_at = self.time_in_order();
		if let Some(run) = &run {
			doc.note_run(&run.holder, run.started_at, run.state);
			if cause == Cause::Claim && !doc.must_keep_holder() {
				doc.claimed_as.clone_from(&doc.item.assignee);
				if doc.item.on_failure == OnFailure::End {
					doc.item.assignee = Some(assignee_of(&run.holder));
				}
			}
		}
		let item = &mut doc.item;
		item.status = to;
		item.fence = Some(next_work.fence).filter(|fence| *fence > 0).map(Fence);
		item.revision = next(item.revision);
		item.updated_at = Timestamp(self.now);
		item.closed_at = to.is_terminal().then_some(closed_at);
		if to != Status::Waiting {
			item.waiting_for = None;
		}
		// Every arrival in the queue is a new offer, even to the same agent.
		item.holds.clear();
		item.unclaimed_until = None;
		doc.candidates.clear();
		doc.wake_ms = None;
		doc.offered_since_ms = None;
		self.withdraw_route(doc).await?;
		let failure_code =
			run.as_ref().and_then(|r| r.failure.clone()).or_else(|| doc.item.failure.clone()).map(|f| f.code);
		let moved = WorkMoved {
			work_item: Self::state_of(&doc.item),
			from,
			cause,
			run: run.as_ref().map(summary),
			waiting_for: doc.item.waiting_for.as_ref().map(|w| match w {
				WaitFor::Asks { .. } => WaitKind::Asks,
				WaitFor::Children { .. } => WaitKind::Children,
				WaitFor::Authorization { .. } => WaitKind::Authorization,
				WaitFor::Time { .. } => WaitKind::Time,
				WaitFor::Decision { .. } => WaitKind::Decision,
				WaitFor::Unknown => WaitKind::Unknown,
			}),
			failure_code,
		};
		// The coordinator hears how each root goes, and of every stop. It reads the rest when it wants to.
		let decision = matches!(doc.item.waiting_for, Some(WaitFor::Decision { .. }));
		let whole = doc.item.parent_id.is_none() && (to.is_terminal() || to == Status::Waiting);
		let coordinator = self.workspace().workspace.coordinator.as_ref().filter(|_| whole || decision);
		let coordinator = coordinator.map(ToString::to_string);
		let sequence = self.emit_also(doc, coordinator, EventBody::WorkItemMoved(moved)).await?;
		let note_below = note.clone();
		self.record(doc, sequence, 0, HistoryChange::Moved { from, cause, to }, note).await?;
		if !next_work.held {
			doc.item.run_id = None;
		}
		self.tx.put(doc).await?;
		self.recheck.insert(crate::store::Doc::key(doc));
		let changed_holder = cause == Cause::Claim || (from == Status::Working && !next_work.held);
		if changed || (doc.item.step.is_some() && changed_holder) {
			boxed(|| self.workers_changed(doc, run.as_deref())).await?;
		}
		if let Some(id) = doc.item.department_id.as_ref().filter(|_| from == Status::Working || to == Status::Working) {
			let most = self.department(id).await?.department.max_concurrent_runs as usize;
			let active = self.active_runs_in(id).await?;
			// It is full now, or was until now.
			if active == most || active + 1 == most {
				self.recheck_queue_of(id.as_str()).await?;
			}
		}
		if to.is_terminal() {
			// Cancel unclaimed parts before the next order checks who did this work.
			boxed(|| self.close_rest(doc, note_below)).await?;
			if doc.item.contract.is_some() || doc.item.step.is_some() {
				self.contract_closed(doc, run.as_deref()).await?;
			}
			if let Some(parent) = &doc.item.parent_id {
				let mut parent = self.item(parent).await?;
				self.look_at_wait(&mut parent).await?;
			}
			boxed(|| self.tell_waiting(doc, None)).await?;
		}
		Ok(())
	}

	/// Whatever closed the work item also ends its open asks and everything below it.
	pub async fn close_rest(&mut self, doc: &ItemDoc, note: Option<String>) -> Result<(), Fault> {
		let open = |ask: AskDoc| (ask.ask.state == AskState::Open).then(|| crate::store::Doc::key(&ask));
		for ask in self.tx.sift(Query::default().is("item", doc.item.id.as_str()), open).await? {
			if let Some(mut ask) = self.tx.get(&ask).await? {
				self.cancel(Some(doc), &mut ask).await?;
			}
		}
		let children = Query::default().is("parent", doc.item.id.as_str()).is("open", 1);
		let children = self.tx.keys_of::<ItemDoc>(children).await?;
		self.tx.load::<ItemDoc>(children.clone()).await?;
		for child in children {
			if let Some(child) = self.tx.get(&child).await? {
				boxed(|| self.close(child, Cause::Cancel, note.clone())).await?;
			}
		}
		Ok(())
	}

	/// Closes the work item and everything below it.
	pub async fn close(&mut self, mut doc: ItemDoc, cause: Cause, note: Option<String>) -> Result<(), Fault> {
		if doc.item.run_id.is_some() {
			self.end_run(&mut doc, RunState::Revoked, |_| {}).await?;
		}
		self.go(&mut doc, cause, note).await
	}

	/// Ends the active run and gives its agent room again. The caller then moves the work item.
	pub async fn end_run(
		&mut self,
		doc: &mut ItemDoc,
		state: RunState,
		change: impl FnOnce(&mut Run),
	) -> Result<Costly<Run>, Fault> {
		let id = doc.item.run_id.clone().ok_or_else(|| Fault::Internal("the work item has no run".into()))?;
		let mut run = self.run(&id).await?;
		let was_active = run.run.state == RunState::Active;
		run.run.state = state;
		run.run.ended_at = Some(self.time());
		change(&mut run.run);
		self.tx.put(&run).await?;
		self.told.insert(run.run.id.to_string());
		self.ended.push(run.run.id.to_string());
		if let Party::Agent(id) = &run.run.holder
			&& was_active
		{
			self.count_run(id, |active| active.saturating_sub(1)).await?;
		}
		Ok(run.run)
	}

	/// Work waits for this agent only when it has no room, so nothing else changes for the queues.
	async fn count_run(&mut self, id: &AgentId, count: impl FnOnce(u32) -> u32) -> Result<Agent, Fault> {
		let mut doc = self.agent(id).await?;
		let agent = &mut doc.agent;
		let was_full = agent.active_runs >= agent.max_concurrent_runs;
		agent.active_runs = count(agent.active_runs);
		let changed = was_full != (agent.active_runs >= agent.max_concurrent_runs);
		self.tx.put(&doc).await?;
		if changed {
			self.recheck_queue_of(id.as_str()).await?;
			self.recheck_teams_of(id.as_str()).await?;
		}
		Ok(doc.agent)
	}

	/// Decides for every touched work item whether it is on offer. Higher priority goes first.
	pub async fn settle_all(&mut self) -> Result<(), Fault> {
		let mut round = Round::default();
		while !self.recheck.is_empty() {
			let keys = std::mem::take(&mut self.recheck);
			self.tx.load::<ItemDoc>(keys.clone()).await?;
			// Each can be large, so this keeps only what says who goes first.
			let (mut order, mut roots) = (vec![], BTreeSet::new());
			for key in keys {
				let Some(doc) = self.tx.get::<ItemDoc>(&key).await? else { continue };
				let queued = doc.item.status == Status::Queued;
				if queued || self.is_awake(&doc) {
					roots.extend(queued.then(|| doc.item.root_id.clone()));
					order.push((std::cmp::Reverse(doc.item.priority), key));
				}
			}
			order.sort();
			round.spent = self.spend_of_trees(roots).await?;
			for (_, key) in order {
				let Some(mut doc) = self.tx.get::<ItemDoc>(&key).await? else { continue };
				match doc.item.status {
					Status::Queued => boxed(|| self.settle(&mut doc, &mut round)).await?,
					_ if self.is_awake(&doc) => {
						doc.wake_ms = None;
						self.tx.put(&doc).await?;
						self.look_at_wait(&mut doc).await?;
					}
					_ => {}
				}
			}
		}
		Ok(())
	}

	/// Its wait has to be looked at now.
	fn is_awake(&self, doc: &ItemDoc) -> bool {
		doc.item.status == Status::Waiting && doc.wake_ms.is_some_and(|wake| wake <= self.now_ms())
	}

	async fn assignee_problem(&mut self, doc: &ItemDoc) -> Result<Option<&'static str>, Fault> {
		let Some(assignee) = &doc.item.assignee else { return Ok(None) };
		Ok(match assignee {
			Assignee::Department { .. } => None,
			Assignee::Agent(id) if !self.agent(id).await?.agent.takes_work => {
				Some("The agent only gives work now and takes none.")
			}
			_ if self.lacks_values(assignee, &doc.item.expected_values).await? => {
				Some("The agent returns text only, and this work requires a value.")
			}
			_ if self.who_did(doc.item.checks_id.as_ref()).await?.contains(assignee_id(assignee)) => {
				Some("The assignee worked on what this work checks.")
			}
			_ => None,
		})
	}

	pub async fn holder_can_return(&mut self, doc: &ItemDoc) -> Result<bool, Fault> {
		if boxed(|| self.assignee_problem(doc)).await?.is_some() {
			return Ok(false);
		}
		let holder = match &doc.item.assignee {
			Some(Assignee::Member(id)) if self.works_here(id).await? => Party::Member(id.clone()),
			Some(Assignee::Agent(id)) => {
				let agent = self.agent(id).await?.agent;
				if agent.state == AgentState::Archived
					|| !self.has_runtime(&agent).await?
					|| !self.owner_works(&agent).await?
					|| !self.may_do(&agent, doc).await?
				{
					return Ok(false);
				}
				Party::Agent(id.clone())
			}
			_ => return Ok(false),
		};
		let (reviewers, step) = self.reviewers_and_step(&doc.item.review, doc.item.parent_id.as_ref()).await?;
		if reviewers.contains(party_id(&holder)) {
			return Ok(false);
		}
		if step.is_some() || doc.item.step.is_some() || doc.item.checks_id.is_some() {
			let excluded = boxed(|| self.offer_exclusions(doc, step.as_ref())).await?;
			if !excluded.allows(self, &holder).await? {
				return Ok(false);
			}
		}
		boxed(|| self.in_assigned_department(doc, &holder)).await
	}

	// A leader's choice names the worker on the offer and the claim.
	// The order still requires the approved department and role.
	async fn in_assigned_department(&mut self, doc: &ItemDoc, worker: &Party) -> Result<bool, Fault> {
		let approved = self.step_assignment(&doc.item).await?;
		let Some(Assignee::Department { id, role }) = approved.as_ref().or(doc.claimed_as.as_ref()) else {
			return Ok(true);
		};
		let department = self.department(id).await?.department;
		Ok(department.state == Lifecycle::Active
			&& match role {
				Some(role) => self.who_has(id, role).await?.contains(worker),
				None => department.members.contains(worker),
			})
	}

	async fn settle(&mut self, doc: &mut ItemDoc, round: &mut Round) -> Result<(), Fault> {
		if doc.item.contract.is_some() {
			if doc.wake_ms.is_some_and(|at| at <= self.now_ms()) {
				return boxed(|| self.expire_contract(doc)).await;
			}
			return Ok(());
		}
		if doc.item.step.as_ref().is_some_and(|s| s.kind == guild_contract::contracts::StepKind::Decide) {
			return Ok(());
		}
		if self.is_stopped() {
			return self.hold_for_stop(doc).await;
		}
		if doc.must_keep_holder() {
			if !boxed(|| self.holder_can_return(doc)).await? {
				let why = "The holder can no longer take this work.";
				return boxed(|| self.take_away(doc.clone(), why)).await;
			}
			if doc.paused_run.is_some() && !doc.has_continuation() {
				let why = "The holder did not save a continuation.";
				return boxed(|| self.go(doc, Cause::PermanentFailure, Some(why.into()))).await;
			}
		}
		let mut holds = Vec::new();
		for id in &doc.item.blocked_by {
			let blocker = self.item(id).await?;
			match blocker.end_for(doc) {
				None if holds.is_empty() => holds.push(Hold::Blocked),
				None | Some(Status::Completed) => {}
				Some(_) if doc.item.blocker_failed == BlockerFailed::Cancel => {
					let why = format!("Blocker {} closed without completing.", blocker.item.key);
					return boxed(|| self.go(doc, Cause::Cancel, Some(why))).await;
				}
				Some(_) => {
					return boxed(|| self.stop(doc, Cause::BlockerFailed, StopReason::BlockerFailed, None)).await;
				}
			}
		}
		let closed = match &doc.item.assignee {
			Some(Assignee::Department { id, .. }) => self.department(id).await?.department.state != Lifecycle::Active,
			_ => false,
		};
		if !doc.must_keep_holder()
			&& let Some(why) = boxed(|| self.assignee_problem(doc)).await?
		{
			return boxed(|| self.take_away(doc.clone(), why)).await;
		}
		if closed && doc.item.step.is_some() {
			return boxed(|| self.take_away(doc.clone(), "The approved department closed.")).await;
		}
		if doc.assignee_gone || closed {
			doc.assignee_gone = false;
			return boxed(|| self.stop(doc, Cause::AssigneeGone, StopReason::AssigneeGone, None)).await;
		}
		let not_before = doc.item.not_before.map_or(0, |t| t.0.as_millisecond()).max(doc.ready_ms);
		if not_before > self.now_ms() {
			holds.push(Hold::NotBefore);
		}
		let used_up = self.used_up(Some(doc)).await?;
		let spent = round.spent.get(&doc.item.root_id).copied().unwrap_or_default();
		if used_up.is_some() || self.root_used_up(doc, spent).await?.is_some() {
			holds.push(Hold::Limit);
		}
		let (mut switched_off, mut busy) = (false, false);
		let mut candidates = vec![];
		let full = match &doc.item.department_id {
			Some(id) => self.is_full(id, &mut round.teams).await?,
			None => false,
		};
		if full {
			holds.push(Hold::Capacity);
		}
		let for_role = match &doc.item.assignee {
			Some(Assignee::Department { id, role: Some(_) }) => {
				Some(boxed(|| self.takers(doc, id, &mut round.teams)).await?)
			}
			_ => None,
		};
		let led = self.led(doc, for_role.as_ref()).await?;
		if led.is_none() && for_role.is_some() && doc.route_ask.is_some() {
			// Its leader was asked because nobody could take it, and now somebody can.
			self.withdraw_route(doc).await?;
			self.tx.put(doc).await?;
		}
		if doc.item.assignee.is_none()
			&& led.is_none()
			&& doc.route_ask.is_none()
			&& let Some(back) = doc.back.clone()
		{
			// It came back to a coordinator that the workspace no longer has.
			return boxed(|| self.send_back(doc, back)).await;
		}
		match &doc.item.assignee {
			None => holds.push(Hold::Unrouted),
			Some(Assignee::Department { .. }) if led.is_some() => holds.push(Hold::Unrouted),
			Some(Assignee::Department { .. }) if full => {}
			Some(Assignee::Department { id, .. }) => {
				let takers = match for_role {
					Some(takers) => takers,
					None => boxed(|| self.takers(doc, id, &mut round.teams)).await?,
				};
				if takers.candidates.is_empty() {
					switched_off = !takers.busy;
					holds.push(Hold::Capacity);
				}
				busy = takers.busy;
				candidates = takers.candidates;
			}
			Some(Assignee::Member(id)) => candidates.push(Party::Member(id.clone())),
			Some(Assignee::Agent(id)) => {
				let agent = self.agent(id).await?.agent;
				switched_off = !self.is_on(&agent).await?;
				if !full && (switched_off || agent.active_runs >= agent.max_concurrent_runs) {
					holds.push(Hold::Capacity);
				}
				switched_off &= !full;
				candidates.push(Party::Agent(id.clone()));
			}
		}
		// used_up has already read the ancestors. Remember when a declined
		// claim needs to explain a contract exclusion without reading an
		// ordinary work tree just to report that it was not on offer.
		let contract_offer = (doc.item.depth > 1 && self.item(&doc.item.root_id).await?.item.contract.is_some())
			|| self.checked_part(doc.item.checks_id.as_ref()).await?.is_some();
		if (contract_offer || doc.item.step.is_some())
			&& !doc.must_keep_holder()
			&& !matches!(doc.item.assignee, Some(Assignee::Department { .. }))
			&& let [party] = candidates.as_slice()
		{
			if doc.item.step.is_some()
				&& doc.item.department_id.is_some()
				&& !boxed(|| self.in_assigned_department(doc, party)).await?
			{
				let why = "The worker no longer belongs to the approved department or role.";
				return boxed(|| self.take_away(doc.clone(), why)).await;
			}
			if !boxed(|| self.independent_offer(doc, party)).await? {
				return boxed(|| self.take_away(doc.clone(), "This work needs an independent worker.")).await;
			}
		}
		if !holds.is_empty() {
			candidates.clear();
		}
		let agents = candidates.iter().filter(|c| matches!(c, Party::Agent(_))).count();
		let agents_only = agents == candidates.len();
		let now = self.now_ms();
		let due = doc.wake_ms.is_some_and(|wake| wake <= now);
		let unclaimed_after = i64::from(self.limits(&doc.item).await?.max_unclaimed_seconds.unwrap_or(u32::MAX)) * 1000;
		let runs_out = agents_only && !candidates.is_empty() || switched_off && holds == [Hold::Capacity];
		let waits = holds.iter().any(|hold| matches!(hold, Hold::Blocked | Hold::NotBefore | Hold::Limit));
		if let Some(router) = led.filter(|_| !waits && doc.route_ask.is_none()) {
			boxed(|| self.ask_for_worker(doc, router)).await?;
		}
		// If nobody could be asked, tell the originator after the usual wait.
		let unrouted = holds == [Hold::Unrouted] && doc.route_ask.is_none();
		let to_people = open_to_people(&doc.item, &candidates) && !busy;
		let mut unheard = unrouted && !doc.unrouted_told || to_people && !doc.unclaimed_told;
		// Agents get their whole time, also if only people were asked before them.
		let was_stopped = doc.item.holds.contains(&Hold::Stopped);
		let same = was_stopped || to_people == open_to_people(&doc.item, &doc.candidates);
		let mut since = doc.offered_since_ms.filter(|_| same);
		let mut unclaimed_until = since.unwrap_or(now) + unclaimed_after;
		if (runs_out || unheard) && (unclaimed_until <= now || was_stopped) {
			let outages = crate::outage::read(self).await?;
			// The time moves by the length of every outage and every stop in it.
			let away = (self.away_with(&outages) - doc.outages_before_ms).max(0);
			if let Some(since) = &mut since {
				*since += away;
				doc.outages_before_ms += away;
				unclaimed_until += away;
			}
			let over = unclaimed_until <= now && outages.steady();
			if over && runs_out {
				return boxed(|| self.send_back(doc, Back { declined_reason: None, unclaimed: true })).await;
			}
			if over {
				unheard = false;
				let notice = WorkItemNotice { work_item: Self::state_of(&doc.item) };
				let notice = if to_people {
					doc.unclaimed_told = true;
					EventBody::WorkItemUnclaimed(notice)
				} else {
					doc.unrouted_told = true;
					EventBody::WorkItemUnrouted(notice)
				};
				self.emit_about(doc, notice).await?;
			}
		}
		let on_the_clock = runs_out || unheard;
		let look_again = now + REPEAT_OFFER_MS.min(unclaimed_after);
		// Nobody hears again of an offer because someone else can no longer take it. Only agents hear it repeated.
		let offer = candidates.iter().any(|c| !doc.candidates.contains(c)) || due && agents > 0;
		let shown = if runs_out { crate::meters::moment(unclaimed_until) } else { None };
		let changed =
			offer || doc.item.holds != holds || doc.candidates != candidates || doc.item.unclaimed_until != shown;
		let wake = if holds.contains(&Hold::NotBefore) {
			Some(not_before)
		} else if let Some(used_up) = used_up {
			used_up.look_again_at(now)
		} else if agents == 0 {
			on_the_clock.then_some(if unclaimed_until > now { unclaimed_until } else { look_again })
		} else {
			let again = if offer { look_again } else { doc.wake_ms.unwrap_or(look_again) };
			Some(if runs_out && unclaimed_until > now { unclaimed_until.min(again) } else { again })
		};
		if !changed && wake == doc.wake_ms && contract_offer == doc.contract_offer {
			return Ok(());
		}
		doc.wake_ms = wake;
		doc.item.holds = holds;
		doc.item.unclaimed_until = shown;
		if on_the_clock && since.is_none() {
			doc.outages_before_ms = match round.away_ms {
				Some(total) => total,
				None => *round.away_ms.insert(self.away_ms().await?),
			};
		}
		doc.offered_since_ms = if on_the_clock { since.or(Some(now)) } else { None };
		doc.involved.extend(candidates.iter().map(|c| party_id(c).to_owned()));
		doc.contract_offer = contract_offer;
		doc.candidates = candidates.clone();
		if offer {
			doc.offer = self.next_offer(doc.offer);
			let body = WorkOffered { work_item: Self::state_of(&doc.item), candidates, offer: doc.offer };
			self.emit_about(doc, EventBody::WorkItemOffered(body)).await?;
		}
		self.tx.put(doc).await
	}

	/// Receivers pass over an offer whose number they know. After a restore they know some that the database does not
	/// have, so the numbers go on with those of the events.
	fn next_offer(&self, last: u64) -> u64 {
		let events = self.workspace().sequence;
		if crate::erasure::is_raised(events) { events.max(last + 1) } else { last + 1 }
	}

	/// The active run, if any, has already ended.
	pub async fn stop(
		&mut self,
		doc: &mut ItemDoc,
		cause: Cause,
		reason: StopReason,
		detail: Option<String>,
	) -> Result<(), Fault> {
		let keep = doc.must_keep_holder();
		if keep
			&& cause != Cause::BlockerFailed
			&& doc.item.status != Status::InReview
			&& !matches!(&doc.item.run_id, Some(id) if self.run(id).await?.run.state == RunState::Submitted)
		{
			if reason == StopReason::SpendPerRoot {
				self.hold_tree(doc).await?;
			}
			let note = match cause {
				Cause::LimitReached => limit_note(reason, detail),
				_ => detail.unwrap_or_else(|| word(reason)),
			};
			return self.go(doc, Cause::PermanentFailure, Some(note)).await;
		}
		let person = self.member(&doc.item.originator).await?.filter(|m| m.active && m.role >= Role::Member);
		let to = person.map_or_else(|| self.workspace().workspace.escalation_contact.clone(), |m| m.id);
		let mut options = vec![Choice::Cancel];
		if !keep && doc.item.step.is_none() {
			options.insert(0, Choice::Reassign);
		}
		if reason != StopReason::AssigneeGone {
			options.insert(0, Choice::Continue);
		}
		if doc.item.result.is_some() {
			options.push(Choice::Accept);
		}
		let body = AskBody::Decision { reason, options, detail };
		let ask = boxed(|| self.put_ask(doc, Party::Member(to), body, None)).await?;
		doc.item.waiting_for = Some(WaitFor::Decision { ask_id: ask.id });
		if reason == StopReason::SpendPerRoot {
			self.hold_tree(doc).await?;
		}
		self.go(doc, cause, None).await
	}

	/// The root's spend is used up, so nothing under it may start. People are told once.
	pub async fn hold_tree(&mut self, doc: &mut ItemDoc) -> Result<(), Fault> {
		self.recheck_tree(doc.item.root_id.as_str()).await?;
		let root = self.other_root(doc).await?;
		let about = root.as_ref().unwrap_or(doc);
		if about.spend_notices > passes(about, StopReason::SpendPerRoot) {
			return Ok(());
		}
		let body = LimitUsedUp {
			reason: StopReason::SpendPerRoot,
			root_id: Some(about.item.id.clone()),
			department_id: None,
			resets_at: None,
		};
		self.emit_about(about, EventBody::LimitReached(body)).await?;
		match root {
			Some(mut root) => {
				root.spend_notices += 1;
				self.tx.put(&root).await
			}
			None => {
				doc.spend_notices += 1;
				Ok(())
			}
		}
	}

	/// Nothing changes for work that is closed, and its results can be large.
	pub async fn recheck_tree(&mut self, root: &str) -> Result<(), Fault> {
		let open = Query::default().is("root", root).is("open", 1);
		let open = self.tx.keys_of::<ItemDoc>(open).await?;
		self.recheck.extend(open);
		Ok(())
	}

	/// After a limit changed. That of the first root of a line also holds for every root that follows from it.
	pub async fn recheck_line(&mut self, root: &str) -> Result<(), Fault> {
		self.recheck_tree(root).await?;
		let after = Query::default().is("first", root).is("open", 1);
		for root in self.tx.keys_of::<ItemDoc>(after).await? {
			self.recheck_tree(id_of(&root)).await?;
		}
		Ok(())
	}

	/// The root, unless the work item is one itself.
	pub async fn other_root(&mut self, doc: &ItemDoc) -> Result<Option<ItemDoc>, Fault> {
		if doc.item.root_id == doc.item.id { Ok(None) } else { self.item(&doc.item.root_id).await.map(Some) }
	}

	/// The first root of the line that a new root joins. Whoever names a work item of someone else learns
	/// no more than with one that is not there.
	async fn first_of_line(&mut self, who: &Who, followed: &WorkItemId) -> Result<ItemDoc, Fault> {
		let missing = || Fault::field("/follows_id", "is not a work item that this agent created");
		let found: Option<ItemDoc> = self.tx.get(&within(&self.workspace_id(), followed)).await?;
		let coordinator = self.workspace().workspace.coordinator.clone();
		// The coordinator hears how the work of others ends, and can read all of it.
		let own = |doc: &ItemDoc| match who {
			Who::Agent(agent, _) => coordinator.as_ref() == Some(&agent.id) || doc.item.created_by == who.actor(),
			_ => false,
		};
		let followed = found.filter(own).ok_or_else(missing)?;
		self.line_of(&followed).await
	}

	/// The first root of the line that the work item is in.
	pub async fn line_of(&mut self, doc: &ItemDoc) -> Result<ItemDoc, Fault> {
		let root = self.other_root(doc).await?.unwrap_or_else(|| doc.clone());
		match &root.first_id {
			Some(first) => self.item(first).await,
			None => Ok(root),
		}
	}

	/// The limit, if no other root may join the line. The new root has no say in it, because an agent sets
	/// its limits.
	async fn over_line_limit(&mut self, first: &ItemDoc) -> Result<Option<u32>, Fault> {
		let limits = self.limits(&first.item).await?;
		let line = self.tx.count::<ItemDoc>(Query::default().is("first", first.item.id.as_str())).await?;
		Ok(limits.max_follow_ups.filter(|most| line >= u64::from(*most)))
	}

	/// Tells people that a line or a work item is at a limit, once for each height of the limit. False if
	/// they know.
	pub async fn tell_limit(&mut self, about: &mut ItemDoc, reason: StopReason, most: u32) -> Result<bool, Fault> {
		if about.told.insert(word(reason), most) == Some(most) {
			return Ok(false);
		}
		let body =
			LimitUsedUp { reason, root_id: Some(about.item.root_id.clone()), department_id: None, resets_at: None };
		self.emit_about(about, EventBody::LimitReached(body)).await?;
		self.tx.put(about).await?;
		Ok(true)
	}

	/// The lowest ceiling among the workspace, every ancestor, the first root of the line, and the
	/// departments of all these.
	pub async fn limits(&mut self, item: &StoredItem) -> Result<Limits, Fault> {
		let mut limits = Limits::default();
		for (_, own) in self.all_limits(item).await? {
			lower(&mut limits, &own);
		}
		Ok(limits)
	}

	/// Each of these, and who has it. The one of the workspace is the first.
	pub async fn all_limits(&mut self, item: &StoredItem) -> Result<Vec<(LimitOf, Limits)>, Fault> {
		let mut limits = self.workspace().workspace.limits.ceilings.clone();
		// Reserve room for orders in addition to the ordinary budget for the whole tree.
		let defaults = WorkspaceLimits::DEFAULTS.ceilings;
		if item.contract.is_some()
			&& let Some(steps) = item.limits.max_children
		{
			limits.max_descendants =
				limits.max_descendants.or_else(|| defaults.max_descendants.map(|n| n.saturating_add(steps)));
		}
		fill(&mut limits, &defaults);
		let mut all = vec![(LimitOf::Workspace, limits)];
		let here = &item.id;
		let mut at = Some(item.clone());
		while let Some(item) = at {
			let mut own = item.limits;
			if item.contract.is_some() && &item.id != here {
				// A worker splitting a step keeps the ordinary per-parent limit.
				own.max_children = None;
			}
			all.push((LimitOf::WorkItem(item.id.clone()), own));
			if let Some(id) = &item.department_id {
				all.push((LimitOf::Department(id.clone()), self.department(id).await?.department.limits));
			}
			at = match (&item.parent_id, &item.follows_id) {
				(Some(parent), _) => Some(self.item(parent).await?.item.bare()),
				(None, Some(_)) => match self.item(&item.id).await?.first_id {
					Some(first) => Some(self.item(&first).await?.item.bare()),
					None => None,
				},
				(None, None) => None,
			};
		}
		Ok(all)
	}

	/// The run that the caller names and holds, with its fence.
	pub async fn held(&mut self) -> Result<(Who, RunDoc, ItemDoc), Fault> {
		self.held_until(0).await
	}

	/// The same, also for a run that ended at most this many seconds ago.
	pub async fn held_until(&mut self, seconds: i64) -> Result<(Who, RunDoc, ItemDoc), Fault> {
		let (who, run, item, fence) = self.own_run().await?;
		self.accept(&run, fence, seconds)?;
		Ok((who, run, item))
	}

	/// The same for an outcome that ends the work. A stop of the workspace can have ended the run while the
	/// outcome was on its way.
	async fn held_or_stopped(&mut self) -> Result<(Who, RunDoc, ItemDoc), Fault> {
		let (who, run, mut doc, fence) = self.own_run().await?;
		let stop = self.workspace().workspace.stopped.as_ref().map(|stop| stop.at);
		let by_this_stop = run.run.state == RunState::Revoked && stop.is_some() && run.ended_by_stop == stop;
		let queued = doc.item.status == Status::Queued;
		let latest = doc.item.fence.map_or(0, |fence| fence.0);
		if guild_rules::accepts_outcome(by_this_stop, queued, latest, run.run.fence.0, fence) {
			doc.item.run_id = Some(run.run.id.clone());
		} else {
			self.accept(&run, fence, 0)?;
		}
		Ok((who, run, doc))
	}

	fn accept(&self, run: &RunDoc, fence: u64, seconds: i64) -> Result<(), Fault> {
		let ended = run.run.ended_at.map_or(0, |at| at.0.as_millisecond());
		let active = run.run.state == RunState::Active;
		let accepted = guild_rules::accepts_run(run.run.fence.0, fence, active, ended, seconds, self.now_ms());
		if accepted { Ok(()) } else { Err(stale(&run.run)) }
	}

	/// The run that the caller names, if it is or was theirs, and the fence that they sent.
	async fn own_run(&mut self) -> Result<(Who, RunDoc, ItemDoc, u64), Fault> {
		let who = self.enter().await?;
		let fence = self.header("fencing-token");
		let fence = fence.ok_or_else(|| refuse(ErrorCode::PreconditionRequired, "`Fencing-Token` is required."))?;
		let fence: u64 = fence.parse().map_err(|_| Fault::field("Fencing-Token", "is not a number"))?;
		let run = self.run(&self.path_id("run_id")?).await?;
		let item = self.item(&run.run.work_item_id).await?;
		if who.party().as_ref() != Some(&run.run.holder) {
			let seen = self.may_see(&who, &item).await?;
			return Err(if seen { forbidden("Someone else holds this run.") } else { not_found() });
		}
		Ok((who, run, item, fence))
	}

	/// The work item that the calling agent holds, proved by `Acting-Run`.
	pub async fn acting(&mut self, agent: &Agent) -> Result<Option<ItemDoc>, Fault> {
		let Some(id) = self.header("acting-run") else { return Ok(None) };
		let id = RunId::try_from(id.to_owned()).map_err(|_| Fault::field("Acting-Run", "is not a run id"))?;
		let run = self.run(&id).await?;
		if run.run.holder != Party::Agent(agent.id.clone()) {
			return Err(not_found());
		}
		if run.run.state != RunState::Active {
			return Err(stale(&run.run));
		}
		Ok(Some(self.item(&run.run.work_item_id).await?))
	}

	/// The department, the project and the texts of new work. Work for a department is also in it.
	pub async fn check_parts(&mut self, wanted: &mut CreateWorkItem, clean: &Clean<'_>) -> Result<(), Fault> {
		if let Some(id) = &wanted.department_id {
			self.open_department(id, "/department_id").await?;
		}
		if let Some(Assignee::Department { id, .. }) = &wanted.assignee {
			if wanted.department_id.as_ref().is_some_and(|other| other != id) {
				return Err(Fault::field("/department_id", "is not the department that gets the work"));
			}
			wanted.department_id = Some(id.clone());
		}
		if let Some(id) = &wanted.project_id {
			self.open_project(id, "/project_id").await?;
		}
		small("input", wanted.input.as_ref())?;
		check_list(&wanted.expected_values)?;
		clean.name("/title", &wanted.title)?;
		clean.labels(&wanted.labels)?;
		clean.resources(&wanted.resources)
	}

	/// The person that work is for: that of its parent, whoever the caller stands for, or else the one it names.
	pub async fn originator(
		&mut self,
		who: &Who,
		parent: Option<&ItemDoc>,
		subject: Option<&str>,
		field: &str,
	) -> Result<MemberId, Fault> {
		let own = match who {
			Who::Member(member) => Some(member.id.clone()),
			Who::Agent(agent, _) => match &agent.owner {
				AgentOwner::Member(id) => Some(id.clone()),
				AgentOwner::Workspace => None,
			},
			Who::Runtime(_) => None,
		};
		match (parent.map(|parent| parent.item.originator.clone()).or(own), subject) {
			(Some(id), None) => Ok(id),
			(Some(_), Some(_)) => Err(Fault::field(field, "is not allowed here")),
			(None, None) => Err(Fault::field(field, "is required here")),
			(None, Some(subject)) => {
				let member: Option<MemberDoc> = self.tx.get(&within(&self.workspace_id(), subject)).await?;
				let member = member.filter(|d| d.member.active);
				Ok(member.ok_or_else(|| Fault::field(field, "is not an active member"))?.member.id)
			}
		}
	}

	/// Whether the caller may give this work to its assignee and its reviewer, for the originator. A change of a
	/// trigger does not check those again that `old` names.
	pub async fn check_people(
		&mut self,
		who: &Who,
		originator: &MemberId,
		wanted: &CreateWorkItem,
		old: Option<&WorkTemplate>,
	) -> Result<(), Fault> {
		if let Some(assignee) = &wanted.assignee {
			if old.is_some_and(|old| old.assignee.as_ref() == Some(assignee)) {
				self.may_keep(who, originator, assignee).await?;
			} else {
				self.check_assignee(who, originator, assignee).await?;
			}
			self.check_independence(
				assignee,
				&wanted.review,
				wanted.parent_id.as_ref(),
				wanted.checks_id.as_ref(),
				"/assignee/id",
			)
			.await?;
			self.can_return(assignee, &wanted.expected_values, "/assignee/id").await?;
		}
		if let Some(old) = old.filter(|old| old.review == wanted.review) {
			match &wanted.review {
				ReviewPolicy::Reviewer { reviewer } => {
					return self.may_keep(who, originator, &assignee_of(reviewer)).await;
				}
				// If nobody has the role any more, the leader reviews.
				ReviewPolicy::Leader { .. }
					if crate::triggers::template_department(old) == wanted.department_id.as_ref() =>
				{
					return Ok(());
				}
				_ => {}
			}
		}
		self.check_review(
			who,
			originator,
			&wanted.review,
			wanted.parent_id.as_ref(),
			None,
			wanted.department_id.as_ref(),
		)
		.await
	}

	/// The trigger gives work to this one already. The `access` of an agent must still let both of them in, because
	/// the agent gets other work with the change.
	async fn may_keep(&mut self, who: &Who, originator: &MemberId, party: &Assignee) -> Result<(), Fault> {
		let Assignee::Agent(id) = party else { return Ok(()) };
		let found: Option<AgentDoc> = self.tx.get(&within(&self.workspace_id(), id)).await?;
		match found {
			Some(doc) => self.check_access(&doc.agent, who, originator).await,
			None => Ok(()),
		}
	}

	/// Reading through a floating point number loses both digits and the spelling of exponents.
	/// Only a check needs the original JSON. Other inputs keep their usual representation.
	fn saved_input(&self, value: Value) -> Result<Box<serde_json::value::RawValue>, Fault> {
		use serde_json::value::{RawValue, to_raw_value};

		if !value.pointer("/check/with").is_some_and(Value::is_object) {
			return to_raw_value(&value).map_err(Fault::internal);
		}
		#[derive(serde::Deserialize)]
		struct Create {
			input: Box<RawValue>,
		}
		let call = self.call();
		let raw = if call.operation.id == "receiveHook" {
			serde_json::from_slice(&call.body).map_err(Fault::internal)?
		} else {
			serde_json::from_slice::<Create>(&call.body).map_err(Fault::internal)?.input
		};
		if raw.get().len() > MAX_JSON_BYTES {
			return Err(refuse(ErrorCode::PayloadTooLarge, "`input` is over 64 KiB."));
		}
		Ok(raw)
	}

	/// Stores new work after every check. A contract gives work under the authority
	/// of its starter. Events still identify the caller who advanced the contract.
	pub async fn create(
		&mut self,
		wanted: CreateWorkItem,
		originator: MemberId,
		parent: Option<&ItemDoc>,
		first_id: Option<WorkItemId>,
		place: Option<Place>,
	) -> Result<ItemDoc, Fault> {
		let number = {
			let workspace = self.change_workspace();
			workspace.items += 1;
			format!("{}-{}", workspace.workspace.key_prefix, workspace.items)
		};
		let creator = parent
			.filter(|p| p.item.contract.is_some())
			.map_or_else(|| self.actor.clone(), |p| p.item.created_by.clone());
		let id: WorkItemId = self.id();
		let item = StoredItem {
			id: id.clone(),
			contract: None,
			step: None,
			key: number,
			workspace_id: self.workspace_id(),
			revision: Revision(1),
			title: wanted.title,
			goal: wanted.goal,
			acceptance_criteria: wanted.acceptance_criteria,
			expected_values: wanted.expected_values,
			status: if wanted.start { Status::Queued } else { Status::Backlog },
			holds: vec![],
			unclaimed_until: None,
			used_up_limit: None,
			comment_count: None,
			reviews: None,
			notes: vec![],
			claimable_by: vec![],
			waiting_for: None,
			paused_run_id: None,
			priority: wanted.priority,
			labels: wanted.labels,
			department_id: wanted.department_id,
			project_id: wanted.project_id,
			parent_id: wanted.parent_id,
			root_id: parent.map_or(id.clone(), |p| p.item.root_id.clone()),
			depth: parent.map_or(0, |p| p.item.depth + 1),
			blocked_by: wanted.blocked_by,
			blocker_failed: wanted.blocker_failed.unwrap_or_default(),
			on_failure: wanted.on_failure.unwrap_or_default(),
			assignee: wanted.assignee,
			participants: wanted.participants,
			originator,
			created_by: creator.clone(),
			creator_ref: None,
			follows_id: wanted.follows_id,
			checks_id: wanted.checks_id,
			review: wanted.review,
			due_at: wanted.due_at,
			not_before: wanted.not_before,
			resources: wanted.resources,
			input: wanted.input.map(|value| self.saved_input(value)).transpose()?,
			limits: wanted.limits,
			run_id: None,
			fence: None,
			attempts: 0,
			revisions_requested: 0,
			returns: 0,
			handoffs: 0,
			// Guild counts it from the first run on, so a work item from before this field never has it.
			usage: Used { runs_of_unknown_cost: Some(0), ..Default::default() },
			result: None,
			failure: None,
			extensions: wanted.extensions,
			created_at: self.time(),
			updated_at: self.time(),
			first_agent_started_at: None,
			closed_at: None,
		};
		let agent_blockers = match &creator {
			Actor::Agent(_) => item.blocked_by.iter().map(ToString::to_string).collect(),
			_ => Default::default(),
		};
		let mut involved: BTreeSet<String> = item.assignee.iter().map(|a| assignee_id(a).to_owned()).collect();
		involved.extend(self.leader_of(&item).await?.map(|leader| leader.to_string()));
		let mut doc = ItemDoc {
			item: item.into(),
			timing: Some(Timing::default()),
			spenders: Some(BTreeSet::new()),
			offer: 0,
			candidates: vec![],
			contract_offer: false,
			ready_ms: 0,
			wake_ms: None,
			offered_since_ms: None,
			unrouted_told: false,
			unclaimed_told: false,
			outages_before_ms: 0,
			paused_run: None,
			paused_ms: 0,
			short_waits: 0,
			assignee_gone: false,
			back: None,
			route_ask: None,
			keep_reviewer: false,
			given_by: Some(creator),
			claimed_as: None,
			passes: Default::default(),
			yes: Default::default(),
			spend_notices: 0,
			involved,
			place,
			first_id,
			overdue: None,
			told: Default::default(),
			agent_blockers,
			continuations: Default::default(),
			label_marks: None,
			said: Said::default(),
			telling: None,
		};
		mark_labels(&mut self.tx, &mut doc).await?;
		self.tx.put(&doc).await?;
		if (doc.item.parent_id.is_some() || doc.item.checks_id.is_some())
			&& matches!(doc.item.assignee, Some(Assignee::Agent(_) | Assignee::Member(_)))
		{
			boxed(|| self.workers_changed(&doc, None)).await?;
		}
		let notice = WorkItemNotice { work_item: Cx::state_of(&doc.item) };
		let sequence = self.emit_about(&doc, EventBody::WorkItemCreated(notice)).await?;
		self.record(&doc, sequence, 0, HistoryChange::Created, None).await?;
		self.recheck.insert(crate::store::Doc::key(&doc));
		Ok(doc)
	}

	pub async fn check_assignee(&mut self, who: &Who, originator: &MemberId, assignee: &Assignee) -> Result<(), Fault> {
		self.check_party(who, originator, assignee, "/assignee/id").await
	}

	/// Whether existing work can go to this assignee.
	async fn may_give(&mut self, who: &Who, doc: &ItemDoc, assignee: &Assignee) -> Result<(), Fault> {
		self.may_give_as(who, doc, assignee, "/assignee/id").await
	}

	pub async fn may_give_as(
		&mut self,
		who: &Who,
		doc: &ItemDoc,
		assignee: &Assignee,
		field: &str,
	) -> Result<(), Fault> {
		self.check_party(who, &doc.item.originator, assignee, field).await?;
		self.must_listen(who, assignee).await?;
		self.check_independence(
			assignee,
			&doc.item.review,
			doc.item.parent_id.as_ref(),
			doc.item.checks_id.as_ref(),
			field,
		)
		.await?;
		self.can_return(assignee, &doc.item.expected_values, field).await
	}

	/// Refuses to give work to an agent that calls by itself while nothing listens for it. Nobody would take it.
	pub async fn must_listen(&mut self, who: &Who, assignee: &Assignee) -> Result<(), Fault> {
		let Assignee::Agent(id) = assignee else { return Ok(()) };
		// Whoever calls is there.
		if who.party() == Some(Party::Agent(id.clone())) {
			return Ok(());
		}
		let agent = self.agent(id).await?.agent;
		if self.listens(&agent).await? {
			return Ok(());
		}
		let why = "This agent calls by itself, and nothing listens for it now, so nobody would take the work.";
		Err(refuse(ErrorCode::InvalidState, why))
	}

	/// Whether the caller may start this agent, or ask this person, for the originator.
	pub async fn check_party(
		&mut self,
		who: &Who,
		originator: &MemberId,
		assignee: &Assignee,
		field: &str,
	) -> Result<(), Fault> {
		let id = match assignee {
			Assignee::Department { id, role } => return self.open_to_role(id, role.as_deref(), field).await,
			Assignee::Member(id) => {
				return if self.able(id).await? { Ok(()) } else { Err(nobody(field)) };
			}
			Assignee::Agent(id) => id,
		};
		let agent = self.active_agent(id, field).await?;
		self.can_be_chosen(&agent, field).await?;
		self.check_access(&agent, who, originator).await
	}

	/// The agent that a request names in this field.
	pub async fn active_agent(&mut self, id: &AgentId, field: &str) -> Result<Agent, Fault> {
		let doc: Option<AgentDoc> = self.tx.get(&within(&self.workspace_id(), id)).await?;
		doc.map(|d| d.agent).filter(|agent| agent.state != AgentState::Archived).ok_or_else(|| nobody(field))
	}

	pub async fn check_access(&mut self, agent: &Agent, who: &Who, originator: &MemberId) -> Result<(), Fault> {
		if self.may_start(agent, &who.actor(), originator).await? {
			return Ok(());
		}
		Err(forbidden("The agent's `access` does not allow this person to give it work."))
	}

	/// Adds what the holder reported. Totals never go down, so a late report changes nothing.
	///
	/// The reason to stop the run, if it is at a limit on spend.
	async fn count(
		&mut self,
		doc: &mut ItemDoc,
		RunDoc { run, counted, bills, .. }: &mut RunDoc,
		usage: Option<Usage>,
	) -> Result<Option<StopReason>, Fault> {
		no_spend_from_holder(!bills.is_empty(), usage.as_ref())?;
		let Some(new) = usage else { return Ok(None) };
		let item = &mut doc.item;
		let add = |total: &mut u64, old: &mut u64, new: u64| {
			let (new, more) = spend::raise(*old, new);
			*total = plus(*total, more);
			*old = new;
			more
		};
		let more = Usage {
			input_tokens: add(&mut item.usage.input_tokens, &mut run.usage.input_tokens, new.input_tokens),
			output_tokens: add(&mut item.usage.output_tokens, &mut run.usage.output_tokens, new.output_tokens),
			spend_micros: add(&mut item.spend, &mut run.spend, new.spend_micros),
		};
		let spend = more.spend_micros;
		if spend > 0 {
			doc.note_spender(&run.holder);
		}
		self.count_use(Some(&mut doc.item), &run.holder, more, counted).await?;
		if self.spent(doc).await? {
			return Ok(Some(StopReason::SpendPerRoot));
		}
		// Another run may go on until it reports more spend itself.
		if spend == 0 { Ok(None) } else { self.period_spent(doc).await }
	}

	/// Stores the last report of a run that is about to end.
	pub async fn report(
		&mut self,
		doc: &mut ItemDoc,
		mut run: RunDoc,
		usage: Option<Usage>,
	) -> Result<Option<StopReason>, Fault> {
		let over = self.count(doc, &mut run, usage).await?;
		self.tx.put(&run).await?;
		Ok(over)
	}

	pub async fn spent(&mut self, doc: &ItemDoc) -> Result<bool, Fault> {
		let spent = self.spend_of_tree(doc).await?;
		Ok(self.root_used_up(doc, spent).await?.is_some())
	}

	/// What was spent under each of these roots, also under one that began before the counts.
	pub async fn spend_of_trees(
		&mut self,
		mut roots: BTreeSet<WorkItemId>,
	) -> Result<BTreeMap<WorkItemId, u64>, Fault> {
		let mut all = self.counted_spend(&roots).await?;
		roots.retain(|root| !all.contains_key(root));
		if !roots.is_empty() {
			let others = Query::default().one_of("root", roots.iter().map(WorkItemId::as_str));
			let spends = |ItemDoc { item, .. }: ItemDoc| Some((item.root_id.clone(), item.spend));
			for (root, spend) in self.tx.sift(others, spends).await? {
				let spent = all.entry(root).or_default();
				*spent = spent.saturating_add(spend);
			}
		}
		Ok(all)
	}

	async fn spend_of_tree(&mut self, doc: &ItemDoc) -> Result<u64, Fault> {
		let root = &doc.item.root_id;
		if let Some(spent) = self.counted_spend(&[root.clone()].into()).await?.remove(root) {
			return Ok(spent);
		}
		let others = |other: ItemDoc| (other.item.id != doc.item.id).then_some(other.item.spend);
		let others = self.tx.sift(Query::default().is("root", root.as_str()), others).await?;
		Ok(others.into_iter().fold(doc.item.spend, u64::saturating_add))
	}

	/// Queues the next attempt, or stops when there were enough.
	pub async fn again(
		&mut self,
		doc: &mut ItemDoc,
		cause: Cause,
		counts: bool,
		note: Option<String>,
	) -> Result<(), Fault> {
		if doc.item.on_failure == OnFailure::End {
			return self.go(doc, Cause::PermanentFailure, note).await;
		}
		let limits = self.limits(&doc.item).await?;
		let (count, most, reason) = if counts {
			doc.item.attempts += 1;
			(doc.item.attempts, limits.max_attempts, StopReason::Attempts)
		} else {
			doc.item.returns += 1;
			(doc.item.returns, limits.max_returns, StopReason::Returns)
		};
		if most.is_some_and(|most| count >= most.saturating_mul(1 + passes(doc, reason))) {
			if let Some(link) = &doc.item.step
				&& self.delegated_step(link).await?
			{
				let failure = match (&doc.item.run_id, cause) {
					(Some(id), Cause::RetryableFailure) => self.run(id).await?.run.failure.clone(),
					_ => None,
				};
				doc.item.failure = failure.or_else(|| {
					Some(Failure {
						code: word(reason),
						message: if cause == Cause::LeaseExpired {
							"The runner stopped answering.".into()
						} else {
							limit_note(reason, None)
						},
					})
				});
				return self.go(doc, Cause::PermanentFailure, note).await;
			}
			let mut detail = note;
			if let (Some(step), Some(id)) = (&doc.item.step, &doc.item.run_id) {
				let why = match cause {
					Cause::LeaseExpired => Some(" The runner stopped answering.".to_owned()),
					Cause::Release if counts => Some(
						detail
							.as_deref()
							.map(crate::contracts::quote)
							.unwrap_or_else(|| " The worker returned the step.".into()),
					),
					Cause::RetryableFailure => {
						self.run(id).await?.run.failure.as_ref().map(|f| crate::contracts::quote(&f.message))
					}
					_ => None,
				};
				if let Some(why) = why {
					detail = Some(format!("{} could not run. See the log for run {id}.\nReason:{why}", step.name));
				}
			}
			return self.stop(doc, Cause::LimitReached, reason, detail).await;
		}
		let delay = if counts { retry_delay_seconds(doc.item.attempts) } else { RETURN_DELAY_SECONDS };
		doc.ready_ms = self.now_ms() + delay * 1000;
		self.go(doc, cause, note).await
	}

	async fn settled_item(&mut self, who: &Who, id: &WorkItemId) -> Result<StoredItem, Fault> {
		boxed(|| self.settle_all()).await?;
		let doc = self.item(id).await?;
		self.shown(who, doc).await
	}

	pub async fn item_reply(&mut self, status: u16, who: &Who, id: &WorkItemId) -> Result<Reply, Fault> {
		Reply::json(status, &self.settled_item(who, id).await?)
	}

	/// Called by the background worker when a lease has run out.
	/// `counts` is whether this was an attempt.
	pub async fn expire(&mut self, run: &RunDoc, counts: bool) -> Result<(), Fault> {
		let mut doc = self.item(&run.run.work_item_id).await?;
		if self.is_stopped() {
			return self.end_for_stop(&mut doc).await.map(drop);
		}
		self.end_run(&mut doc, RunState::Expired, |_| {}).await?;
		self.again(&mut doc, Cause::LeaseExpired, counts, None).await
	}
}

/// What the rules make of this cause now.
fn next_step(item: &StoredItem, cause: Cause) -> Result<Work, Fault> {
	let from = item.status;
	let next = from.rule().zip(cause.rule()).and_then(|(status, cause)| {
		let now = Work { status, held: item.run_id.is_some(), fence: item.fence.map_or(0, |fence| fence.0) };
		guild_rules::step(now, cause)
	});
	next.ok_or_else(|| {
		let detail = format!("A work item that is `{}` cannot do this.", word(from));
		refuse(ErrorCode::InvalidState, detail).is(from)
	})
}

/// Whether it is on offer to people of its department and to no agent.
fn open_to_people(item: &StoredItem, candidates: &[Party]) -> bool {
	matches!(item.assignee, Some(Assignee::Department { .. }))
		&& !candidates.is_empty()
		&& candidates.iter().all(|candidate| matches!(candidate, Party::Member(_)))
}

pub fn passes(doc: &ItemDoc, reason: StopReason) -> u32 {
	doc.passes.get(&word(reason)).copied().unwrap_or(0)
}

/// The ask that the work item waits for, if Guild stopped it.
pub fn open_decision(item: &StoredItem) -> Option<&AskId> {
	match &item.waiting_for {
		Some(WaitFor::Decision { ask_id }) => Some(ask_id),
		_ => None,
	}
}

impl ItemDoc {
	pub fn must_keep_holder(&self) -> bool {
		self.item.on_failure == OnFailure::End && self.item.fence.is_some()
	}

	pub fn may_replace_run(&self) -> Result<(), Fault> {
		if self.must_keep_holder() {
			let why = "After the first claim the holder cannot be replaced when `on_failure` is `end`.";
			return Err(refuse(ErrorCode::InvalidState, why).is(self.item.status));
		}
		Ok(())
	}
}

fn stale(run: &Run) -> Fault {
	match run.state {
		RunState::Active => refuse(ErrorCode::StaleFence, "`Fencing-Token` is not the `fence` of this run."),
		over => refuse(ErrorCode::StaleFence, format!("The run is `{}`.", word(over))).is(over),
	}
}

/// For an event, which is stored with the spend. `Sight` takes it out for those who may not see it.
fn summary(run: &Costly<Run>) -> RunSummary {
	RunSummary {
		id: run.id.clone(),
		fence: run.fence,
		holder: run.holder.clone(),
		runtime_id: run.runtime_id.clone(),
		state: run.state,
		usage: Used { spend_micros: Some(run.spend), ..run.usage },
	}
}

pub fn ask_changed(ask: &Ask) -> AskChanged {
	let (kind, stop_reason) = match &ask.body {
		AskBody::Question { .. } => (AskKind::Question, None),
		AskBody::Review { .. } => (AskKind::Review, None),
		AskBody::Routing { .. } => (AskKind::Routing, None),
		AskBody::Decision { reason, .. } => (AskKind::Decision, Some(*reason)),
		AskBody::Unknown => (AskKind::Unknown, None),
	};
	AskChanged {
		id: ask.id.clone(),
		revision: ask.revision,
		work_item_id: ask.work_item_id.clone(),
		kind,
		state: ask.state,
		from: ask.from.clone(),
		to: ask.to.clone(),
		answered_by: ask.answered_by.clone(),
		escalated_from: ask.escalated_from.clone(),
		pass_reason: ask.pass_reason,
		stop_reason,
	}
}

macro_rules! each_limit {
	($into:ident, $from:ident, $join:expr) => {{
		let Limits {
			max_depth,
			max_children,
			max_descendants,
			max_handoffs,
			max_messages,
			max_asks,
			max_follow_ups,
			max_revisions,
			max_attempts,
			max_returns,
			max_unclaimed_seconds,
			max_runs_per_period,
			max_spend_micros_per_period,
			max_spend_micros_per_root,
		} = $from;
		$into.max_depth = $join($into.max_depth.map(u64::from), max_depth.map(u64::from)).map(|n| n as u32);
		$into.max_children = $join($into.max_children.map(u64::from), max_children.map(u64::from)).map(|n| n as u32);
		$into.max_descendants =
			$join($into.max_descendants.map(u64::from), max_descendants.map(u64::from)).map(|n| n as u32);
		$into.max_handoffs = $join($into.max_handoffs.map(u64::from), max_handoffs.map(u64::from)).map(|n| n as u32);
		$into.max_messages = $join($into.max_messages.map(u64::from), max_messages.map(u64::from)).map(|n| n as u32);
		$into.max_asks = $join($into.max_asks.map(u64::from), max_asks.map(u64::from)).map(|n| n as u32);
		$into.max_follow_ups =
			$join($into.max_follow_ups.map(u64::from), max_follow_ups.map(u64::from)).map(|n| n as u32);
		$into.max_revisions = $join($into.max_revisions.map(u64::from), max_revisions.map(u64::from)).map(|n| n as u32);
		$into.max_attempts = $join($into.max_attempts.map(u64::from), max_attempts.map(u64::from)).map(|n| n as u32);
		$into.max_returns = $join($into.max_returns.map(u64::from), max_returns.map(u64::from)).map(|n| n as u32);
		$into.max_unclaimed_seconds =
			$join($into.max_unclaimed_seconds.map(u64::from), max_unclaimed_seconds.map(u64::from)).map(|n| n as u32);
		$into.max_runs_per_period =
			$join($into.max_runs_per_period.map(u64::from), max_runs_per_period.map(u64::from)).map(|n| n as u32);
		$into.max_spend_micros_per_period = $join($into.max_spend_micros_per_period, *max_spend_micros_per_period);
		$into.max_spend_micros_per_root = $join($into.max_spend_micros_per_root, *max_spend_micros_per_root);
	}};
}

fn fill(into: &mut Limits, from: &Limits) {
	each_limit!(into, from, |a: Option<u64>, b: Option<u64>| a.or(b));
}

fn lower(into: &mut Limits, from: &Limits) {
	each_limit!(into, from, |a: Option<u64>, b: Option<u64>| a.into_iter().chain(b).min());
}

/// Whether the new ceilings allow more than the old ones anywhere.
pub fn raises(old: &Limits, new: &Limits) -> bool {
	let mut both = new.clone();
	lower(&mut both, old);
	both != *new
}

pub fn raises_workspace_limits(old: &WorkspaceLimits, change: &UpdateWorkspaceLimits) -> bool {
	let mut before = old.ceilings.clone();
	fill(&mut before, &WorkspaceLimits::DEFAULTS.ceilings);
	let period = old.period_seconds.or(WorkspaceLimits::DEFAULTS.period_seconds);
	raises(&before, &change.ceilings.clone().on(&before)) || change.period_seconds.is_some_and(|new| new < period)
}

#[test]
fn workspace_limits_use_the_ceiling_and_period_in_effect() {
	use serde_json::json;

	for (old, change, raised) in [
		(json!({}), json!({"max_depth":4}), false),
		(json!({}), json!({"max_depth":5}), true),
		(json!({}), json!({"max_depth":null}), true),
		(json!({"max_depth":6}), json!({"max_depth":5}), false),
		(json!({"max_depth":2}), json!({"max_depth":3}), true),
		(json!({"max_depth":2}), json!({"max_depth":null}), true),
		(json!({}), json!({"period_seconds":86_399}), true),
		(json!({}), json!({"period_seconds":86_400}), false),
		(json!({}), json!({"period_seconds":null}), true),
		(json!({"period_seconds":90_000}), json!({"period_seconds":89_999}), true),
		(json!({"period_seconds":90_000}), json!({"period_seconds":90_001}), false),
		(json!({"period_seconds":90_000}), json!({"max_depth":2}), false),
	] {
		let before: WorkspaceLimits = serde_json::from_value(old.clone()).unwrap();
		let patch: UpdateWorkspaceLimits = serde_json::from_value(change.clone()).unwrap();
		assert_eq!(raises_workspace_limits(&before, &patch), raised, "{old} to {change}");
	}
}

pub fn small(field: &str, value: Option<&Value>) -> Result<(), Fault> {
	match value.map(|v| v.to_string().len()) {
		Some(size) if size > MAX_JSON_BYTES => {
			Err(refuse(ErrorCode::PayloadTooLarge, format!("`{field}` is over 64 KiB.")))
		}
		_ => Ok(()),
	}
}

pub fn can_create_root(who: &Who) -> Result<(), Fault> {
	match who {
		Who::Member(member) if member.role >= Role::Member => Ok(()),
		Who::Member(_) => Err(forbidden("This needs the role `member` or higher.")),
		Who::Agent(_, connection) | Who::Runtime(connection) if connection.scopes.contains(&Scope::WorkCreate) => {
			Ok(())
		}
		_ => Err(forbidden("The connection has no `work_create` scope.")),
	}
}

pub async fn create_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: CreateWorkItem = cx.body()?;
	boxed(|| create_checked(cx, who, wanted, None)).await
}

pub async fn create_checked(
	cx: &mut Cx<'_>,
	who: Who,
	mut wanted: CreateWorkItem,
	contract: Option<crate::contracts::runs::Start>,
) -> Result<Reply, Fault> {
	cx.open_workspace()?;
	cx.check_parts(&mut wanted, &Clean::default()).await?;
	let parent = match &wanted.parent_id {
		Some(id) => Some(cx.seen(&who, id, "/parent_id").await?),
		None => None,
	};
	if parent.as_ref().is_some_and(|doc| doc.item.contract.is_some()) {
		return Err(refuse(ErrorCode::InvalidState, "Only the contract can order a step."));
	}
	let mut holder = None;
	if parent.is_none() && cx.header("acting-run").is_some() {
		return Err(Fault::field("/parent_id", "is required with `Acting-Run`"));
	}
	match (&who, &parent) {
		(Who::Member(member), _) if member.role >= Role::Member => {}
		(Who::Member(_), _) => return Err(forbidden("This needs the role `member` or higher.")),
		(Who::Agent(agent, _), Some(parent)) => {
			let held = cx.acting(agent).await?;
			let held = held.ok_or_else(|| refuse(ErrorCode::PreconditionRequired, "`Acting-Run` is required."))?;
			if held.item.id != parent.item.id {
				return Err(forbidden("An agent can create children only of the work item it holds."));
			}
			let siblings = Query::default().is("parent", parent.item.id.as_str()).is("status", word(Status::Waiting));
			let stopped = |doc: ItemDoc| open_decision(&doc.item).map(|_| doc.item.key.clone());
			if let Some(stopped) = cx.tx.sift(siblings, stopped).await?.first() {
				let why = format!("{stopped} waits for a person's decision.");
				return Err(refuse(ErrorCode::InvalidState, why));
			}
			holder = Some(held);
		}
		(_, None) => can_create_root(&who)?,
		(Who::Runtime(_), Some(_)) => {
			return Err(forbidden("Only the agent that holds the parent can create a child."));
		}
	}
	let subject = wanted.originator_subject.as_deref();
	let originator = cx.originator(&who, parent.as_ref(), subject, "/originator_subject").await?;
	if let Some(start) = &contract {
		boxed(|| start.ready(cx, &who, &originator, wanted.department_id.as_ref())).await?;
	}
	let mut targets = BTreeMap::new();
	if let Some(checked) = &wanted.checks_id {
		let checked = cx.seen(&who, checked, "/checks_id").await?.item.bare();
		let mut above = parent.clone();
		while let Some(doc) = above {
			if doc.item.id == checked.id {
				return Err(Fault::field("/checks_id", "is above this work item, so this one is a part of it"));
			}
			above = match &doc.item.parent_id {
				Some(id) => Some(cx.item(id).await?),
				None => None,
			};
		}
		if boxed(|| cx.checks_opposite_step(wanted.parent_id.as_ref(), wanted.checks_id.as_ref())).await? {
			let why = "`checks_id` names a part of a step that needs other workers. Create the check without a parent.";
			return Err(refuse(ErrorCode::NotIndependent, why));
		}
		targets.insert(checked.id, (checked.key, checked.status));
	}
	boxed(|| cx.check_people(&who, &originator, &wanted, None)).await?;
	if let Some(assignee) = &wanted.assignee {
		cx.must_listen(&who, assignee).await?;
	}
	boxed(|| cx.check_participants(&who, &originator, &wanted)).await?;
	if let Some(parent) = &parent {
		if parent.item.status.is_terminal() {
			return Err(refuse(ErrorCode::InvalidState, "The parent is closed.").is(parent.item.status));
		}
		if let Some(reason) = over_tree_limit(cx, parent).await? {
			let mut refusal = at_limit("The work tree is at a limit.", reason);
			let Some(mut held) = holder else { return Err(Fault::Refused(refusal)) };
			// An agent that asks for more than it may have stops, and a person decides.
			cx.end_run(&mut held, RunState::Revoked, |_| {}).await?;
			boxed(|| cx.stop(&mut held, Cause::LimitReached, reason, None)).await?;
			refusal.run_ended = true;
			return Reply::json(409, &refusal.problem(&cx.call().request_id));
		}
	}
	if wanted.creator_ref.is_some() && !matches!(who, Who::Agent(..)) {
		return Err(Fault::field("/creator_ref", "is for agents only"));
	}
	let mut first_id = None;
	if let Some(followed) = &wanted.follows_id {
		if parent.is_some() {
			return Err(Fault::field("/follows_id", "is for a work item without a parent"));
		}
		let mut first = cx.first_of_line(&who, followed).await?;
		if let Some(most) = cx.over_line_limit(&first).await? {
			let refusal = at_limit("As many work items follow from the first one as may.", StopReason::FollowUps);
			if !boxed(|| cx.tell_limit(&mut first, StopReason::FollowUps, most)).await? {
				return Err(Fault::Refused(refusal));
			}
			return Reply::json(409, &refusal.problem(&cx.call().request_id));
		}
		first_id = Some(first.item.id.clone());
	}
	wanted.blocked_by.dedup();
	for (i, blocker) in wanted.blocked_by.iter().enumerate() {
		let field = format!("/blocked_by/{i}");
		let blocker = cx.seen(&who, blocker, &field).await?.item.bare();
		if let Some(parent) = &parent {
			cx.no_loop(&blocker.id, &parent.item.id).await?;
		}
		targets.insert(blocker.id, (blocker.key, blocker.status));
	}
	let place = match (&who, wanted.creator_ref.take()) {
		(Who::Agent(agent, connection), Some(creator_ref)) => {
			Some(Place { runtime_id: connection.runtime_id.clone(), agent_id: agent.id.clone(), creator_ref })
		}
		_ => None,
	};
	if parent.is_none() && wanted.start {
		cx.room_here::<ItemDoc>(StopReason::QueuedWorkItems).await?;
	}
	let doc = boxed(|| cx.create(wanted, originator, parent.as_ref(), first_id, place)).await?;
	let id = doc.item.id.clone();
	if let Some(run) = contract {
		boxed(|| crate::contracts::runs::begin(cx, &who, doc, run)).await?;
	}
	if let Some(mut parent) = parent {
		if parent.timing.is_none() {
			// Make a backfill that missed this child read again. An identical replacement can be a no-op.
			cx.tx.hold(&parent).await?;
		} else if parent.note_child() {
			cx.tx.put(&parent).await?;
		}
	}
	let mut item = boxed(|| cx.settled_item(&who, &id)).await?;
	if cx.call().operation.id == "createWorkItem" {
		item.notes = cx.review_notes(&who, &item, &targets).await?;
	}
	Reply::json(201, &item)
}

fn nobody(field: &str) -> Fault {
	Fault::field(field, "is not an active agent or member of this workspace")
}

fn limit_note(reason: StopReason, detail: Option<String>) -> String {
	let limit = format!("Reached the `{}` limit.", word(reason));
	match detail {
		Some(note) => format!("{limit} {note}"),
		None => limit,
	}
}

pub fn at_limit(detail: &str, limit: StopReason) -> Box<Refusal> {
	Box::new(Refusal {
		code: ErrorCode::LimitReached,
		detail: detail.to_owned(),
		errors: vec![],
		conflict: None,
		limit: Some(limit),
		approvable_on_page: None,
		run_ended: false,
	})
}

async fn over_tree_limit(cx: &mut Cx<'_>, doc: &ItemDoc) -> Result<Option<StopReason>, Fault> {
	let parent = &doc.item;
	let limits = cx.limits(parent).await?;
	// The request has stored no work item yet.
	let children = cx.tx.count::<ItemDoc>(Query::default().is("parent", parent.id.as_str())).await?;
	let below_root = cx.tx.count::<ItemDoc>(Query::default().is("root", parent.root_id.as_str())).await? - 1;
	Ok(tree_limit(doc, &limits, children, below_root))
}

pub fn tree_limit(doc: &ItemDoc, limits: &Limits, children: u64, below_root: u64) -> Option<StopReason> {
	let parent = &doc.item;
	let counts = [
		(u64::from(parent.depth), limits.max_depth, StopReason::Depth),
		(children, limits.max_children, StopReason::Children),
		(below_root, limits.max_descendants, StopReason::Descendants),
	];
	let over = |(count, most, reason): &(u64, Option<u32>, StopReason)| {
		most.is_some_and(|most| *count >= u64::from(most) * u64::from(1 + passes(doc, *reason)))
	};
	counts.into_iter().find(over).map(|(_, _, reason)| reason)
}

pub async fn get_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let doc = cx.readable_item(&who).await?;
	let visible = cx.may_see(&who, &doc).await?;
	let mut item = cx.shown(&who, doc).await?;
	if visible {
		if item.contract.as_ref().is_some_and(|r| r.state == guild_contract::contracts::ContractRunState::Stopped) {
			item.result = boxed(|| crate::contracts::graph::stopped_result(cx, &who, &item)).await?;
		}
		let there = Query::default().is("item", item.id.as_str());
		item.comment_count = Some(cx.tx.count::<CommentDoc>(there).await?);
		item.reviews = cx.reviews(&who, [&item.id]).await?.remove(&item.id);
	}
	Reply::json(200, &item)
}

pub async fn list_work_items(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: WorkItemQuery = cx.query()?;
	let mut find = Query::default().is("workspace", cx.workspace_id().as_str()).in_order(query.order);
	let filters = [
		("status", query.status.map(word)),
		("department", query.department_id.map(String::from)),
		("project", query.project_id.map(String::from)),
		("parent", query.parent_id.map(String::from)),
		("root", query.root_id.map(String::from)),
		("assignee", query.assignee_id),
		("involved", query.involves_id),
	];
	for (field, value) in filters {
		if let Some(value) = value {
			find = find.is(field, value);
		}
	}
	if let Some(label) = &query.label {
		let old = Query::default().before(INDEX_VERSION, ITEMS_WITH_LABELS).starting(cx.workspace_id().as_str());
		if !cx.tx.find::<ItemDoc>(old.limit(1)).await?.is_empty() {
			return Err(unavailable("Guild still prepares older work for this search. Try again."));
		}
		// Without a key nothing has a label, and no mark is empty.
		let workspace = cx.workspace_id();
		let mark = sought(&mut cx.tx, &workspace, label).await?;
		find = find.is("label", mark.unwrap_or_default());
	}
	let own = cx.own_ids(&who).await?;
	let names_agents = query.claimable == Some(true) && who.party().is_none();
	if query.claimable == Some(true) {
		// An organization can lower the caller's role without changing the stored offers.
		if matches!(&who, Who::Member(member) if member.role < Role::Member) {
			return Pages::<ItemDoc, StoredItem>::new(find, query.limit, query.cursor)?.reply(cx);
		}
		find = match who.party() {
			Some(party) => find.is("candidate", party_id(&party)),
			None => find.one_of("candidate", own.iter().map(String::as_str)),
		};
	}
	let all = who.connection().is_none_or(|c| c.scopes.contains(&Scope::WorkspaceRead));
	let runtime = who.connection().map(|c| c.runtime_id.clone());
	let mut held = BTreeSet::new();
	let mut departments = BTreeSet::new();
	if !all {
		departments = cx.departments_with(&own).await?;
		let runs = Query::default().one_of("active_holder", own.iter().map(String::as_str));
		let runs: Vec<RunDoc> = cx.tx.find(runs).await?;
		held.extend(runs.into_iter().map(|doc| doc.run.work_item_id.to_string()));
	}
	let purse = cx.purse(&who).await?;
	let words = Words::of(query.q.as_deref());
	let fits = |doc: &ItemDoc| {
		let child_of_held = doc.item.parent_id.as_ref().is_some_and(|id| held.contains(id.as_str()));
		let speaks = doc.speaking_departments().any(|id| departments.contains(id));
		let seen = all || child_of_held || speaks || doc.concerns(&own);
		seen && (words.are_in(&doc.item.title) || words.0 == [doc.item.key.to_lowercase()])
	};
	let show = |mut doc: ItemDoc, used_up_limit| {
		doc.item.used_up_limit = used_up_limit;
		doc.item.creator_ref =
			doc.place.take().zip(runtime.as_ref()).and_then(|(place, runtime)| place.for_runtime(runtime, &own));
		doc.item.paused_run_id = doc.paused_on().cloned();
		if names_agents {
			doc.item.claimable_by = doc
				.candidates
				.iter()
				.filter_map(|party| match party {
					Party::Agent(id) if own.contains(id.as_str()) => Some(id.clone()),
					_ => None,
				})
				.collect();
		}
		doc.item.shown(purse.sees_all(doc.spenders.as_ref()))
	};
	let mut pages = Pages::new(find, query.limit, query.cursor)?;
	let (mut together, mut limits) = (0, BTreeMap::new());
	while let Some(doc) = pages.next(cx).await? {
		// What `next` read at once has its limits looked up at once.
		if together == 0 {
			let batch = || std::iter::once(&doc).chain(pages.ahead());
			together = batch().count();
			limits = cx.used_up_limits(&who, batch().filter(|doc| fits(doc))).await?;
		}
		together -= 1;
		if fits(&doc) {
			let limit = limits.remove(&doc.item.id);
			pages.add(show(doc, limit));
		}
	}
	pages.reply(cx)
}

pub async fn close_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: Close = cx.body()?;
	let doc = cx.visible_item(&who).await?;
	cx.may_plan(&who, &doc).await?;
	let withdraws =
		wanted.outcome == CloseAs::Canceled && matches!(&who, Who::Member(member) if member.id == doc.item.originator);
	if (open_decision(&doc.item).is_some() && !withdraws)
		|| doc.item.step.as_ref().is_some_and(|s| s.kind == guild_contract::contracts::StepKind::Decide)
	{
		cx.need_member(&who)?;
	}
	let cause = match wanted.outcome {
		CloseAs::Canceled => Cause::Cancel,
		CloseAs::Rejected => Cause::Reject,
	};
	let id = doc.item.id.clone();
	boxed(|| cx.close(doc, cause, Some(wanted.reason))).await?;
	cx.item_reply(200, &who, &id).await
}

impl Cx<'_> {
	/// The originator, the leader, an admin, or the agent that holds the parent and says so in `Acting-Run`.
	pub async fn may_plan(&mut self, who: &Who, doc: &ItemDoc) -> Result<(), Fault> {
		let allowed = match who {
			_ if self.leads(who, &doc.item).await? => true,
			Who::Member(member) => member.role >= Role::Admin || member.id == doc.item.originator,
			Who::Agent(agent, _) => {
				let parent = self.acting(agent).await?;
				let parent =
					parent.ok_or_else(|| refuse(ErrorCode::PreconditionRequired, "`Acting-Run` is required."))?;
				doc.item.parent_id.as_ref() == Some(&parent.item.id)
			}
			Who::Runtime(_) => false,
		};
		if allowed {
			return Ok(());
		}
		Err(forbidden("Only the originator, the leader, an admin or the holder of the parent may do this."))
	}

	pub fn need_person(&self) -> Result<(), Fault> {
		if self.call().caller.person_present {
			return Ok(());
		}
		let mut fault = refuse(ErrorCode::PersonRequired, "Only a signed-in person may do this.");
		if let Some(request) = self.call().caller.approved_request()
			&& let Fault::Refused(refusal) = &mut fault
		{
			refusal.approvable_on_page = Some(false);
			if request.operation == RequestOperation::UpdateWorkspace {
				refusal.detail = "A page can approve the coordinator and limits. Keep or lower each ceiling, starting \
					from its default if unset. Keep or lengthen the period. Sign in as a person to raise a ceiling, \
					shorten the period or clear a limit."
					.into();
			}
		}
		Err(fault)
	}

	/// A person's token does not help an agent that sends it with `Acting-As`.
	pub fn need_member(&self, who: &Who) -> Result<(), Fault> {
		match who {
			Who::Member(_) => self.need_person(),
			_ => Err(refuse(ErrorCode::PersonRequired, "Only a signed-in person may do this.")),
		}
	}

	/// Gives the work item to someone and queues it at once.
	pub async fn give(&mut self, doc: &mut ItemDoc, assignee: Option<Assignee>, note: String) -> Result<(), Fault> {
		doc.may_replace_run()?;
		if doc.item.run_id.is_some() {
			self.end_run(doc, RunState::Revoked, |_| {}).await?;
		}
		let moved = self.set_assignee(doc, assignee).await?;
		doc.ready_ms = 0;
		if doc.item.status == Status::Backlog {
			let fields: &[&str] = if moved { &["assignee", "department_id"] } else { &["assignee"] };
			return self.edited(doc, fields).await;
		}
		self.go(doc, Cause::Reassign, Some(note)).await
	}

	/// The active run, if any, has already ended. True if the work goes to another department.
	pub async fn set_assignee(&mut self, doc: &mut ItemDoc, assignee: Option<Assignee>) -> Result<bool, Fault> {
		doc.involved.extend(assignee.iter().map(|a| assignee_id(a).to_owned()));
		doc.assignee_gone = false;
		doc.back = None;
		self.withdraw_route(doc).await?;
		doc.given_by = Some(self.actor.clone());
		doc.claimed_as = None;
		let to = match &assignee {
			Some(Assignee::Department { id, .. }) if doc.item.department_id.as_ref() != Some(id) => Some(id.clone()),
			_ => None,
		};
		if doc.item.assignee != assignee {
			doc.item.assignee = assignee;
			boxed(|| self.workers_changed(doc, None)).await?;
		}
		let moved = to.is_some();
		if let Some(id) = &to {
			let department = self.department(id).await?;
			doc.involved.extend(department.leader().map(ToString::to_string));
		}
		if moved && let Some(left) = std::mem::replace(&mut doc.item.department_id, to) {
			// It may have taken a place there.
			self.recheck_queue_of(left.as_str()).await?;
		}
		Ok(moved)
	}

	/// Records the answer to a decision and lifts the stop once.
	async fn decide(&mut self, doc: &mut ItemDoc, mut ask: AskDoc, answer: Answer, by: &Member) -> Result<Ask, Fault> {
		let AskBody::Decision { reason, .. } = &ask.ask.body else {
			return Err(Fault::Internal("the ask is not a decision".into()));
		};
		let goes_on = matches!(answer, Answer::Decision { choice: Choice::Continue | Choice::Reassign, .. });
		let per_root = *reason == StopReason::SpendPerRoot;
		match reason {
			_ if !goes_on => {}
			StopReason::SpendPerRoot => {
				let used = self.spend_of_tree(doc).await?;
				// Several work items can stop at one crossing. Only the first answer gives the root more.
				if self.root_used_up(doc, used).await?.is_some() {
					let yes = Yes { at_ms: self.now_ms(), used };
					let yes = BTreeMap::from([(doc.item.root_id.to_string(), yes)]);
					match self.other_root(doc).await? {
						Some(mut root) => {
							root.go_on(*reason, yes);
							self.tx.put(&root).await?;
						}
						None => doc.go_on(*reason, yes),
					}
				}
			}
			StopReason::SpendPerPeriod => {
				let yes = self.yes_for_period(doc).await?;
				// If nothing stops it any more, the period has room again.
				if !yes.is_empty() {
					doc.go_on(*reason, yes);
				}
			}
			StopReason::Descendants => {
				let passes = doc.passes.entry(word(reason)).or_default();
				*passes += 1;
				let passes = *passes;
				// The later orders of a contract count the same tree. The answer lets them go on too.
				if let Some(mut root) = self.other_root(doc).await?.filter(|root| root.item.contract.is_some()) {
					let own = root.passes.entry(word(reason)).or_default();
					*own = passes.max(*own);
					self.tx.put(&root).await?;
				}
			}
			_ => *doc.passes.entry(word(reason)).or_default() += 1,
		}
		if per_root {
			self.recheck_tree(doc.item.root_id.as_str()).await?;
		}
		if *reason == StopReason::BlockerFailed {
			let mut failed = Vec::new();
			for id in doc.item.blocked_by.clone() {
				let status = self.item(&id).await?.item.status;
				if status.is_terminal() && status != Status::Completed {
					failed.push(id);
				}
			}
			if !failed.is_empty() {
				self.change_blockers(doc, vec![], failed).await?;
			}
		}
		ask.ask.answered_by = Some(Party::Member(by.id.clone()));
		self.answered(Some(doc), &mut ask, answer).await?;
		Ok(ask.ask)
	}

	pub async fn answered(&mut self, doc: Option<&ItemDoc>, ask: &mut AskDoc, answer: Answer) -> Result<(), Fault> {
		ask.ask.state = AskState::Answered;
		ask.ask.revision = next(ask.ask.revision);
		ask.ask.answer = Some(answer);
		ask.ask.answered_at = Some(self.time());
		self.tx.put(ask).await?;
		self.emit_ask(doc, &ask.ask, EventBody::AskAnswered).await
	}

	pub async fn ask(&mut self, id: &AskId) -> Result<AskDoc, Fault> {
		self.tx.get(&within(&self.workspace_id(), id)).await?.ok_or_else(not_found)
	}
}

pub async fn assign_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: Assign = cx.body()?;
	let mut doc = cx.visible_item(&who).await?;
	if wanted.assignee.is_none() && cx.can_return_step(&who, &doc).await? {
		// Keep the approved role and the original giver's access restrictions.
		cx.need_person()?;
		doc.back = None;
		cx.go(&mut doc, Cause::Reassign, Some(wanted.note)).await?;
		return cx.item_reply(200, &who, &doc.item.id).await;
	}
	cx.may_plan(&who, &doc).await?;
	if doc.item.contract.is_some() || doc.item.step.is_some() {
		return Err(refuse(ErrorCode::InvalidState, "A contract controls this assignment."));
	}
	let decision = open_decision(&doc.item).cloned();
	if decision.is_some() {
		cx.need_member(&who)?;
		doc.may_replace_run()?;
	}
	if let Some(assignee) = &wanted.assignee {
		cx.may_give(&who, &doc, assignee).await?;
	}
	if let (Some(id), Who::Member(member)) = (decision, &who) {
		let ask = cx.ask(&id).await?;
		let answer =
			Answer::Decision { choice: Choice::Reassign, assignee: wanted.assignee.clone(), note: wanted.note.clone() };
		boxed(|| cx.decide(&mut doc, ask, answer, member)).await?;
	}
	let assignee = match wanted.assignee {
		Some(assignee) => Some(assignee),
		None => cx.router_for(&doc.item).await?.and_then(|router| router.assignee()),
	};
	cx.give(&mut doc, assignee, wanted.note).await?;
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn answer_ask(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: AnswerAsk = cx.body()?;
	let (ask, read) = cx.ask_to_answer(&who).await?;
	let confirmed = cx.call().caller.approved_answer();
	if matches!(who, Who::Member(_)) {
		if confirmed.is_none() {
			cx.need_person()?;
		}
		if wanted.usage.is_some() {
			return Err(Fault::field("/usage", "is for agents only"));
		}
	}
	need_open(&ask.ask)?;
	// The ask can have moved away and come back, and then the caller answers what it was asked before that.
	if cx.call().headers.contains_key("if-match") {
		cx.if_match(read)?;
	}
	if let Some(confirmed) = confirmed {
		same_revision(confirmed.ask_revision, ask.ask.revision)?;
	}
	let Some(on) = &ask.ask.work_item_id else {
		let ask = cx.answer_for_all(ask, wanted.answer, wanted.usage).await?;
		return Reply::json(200, &ask);
	};
	let mut doc = cx.item(on).await?;
	let options = match &ask.ask.body {
		AskBody::Question { .. } => {
			let closed = matches!(ask.ask.body, AskBody::Question { closed: true, .. });
			if closed {
				cx.need_member(&who)?;
			}
			let ask = cx.answer_question(&mut doc, ask, wanted.answer, wanted.usage).await?;
			if closed && doc.item.step.as_ref().is_some_and(|s| s.kind == guild_contract::contracts::StepKind::Decide) {
				cx.go(&mut doc, Cause::Submit, None).await?;
			}
			return Reply::json(200, &ask);
		}
		AskBody::Decision { options, .. } => options,
		AskBody::Review { .. } => {
			let ask = cx.answer_review(&mut doc, ask, wanted.answer, wanted.usage).await?;
			return Reply::json(200, &ask);
		}
		AskBody::Routing { .. } => {
			let ask = cx.answer_route(&who, &mut doc, ask, wanted.answer, wanted.usage).await?;
			return Reply::json(200, &ask);
		}
		AskBody::Unknown => return Err(Fault::Internal("the ask has no known kind".into())),
	};
	let Who::Member(member) = &who else { return Err(Fault::Internal("a decision is put to a person".into())) };
	let Answer::Decision { choice, assignee, note } = wanted.answer.clone() else {
		return Err(Fault::field("/answer/kind", "must be `decision`, like the ask"));
	};
	if !options.contains(&choice) {
		return Err(Fault::field("/answer/choice", "is not one of the ask's options"));
	}
	if (choice == Choice::Reassign) != assignee.is_some() {
		return Err(Fault::field("/answer/assignee", "goes with `reassign` and only with it"));
	}
	if let Some(assignee) = &assignee {
		cx.may_give(&who, &doc, assignee).await?;
	}
	let answered = boxed(|| cx.decide(&mut doc, ask, wanted.answer, member)).await?;
	match choice {
		Choice::Continue => {
			if doc.item.step.is_some() && doc.item.result.take().is_some() {
				boxed(|| cx.pending_step(&doc, None)).await?;
			}
			doc.ready_ms = 0;
			cx.go(&mut doc, Cause::Resume, Some(note)).await?;
		}
		Choice::Reassign => cx.give(&mut doc, assignee, note).await?,
		Choice::Accept => cx.go(&mut doc, Cause::Approve, Some(note)).await?,
		Choice::Cancel => boxed(|| cx.close(doc, Cause::Cancel, Some(note))).await?,
		Choice::Unknown => return Err(Fault::Internal("the options were checked above".into())),
	}
	Reply::json(200, &answered)
}

fn not_claimable(detail: &str, item: &StoredItem, used: Option<&UsedUp>, who: &Who) -> Refusal {
	Refusal {
		code: ErrorCode::NotClaimable,
		detail: detail.into(),
		errors: vec![],
		conflict: Some(Conflict {
			status: Some(word(item.status)),
			holds: item.holds.clone(),
			resets_at: used.and_then(|used| used.limit.resets_at),
			used_up_limit: used.and_then(|used| used.shown(who)),
			..Default::default()
		}),
		limit: used.map(|used| used.limit.reason),
		approvable_on_page: None,
		run_ended: false,
	}
}

pub async fn claim_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: Claim = cx.body()?;
	let mut doc = cx.visible_item(&who).await?;
	// The run of a person has no lease, so nobody would take the work back from a program that forgot the header.
	if matches!(who, Who::Member(_)) && !cx.call().caller.person_present {
		let why = "Name your agent with `Acting-As`. Without it, only a signed-in person can claim.";
		return Err(refuse(ErrorCode::PersonRequired, why));
	}
	let party = who
		.party()
		.ok_or_else(|| forbidden("A runtime claims for one of its agents. Name your agent with `Acting-As`."))?;
	if matches!(&who, Who::Member(member) if member.role < Role::Member) {
		return Err(forbidden("This needs the role `member` or higher."));
	}
	// After the end of a stop, the sweep may not have come to it yet. Whoever may check something can have worked on it
	// since the offer.
	let recheck = doc.item.checks_id.is_some() || doc.must_keep_holder();
	if recheck || doc.item.holds.contains(&Hold::Stopped) || cx.waits_for_a_look(&doc).await? {
		cx.recheck.insert(crate::store::Doc::key(&doc));
		boxed(|| cx.settle_all()).await?;
		doc = cx.item(&doc.item.id).await?;
	}
	if !guild_rules::may_claim(doc.item.status == Status::Queued, doc.candidates.contains(&party)) {
		if (doc.item.step.is_some() || doc.contract_offer) && boxed(|| cx.excluded_from_offer(&doc, &who)).await? {
			return Err(refuse(ErrorCode::NotIndependent, "This work needs an independent worker."));
		}
		let used = cx.holding(&[&doc]).await?.remove(&doc.item.id);
		let refusal = not_claimable("This work item is not on offer to you.", &doc.item, used.as_ref(), &who);
		if recheck {
			// This stores what the look above found.
			return Reply::json(409, &refusal.problem(&cx.call().request_id));
		}
		return Err(Fault::Refused(Box::new(refusal)));
	}
	if let Some(used) = cx.used_up(Some(&doc)).await? {
		// The sweep has not held it yet. This stores the hold.
		cx.recheck.insert(crate::store::Doc::key(&doc));
		boxed(|| cx.settle_all()).await?;
		let item = cx.item(&doc.item.id).await?.item;
		let refusal = not_claimable("No more runs can start in this period.", &item, Some(&used), &who);
		return Reply::json(409, &refusal.problem(&cx.call().request_id));
	}
	if doc.item.step.is_some() {
		boxed(|| cx.contract_worker(&doc, &party)).await?;
	} else if (doc.item.depth > 1 || doc.contract_offer) && !boxed(|| cx.independent_offer(&doc, &party)).await? {
		return Err(refuse(ErrorCode::NotIndependent, "This part needs an independent worker."));
	}
	let next_work = next_step(&doc.item, Cause::Claim)?;
	let bills = cx.bill_run(&party).await?;
	let counted = cx.count_start(Some(&mut doc.item), &party).await?;
	if matches!(party, Party::Agent(_)) {
		doc.note_spender(&party);
	}
	let lease = matches!(party, Party::Agent(_)).then(|| wanted.lease_seconds.unwrap_or(DEFAULT_LEASE_SECONDS));
	let run = Run {
		id: cx.id(),
		work_item_id: doc.item.id.clone(),
		fence: Fence(next_work.fence),
		holder: party.clone(),
		runtime_id: who.connection().map(|c| c.runtime_id.clone()),
		state: RunState::Active,
		lease_expires_at: lease.map(|seconds| cx.after(seconds.into())),
		progress: None,
		accepts_guidance: wanted.accepts_guidance,
		model: None,
		usage: Used::default(),
		spend_reporter: bills.first().map(|bill| bill.reporter.clone()),
		spend_source: SpendSource::Unknown,
		failure: None,
		result: None,
		note: None,
		started_at: cx.time_in_order(),
		ended_at: None,
	};
	let stored = RunDoc {
		workspace_id: cx.workspace_id(),
		run: run.clone().into(),
		counted: matches!(party, Party::Agent(_)).then_some(counted),
		bills,
		lease_seconds: lease,
		extra_lease_for: None,
		resumed: None,
		progress_sent_ms: 0,
		ended_by_stop: None,
	};
	cx.tx.put(&stored).await?;
	let mut own: Option<Agent> = None;
	if let Party::Agent(id) = &party {
		own = Some(cx.count_run(id, |active| active + 1).await?);
	}
	doc.paused_run = None;
	doc.item.run_id = Some(run.id.clone());
	doc.involved.insert(party_id(&party).to_owned());
	cx.take_step(&mut doc, Cause::Claim, next_work, None).await?;
	let briefing = briefing(cx, &who, doc, run, own).await?;
	let mut reply = Reply::json(201, &briefing)?;
	reply.run_id = Some((cx.workspace_id(), briefing.run.id));
	Ok(reply)
}

/// The answer to a claim once more, while its run goes on.
pub async fn brief_again(cx: &mut Cx<'_>, run: &RunId) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let run = cx.run(run).await?.run.shown(false);
	let doc = cx.item(&run.work_item_id).await?;
	let own = match &run.holder {
		Party::Agent(id) => Some(cx.agent(id).await?.agent),
		Party::Member(_) => None,
	};
	Reply::json(201, &briefing(cx, &who, doc, run, own).await?)
}

async fn briefing(
	cx: &mut Cx<'_>,
	who: &Who,
	doc: ItemDoc,
	mut run: Run,
	agent: Option<Agent>,
) -> Result<Briefing<Box<serde_json::value::RawValue>>, Fault> {
	let purse = cx.purse(who).await?;
	run.usage.spend_micros = Some(0);
	let by_item = || Query::default().is("item", doc.item.id.as_str());
	let mut inherited_resources = Vec::new();
	let mut projects: Vec<ProjectId> = doc.item.project_id.iter().cloned().collect();
	let mut parent = doc.item.parent_id.clone();
	while let Some(id) = parent {
		let ancestor = cx.item(&id).await?.item.bare();
		inherited_resources.extend(ancestor.resources);
		projects.extend(ancestor.project_id.filter(|id| !projects.contains(id)));
		parent = ancestor.parent_id;
	}
	for id in &projects {
		inherited_resources.extend(cx.project(id).await?.project.resources);
	}
	let department = match &doc.item.department_id {
		Some(id) => Some(cx.department(id).await?.department),
		None => None,
	};
	let mut related: Vec<ItemDoc> = cx.tx.find(Query::default().is("parent", doc.item.id.as_str())).await?;
	let mut visible: BTreeSet<_> = related.iter().map(|child| child.item.id.clone()).collect();
	for blocker in &doc.item.blocked_by {
		related.push(cx.item(blocker).await?);
	}
	let blockers = doc.item.blocked_by.iter().cloned().collect();
	visible.extend(cx.visible_among(who, blockers).await?);
	let reviews = cx.reviews(who, &visible).await?;
	let asks: Vec<AskDoc> = cx.tx.find(by_item().newest(50)).await?;
	let comments: Vec<CommentDoc> = cx.tx.find(by_item().newest(50)).await?;
	let runs: Vec<RunDoc> = cx.tx.find(by_item()).await?;
	let runs = runs.into_iter().map(|doc| {
		let sees = purse.sees(party_id(&doc.run.holder));
		doc.run.shown(sees)
	});
	let mut earlier_runs: Vec<Run> = runs.filter(|r| r.state != RunState::Active).collect();
	earlier_runs.sort_by_key(|r| r.fence);
	earlier_runs.drain(..earlier_runs.len().saturating_sub(20));
	let guidance = cx.waiting_messages(&doc, &run.holder).await?;
	let mut peers: Vec<ItemDoc> = match &doc.item.parent_id {
		Some(parent) => cx.tx.find(Query::default().is("parent", parent.as_str()).is("open", 1)).await?,
		None => vec![],
	};
	peers.retain(|peer| peer.item.id != doc.item.id);
	let peers = peers.into_iter().map(|d| d.item.bare());
	let (skills, agent_resources) = agent.map(|a| (a.skills, a.resources)).unwrap_or_default();
	let continuation = doc.continuations.get(party_id(&run.holder)).cloned();
	let mut work_item = cx.shown(who, doc).await?;
	if work_item.step.is_some() {
		boxed(|| cx.brief_step(&mut work_item, &run)).await?;
	}
	Ok(Briefing {
		continuation,
		run,
		work_item,
		department,
		inherited_resources,
		skills,
		agent_resources,
		related: results_of(related, &reviews),
		asks: asks.into_iter().map(|d| d.ask).collect(),
		comments: comments.into_iter().map(|d| d.comment).collect(),
		guidance,
		peers: peers.map(|i| Peer { work_item_id: i.id, key: i.key, title: i.title, assignee: i.assignee }).collect(),
		earlier_runs,
	})
}

/// The results as a briefing shows them. When all together are too large, the oldest are left out. Every `summary`
/// goes before any `output`, because the agent reads those.
fn results_of(related: Vec<ItemDoc>, reviews: &BTreeMap<WorkItemId, Vec<ItemReview>>) -> Vec<RelatedResult> {
	let related = related.into_iter().map(|d| d.item.bare()).map(|item| {
		let result = RelatedResult {
			closed: item.is_over(),
			reviews: reviews.get(&item.id).cloned(),
			work_item_id: item.id,
			key: item.key,
			title: item.title,
			status: item.status,
			result: item.result,
			result_left_out: false,
			failure: item.failure,
		};
		// Work that is still open has the newest one.
		((item.closed_at.is_none(), item.closed_at), result)
	});
	let (closed, mut related): (Vec<_>, Vec<_>) = related.unzip();
	let mut newest: Vec<usize> = (0..related.len()).collect();
	newest.sort_by_key(|&i| std::cmp::Reverse(closed[i]));
	let mut left = Some(RESULTS_BYTES);
	for &i in &newest {
		let Some(result) = &related[i].result else { continue };
		left = left.and_then(|left| left.checked_sub(result.summary.len()));
		if left.is_none() {
			related[i].result = None;
			related[i].result_left_out = true;
		}
	}
	for &i in &newest {
		let Some(Submission { output: Some(output), .. }) = &related[i].result else { continue };
		let size = serde_json::to_vec(output).map_or(usize::MAX, |text| text.len());
		left = left.and_then(|left| left.checked_sub(size));
		if left.is_none() {
			related[i].result.as_mut().expect("it was just there").output = None;
			related[i].result_left_out = true;
		}
	}
	related
}

pub async fn list_runs(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: PageQuery = cx.query()?;
	let doc = cx.visible_item(&who).await?;
	let runs = Query::default().is("item", doc.item.id.as_str());
	let purse = cx.purse(&who).await?;
	let show = |doc: RunDoc| {
		let sees = purse.sees(party_id(&doc.run.holder));
		Some(doc.run.shown(sees))
	};
	cx.page(runs, query.limit, query.cursor, show).await
}

pub async fn get_run(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let run = cx.run(&cx.path_id("run_id")?).await?;
	let item = cx.item(&run.run.work_item_id).await?;
	if !cx.may_see(&who, &item).await? {
		return Err(not_found());
	}
	Reply::json(200, &cx.shown_run(&who, run.run).await?)
}

pub async fn heartbeat_run(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (who, mut run, mut doc) = cx.held().await?;
	let beat: Heartbeat = cx.body()?;
	if let Some(seconds) = run.lease_seconds {
		let seconds = beat.lease_seconds.unwrap_or(seconds);
		run.lease_seconds = Some(seconds);
		run.run.lease_expires_at = Some(cx.after(seconds.into()));
		run.extra_lease_for = None;
	}
	let mut store_item = false;
	if let Some(continuation) = beat.continuation {
		doc.continuations.insert(party_id(&run.run.holder).to_owned(), continuation);
		store_item = true;
	}
	if beat.model.is_some() {
		run.run.model = beat.model;
	}
	let over = cx.count(&mut doc, &mut run, beat.usage).await?;
	store_item |= beat.usage.is_some();
	let old = run.run.progress.clone();
	let message = beat.progress.or_else(|| old.as_ref().map(|p| p.message.clone()));
	let percent = beat.percent.or_else(|| old.as_ref().and_then(|p| p.percent));
	let news = old.as_ref().is_none_or(|p| Some(&p.message) != message.as_ref() || p.percent != percent);
	if let Some(message) = message.filter(|_| news) {
		run.run.progress = Some(Progress { message, percent, at: cx.time() });
	}
	let unsent = run.run.progress.clone().filter(|p| p.at.0.as_millisecond() > run.progress_sent_ms);
	if let Some(progress) = unsent.filter(|_| cx.now_ms() - run.progress_sent_ms >= 2000) {
		run.progress_sent_ms = cx.now_ms();
		let body = RunProgressed { work_item_id: doc.item.id.clone(), run: summary(&run.run), progress };
		cx.emit_about(&doc, EventBody::RunProgressedEvent(body)).await?;
	}
	cx.tx.put(&run).await?;
	if store_item {
		cx.tx.put(&doc).await?;
	}
	if let Some(reason) = over {
		let ended = cx.end_run(&mut doc, RunState::Revoked, |_| {}).await?;
		boxed(|| cx.stop(&mut doc, Cause::LimitReached, reason, None)).await?;
		return Reply::json(200, &cx.shown_run(&who, ended).await?);
	}
	// A person works without a lease, and keeps the work.
	if cx.is_stopped() && run.lease_seconds.is_some() {
		let ended = cx.end_for_stop(&mut doc).await?;
		return Reply::json(200, &cx.shown_run(&who, ended).await?);
	}
	Reply::json(200, &cx.shown_run(&who, run.run).await?)
}

pub async fn submit_run(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (who, mut run, mut doc) = cx.held_or_stopped().await?;
	let wanted: Submit = cx.body()?;
	if wanted.model.is_some() {
		run.run.model = wanted.model;
	}
	small("output", wanted.result.output.as_ref())?;
	cx.check_values(&doc, &run.run.holder, &wanted.result).await?;
	for (i, artifact) in wanted.artifacts.iter().enumerate() {
		Clean::default().name(&format!("/artifacts/{i}/name"), &artifact.name)?;
		Clean::default().address(&format!("/artifacts/{i}/uri"), &artifact.uri)?;
	}
	let children = Query::default().is("parent", doc.item.id.as_str()).is("open", 1);
	if !cx.tx.keys_of::<ItemDoc>(children.limit(1)).await?.is_empty() {
		return Err(refuse(ErrorCode::OpenChildren, "A child is still open."));
	}
	let run_id = run.run.id.clone();
	if let Some(continuation) = wanted.continuation {
		doc.continuations.insert(party_id(&run.run.holder).to_owned(), continuation);
	}
	let over = boxed(|| cx.report(&mut doc, run, wanted.usage)).await?;
	doc.item.result = Some(wanted.result.clone());
	cx.tx.put(&doc).await?;
	cx.add_artifacts(&doc, Some(run_id.clone()), who.actor(), wanted.artifacts).await?;
	let submitted = cx.end_run(&mut doc, RunState::Submitted, |run| run.result = Some(wanted.result)).await?;
	if let Some(reason) = over {
		if doc.item.step.is_some() {
			boxed(|| cx.pending_step(&doc, Some(&submitted))).await?;
		}
		boxed(|| cx.stop(&mut doc, Cause::LimitReached, reason, None)).await?;
	} else if doc.item.review == ReviewPolicy::None {
		cx.go(&mut doc, Cause::Submit, None).await?;
	} else {
		cx.go(&mut doc, Cause::SubmitForReview, None).await?;
		boxed(|| cx.ask_reviewer(&mut doc, run_id)).await?;
	}
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn release_run(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (who, run, mut doc) = cx.held().await?;
	let wanted: Release = cx.body()?;
	if let Some(continuation) = wanted.continuation {
		doc.continuations.insert(party_id(&run.run.holder).to_owned(), continuation);
	}
	let over = boxed(|| cx.report(&mut doc, run, wanted.usage)).await?;
	let note = Some(wanted.reason).filter(|r| !r.is_empty());
	cx.end_run(&mut doc, RunState::Released, |run| run.note = note.clone()).await?;
	if let Some(reason) = over {
		cx.stop(&mut doc, Cause::LimitReached, reason, note).await?;
	} else if cx.is_stopped() && !wanted.counts && doc.item.on_failure != OnFailure::End {
		doc.ready_ms = 0;
		cx.go(&mut doc, Cause::Release, note).await?;
	} else {
		cx.again(&mut doc, Cause::Release, wanted.counts, note).await?;
	}
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn fail_run(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (who, run, mut doc) = cx.held_or_stopped().await?;
	let wanted: Fail = cx.body()?;
	if wanted.retryable && run.run.state != RunState::Active {
		return Err(stale(&run.run));
	}
	let over = boxed(|| cx.report(&mut doc, run, wanted.usage)).await?;
	let failure = wanted.failure.clone();
	cx.end_run(&mut doc, RunState::Failed, |run| run.failure = Some(failure)).await?;
	if !wanted.retryable || doc.item.on_failure == OnFailure::End {
		doc.item.failure = Some(wanted.failure);
		if over == Some(StopReason::SpendPerRoot) {
			cx.hold_tree(&mut doc).await?;
		}
		let note = over.filter(|_| doc.item.on_failure == OnFailure::End).map(|reason| limit_note(reason, None));
		cx.go(&mut doc, Cause::PermanentFailure, note).await?;
	} else if let Some(reason) = over {
		boxed(|| cx.stop(&mut doc, Cause::LimitReached, reason, None)).await?;
	} else {
		cx.again(&mut doc, Cause::RetryableFailure, true, None).await?;
	}
	cx.item_reply(200, &who, &doc.item.id).await
}
