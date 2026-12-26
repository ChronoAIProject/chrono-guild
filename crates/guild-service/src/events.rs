//! Who may see which event, and the operations that read events or move a position.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{
	common::*,
	error::{Conflict, ErrorCode},
	event::*,
	ids::*,
	operation::{EventOrder, EventQuery},
	runtime::*,
	work::WorkItem,
};

use crate::{
	costs::{Purse, clear},
	cx::{Cx, Reply, Who},
	docs::*,
	fault::{Fault, not_found, refuse},
	store::{Doc, Query, Tx},
	streams::Opening,
	views::reads_all,
};

const DEFAULT_SLICE: usize = 50;
const READ_AT_ONCE: usize = 200;
/// How many events one request looks at. A caller who may see few of them continues from `through`.
const LOOKED_AT: usize = 1000;

/// What someone may see of a workspace's events.
pub enum Sight {
	/// But the spend only of these.
	Everything(Purse),
	/// The ids of the runtime and the agents that the caller speaks for.
	Runtime {
		id: RuntimeId,
		own: BTreeSet<String>,
		scopes: Vec<Scope>,
		/// Agents that it does not speak for now, because their owner has no access. The id of the runtime
		/// itself stands for `workspace_read`.
		withheld: BTreeSet<String>,
	},
}

impl Sight {
	pub fn withheld(&self) -> BTreeSet<String> {
		match self {
			Self::Everything(_) => BTreeSet::new(),
			Self::Runtime { withheld, .. } => withheld.clone(),
		}
	}

	/// Hides an event that the caller may not see, and other runtimes' agents in an offer.
	pub fn of(&self, doc: &EventDoc) -> Option<Event> {
		let Self::Runtime { id, own, scopes, .. } = self else {
			let mut event = with_newer_fields(doc.event.clone());
			if let Self::Everything(purse) = self {
				purse.clear(&mut event);
			}
			return Some(event);
		};
		if !scopes.contains(&Scope::WorkspaceRead) && doc.visible_to.is_disjoint(own) {
			return None;
		}
		let mut event = with_newer_fields(doc.event.clone());
		clear(&mut event, |spender| own.contains(spender));
		if let EventBody::WorkItemOffered(offer) = &mut event.body {
			offer.candidates.retain(|c| own.contains(party_id(c)));
		}
		if let Some(place) = &doc.place
			&& let Some(creator_ref) = creator_ref(&mut event.body, &place.agent_id)
		{
			*creator_ref = place.for_runtime(id, own);
		}
		Some(event)
	}
}

/// An older version stored the event without the fields that it did not have.
fn with_newer_fields(mut event: Event) -> Event {
	if let Some(item) = state_mut(&mut event.body) {
		item.closed = item.status.is_terminal();
	}
	if let EventBody::GuidanceSent(message) | EventBody::GuidanceTaken(message) = &mut event.body {
		message.recipient = message.to.clone().map(Party::Agent);
	}
	event
}

/// Where the event names the creator's place. A message names it only when it is put to the creator.
fn creator_ref<'a>(body: &'a mut EventBody, creator: &AgentId) -> Option<&'a mut Option<String>> {
	use EventBody as B;
	match body {
		B::GuidanceSent(e) | B::GuidanceTaken(e) => (e.to.as_ref() == Some(creator)).then_some(&mut e.creator_ref),
		_ => state_mut(body).map(|item| &mut item.creator_ref),
	}
}

/// Whether the event can change what someone may see.
pub fn changes_rights(body: &EventBody) -> bool {
	matches!(
		body,
		EventBody::WorkspaceUpdated(_)
			| EventBody::MemberUpdated(_)
			| EventBody::AgentUpdated(_)
			| EventBody::ConnectionUpdated(_)
	)
}

fn state(body: &EventBody) -> Option<&WorkState> {
	use EventBody as B;
	match body {
		B::WorkItemCreated(e) | B::WorkItemOverdue(e) | B::WorkItemUnrouted(e) | B::WorkItemUnclaimed(e) => {
			Some(&e.work_item)
		}
		B::WorkItemUpdated(e) => Some(&e.work_item),
		B::WorkItemOffered(e) => Some(&e.work_item),
		B::WorkItemMoved(e) => Some(&e.work_item),
		B::WorkItemBlockersChanged(e) => Some(&e.work_item),
		_ => None,
	}
}

fn state_mut(body: &mut EventBody) -> Option<&mut WorkState> {
	use EventBody as B;
	match body {
		B::WorkItemCreated(e) | B::WorkItemOverdue(e) | B::WorkItemUnrouted(e) | B::WorkItemUnclaimed(e) => {
			Some(&mut e.work_item)
		}
		B::WorkItemUpdated(e) => Some(&mut e.work_item),
		B::WorkItemOffered(e) => Some(&mut e.work_item),
		B::WorkItemMoved(e) => Some(&mut e.work_item),
		B::WorkItemBlockersChanged(e) => Some(&mut e.work_item),
		_ => None,
	}
}

/// The work item that the event is about.
pub fn work_item(body: &EventBody) -> Option<&WorkItemId> {
	use EventBody as B;
	match body {
		B::WorkItemCreated(_)
		| B::WorkItemOverdue(_)
		| B::WorkItemUnrouted(_)
		| B::WorkItemUnclaimed(_)
		| B::WorkItemUpdated(_)
		| B::WorkItemOffered(_)
		| B::WorkItemMoved(_)
		| B::WorkItemBlockersChanged(_) => state(body).map(|item| &item.id),
		B::RunProgressedEvent(e) => Some(&e.work_item_id),
		B::AskCreated(e) | B::AskAnswered(e) | B::AskCanceled(e) | B::AskEscalated(e) => e.work_item_id.as_ref(),
		B::GuidanceSent(e) | B::GuidanceTaken(e) => Some(&e.work_item_id),
		B::CommentCreated(e) => Some(&e.work_item_id),
		B::ArtifactCreated(e) => Some(&e.work_item_id),
		B::TriggerFiredEvent(e) => e.work_item_id.as_ref(),
		B::LimitReached(e) => e.root_id.as_ref(),
		B::WorkspaceCreated(_)
		| B::WorkspaceUpdated(_)
		| B::DepartmentCreated(_)
		| B::DepartmentUpdated(_)
		| B::ProjectCreated(_)
		| B::ProjectUpdated(_)
		| B::MemberUpdated(_)
		| B::AgentUpdated(_)
		| B::ConnectionUpdated(_)
		| B::TriggerUpdated(_) => None,
	}
}

/// The candidates of an offer are left out, because a runtime does not see those of others.
fn agents(event: &Event) -> BTreeSet<AgentId> {
	use EventBody as B;
	let mut agents = BTreeSet::new();
	let mut party = |party: &Party| {
		if let Party::Agent(id) = party {
			agents.insert(id.clone());
		}
	};
	match &event.body {
		B::WorkItemMoved(e) => e.run.iter().for_each(|run| party(&run.holder)),
		B::RunProgressedEvent(e) => party(&e.run.holder),
		B::AskCreated(e) | B::AskAnswered(e) | B::AskCanceled(e) | B::AskEscalated(e) => {
			[Some(&e.to), e.answered_by.as_ref(), e.escalated_from.as_ref()].into_iter().flatten().for_each(party);
			if let Actor::Agent(id) = &e.from {
				agents.insert(id.clone());
			}
		}
		B::GuidanceSent(e) | B::GuidanceTaken(e) => agents.extend(e.to.clone()),
		B::AgentUpdated(e) => drop(agents.insert(e.change.id.clone())),
		_ => {}
	}
	if let Some(Assignee::Agent(id)) = state(&event.body).and_then(|item| item.assignee.as_ref()) {
		agents.insert(id.clone());
	}
	if event.actortype == ActorType::Agent {
		agents.extend(event.actorid.clone().and_then(|id| AgentId::try_from(id).ok()));
	}
	agents
}

pub async fn about(tx: &mut Tx, event: &Event) -> Result<About, Fault> {
	let root = match (state(&event.body), work_item(&event.body)) {
		(Some(item), _) => Some(item.root_id.clone()),
		(None, Some(id)) => {
			let item: Option<ItemDoc> = tx.get(&within(&event.workspaceid, id)).await?;
			item.map(|doc| doc.item.root_id.clone())
		}
		(None, None) => None,
	};
	Ok(About { root, agents: agents(event) })
}

/// Which events a reader wants. All that is set must fit.
#[derive(Default)]
pub struct Filter {
	item: Option<WorkItemId>,
	/// Also the root of `item`, because the store finds an event by its root.
	roots: BTreeSet<WorkItemId>,
	agent: Option<AgentId>,
	kind: Option<String>,
}

impl Filter {
	fn is_set(&self) -> bool {
		!self.roots.is_empty() || self.agent.is_some() || self.kind.is_some()
	}

	/// The search field that leaves the fewest events.
	fn field(&self, workspace: &WorkspaceId) -> (&'static str, String) {
		if let Some(root) = self.roots.first() {
			("root", root.to_string())
		} else if let Some(agent) = &self.agent {
			("agent", agent.to_string())
		} else if let Some(kind) = &self.kind {
			("type", within(workspace, kind))
		} else {
			("workspace", workspace.to_string())
		}
	}

	/// None if only the store can tell, because an older version stored the event.
	pub fn fits_alone(&self, doc: &EventDoc) -> Option<bool> {
		let body = &doc.event.body;
		if self.item.as_ref().is_some_and(|item| work_item(body) != Some(item))
			|| self.kind.as_ref().is_some_and(|kind| body.name() != kind)
		{
			return Some(false);
		}
		if self.roots.is_empty() && self.agent.is_none() {
			return Some(true);
		}
		doc.about.as_ref().map(|about| self.is_of(about))
	}

	pub async fn fits(&self, tx: &mut Tx, doc: &EventDoc) -> Result<bool, Fault> {
		match self.fits_alone(doc) {
			Some(fits) => Ok(fits),
			None => Ok(self.is_of(&about(tx, &doc.event).await?)),
		}
	}

	fn is_of(&self, about: &About) -> bool {
		self.roots.iter().all(|root| about.root.as_ref() == Some(root))
			&& self.agent.as_ref().is_none_or(|agent| about.agents.contains(agent))
	}
}

impl Cx<'_> {
	/// All that a runtime may see, by this connection.
	pub async fn sight_of_runtime(&mut self, connection: &Connection) -> Result<Sight, Fault> {
		let agents = Query::default().is("runtime", within(&connection.workspace_id, &connection.runtime_id));
		let agents: Vec<AgentDoc> = self.tx.find(agents).await?;
		let id = connection.runtime_id.clone();
		let mut withheld = self.without_access(&agents).await?;
		let mut own: BTreeSet<String> = agents.into_iter().map(|d| d.agent.id.to_string()).collect();
		own.retain(|agent| !withheld.contains(agent));
		own.insert(id.to_string());
		let mut scopes = connection.scopes.clone();
		let runtime: Option<RuntimeDoc> = self.tx.get(id.as_str()).await?;
		let owner = self.owner_of(&connection.workspace_id).await?;
		if let Some(RuntimeDoc { runtime, .. }) = runtime
			&& !self.may_connect(&owner, &runtime)?
		{
			scopes.retain(|scope| *scope != Scope::WorkspaceRead);
			withheld.insert(id.to_string());
		}
		Ok(Sight::Runtime { id, own, scopes, withheld })
	}

	pub async fn sight(&mut self, who: &Who) -> Result<Sight, Fault> {
		match who {
			Who::Member(_) => Ok(Sight::Everything(self.purse(who).await?)),
			Who::Agent(agent, connection) => {
				let own = BTreeSet::from([agent.id.to_string()]);
				Ok(Sight::Runtime {
					id: connection.runtime_id.clone(),
					own,
					scopes: connection.scopes.clone(),
					withheld: BTreeSet::new(),
				})
			}
			Who::Runtime(connection) => self.sight_of_runtime(connection).await,
		}
	}

	/// The runtime in the path, if the caller is its principal and it takes its events from a stream.
	async fn streaming_runtime(&mut self) -> Result<RuntimeId, Fault> {
		let id: RuntimeId = self.path_id("runtime_id")?;
		if self.own_runtime(&id).await?.delivery != Delivery::Stream {
			return Err(refuse(ErrorCode::InvalidState, "This runtime does not have `stream` delivery."));
		}
		Ok(id)
	}

	async fn open_stream(&mut self, runtime: &RuntimeId, id: StreamId) -> Result<StreamDoc, Fault> {
		let stream: Option<StreamDoc> = self.tx.get(runtime.as_str()).await?;
		match stream {
			Some(doc) if doc.open.as_ref() == Some(&id) => Ok(doc),
			Some(StreamDoc { open: Some(_), .. }) => {
				Err(refuse(ErrorCode::InvalidState, "A newer stream of this runtime took its place.").is("replaced"))
			}
			_ => Err(refuse(ErrorCode::InvalidState, "This stream is closed. Open a new one.").is("closed")),
		}
	}

	pub async fn kept(&mut self) -> Result<KeptDoc, Fault> {
		let workspace_id = self.workspace_id();
		let kept: Option<KeptDoc> = self.tx.get(workspace_id.as_str()).await?;
		Ok(kept.unwrap_or_else(|| KeptDoc::new(workspace_id)))
	}

	/// Refuses to go on from a position after which events were deleted, or that a restore took away. An answer
	/// without them would look as if nothing had happened.
	pub async fn not_gone(&mut self, after: Sequence) -> Result<(), Fault> {
		let kept = self.kept().await?;
		let oldest = kept.gone;
		let gone = match after {
			_ if after < oldest => events_gone(),
			_ if kept.passed(after) => {
				let why =
					"This position is from a time that a restore of the database took away. Read the state again.";
				refuse(ErrorCode::EventsGone, why)
			}
			_ => return Ok(()),
		};
		let newest = self.newest();
		Err(gone.conflict(Conflict { oldest: Some(oldest), newest: Some(newest), ..Default::default() }))
	}

	fn newest(&self) -> Sequence {
		Sequence::new(self.workspace().sequence).unwrap_or_default()
	}

	/// Nobody can have seen an event that does not exist.
	pub fn position(&self, field: &str, wanted: Sequence, newest: u64) -> Result<Sequence, Fault> {
		let known = wanted.get() <= newest;
		known.then_some(wanted).ok_or_else(|| Fault::field(field, "is later than the newest event"))
	}
}

pub fn events_gone() -> Fault {
	refuse(ErrorCode::EventsGone, "Events after this position were deleted because of their age.")
}

async fn filter(cx: &mut Cx<'_>, who: &Who, query: &EventQuery) -> Result<Filter, Fault> {
	let mut filter = Filter { agent: query.agent_id.clone(), kind: query.kind.clone(), ..Default::default() };
	if let Some(id) = &query.work_item_id {
		filter.roots.insert(cx.seen(who, id, "work_item_id").await?.item.root_id.clone());
		filter.item = Some(id.clone());
	}
	if let Some(id) = &query.root_id {
		if cx.seen(who, id, "root_id").await?.item.root_id != *id {
			return Err(Fault::field("root_id", "is not a root. Its own `root_id` names the root"));
		}
		filter.roots.insert(id.clone());
	}
	Ok(filter)
}

pub async fn list_events(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: EventQuery = cx.query()?;
	let newest = query.order == Some(EventOrder::Newest);
	match (newest, query.after, query.before) {
		(true, Some(_), _) => return Err(Fault::field("after", "does not go with `order=newest`. Use `before`")),
		(false, _, Some(_)) => return Err(Fault::field("before", "needs `order=newest`")),
		(_, Some(after), _) => cx.not_gone(after).await?,
		_ => {}
	}
	let filter = filter(cx, &who, &query).await?;
	let sight = cx.sight(&who).await?;
	let workspace = cx.workspace_id();
	let limit = query.limit.map_or(DEFAULT_SLICE, |n| n as usize);
	// An agent's id says nothing about its workspace.
	let here = format!("{workspace}/");
	let (mut field, mut value) = filter.field(&workspace);
	if filter.is_set() {
		// The store cannot find these by a filter yet, so look at every event until they are brought up to date.
		let old = Query::default().before(INDEX_VERSION, EVENTS_VERSION).starting(here.as_str()).limit(1);
		if !cx.tx.keys(EventDoc::NAME, &old).await?.is_empty() {
			(field, value) = ("workspace", workspace.to_string());
		}
	}
	let mut at = if newest { query.before } else { query.after };
	let mut slice = EventSlice { more: true, ..Default::default() };
	'looked: for _ in 0..LOOKED_AT / READ_AT_ONCE {
		let from = at.map(|at| within(&workspace, String::from(at)));
		let mut events = Query::default().is(field, value.as_str()).starting(here.as_str()).after(from);
		events = events.limit(READ_AT_ONCE);
		events.newest = newest;
		let mut events: Vec<EventDoc> = cx.tx.find(events).await?;
		if newest {
			events.reverse();
		}
		for doc in &events {
			if slice.items.len() == limit {
				break 'looked;
			}
			at = Some(doc.event.sequence);
			if let Some(event) = sight.of(doc)
				&& filter.fits(&mut cx.tx, doc).await?
			{
				slice.items.push(event);
			}
		}
		if events.len() < READ_AT_ONCE {
			slice.more = false;
			// Nothing else fits up to the end, so the next call need not look there again.
			let end = if newest { cx.kept().await?.gone } else { cx.newest() };
			at = Some(at.map_or(end, |at| if newest { at.min(end) } else { at.max(end) }));
			break;
		}
	}
	slice.through = at.unwrap_or_default();
	slice.work_items = named(cx, &who, &slice.items).await?;
	Reply::json(200, &slice)
}

/// The work items that these events are about, if the caller may read them.
async fn named(cx: &mut Cx<'_>, who: &Who, events: &[Event]) -> Result<Vec<EventWorkItem>, Fault> {
	let ids: BTreeSet<&WorkItemId> = events.iter().filter_map(|event| work_item(&event.body)).collect();
	let docs: BTreeMap<String, ItemDoc> = cx.load(ids.iter().map(ToString::to_string)).await?;
	if !reads_all(who) {
		// Whoever holds a parent sees its parts.
		let parents = docs.values().filter_map(|doc| doc.item.parent_id.as_ref().map(ToString::to_string));
		cx.load::<ItemDoc>(parents.collect::<Vec<_>>()).await?;
	}
	let mut named = vec![];
	for doc in docs.into_values() {
		if cx.may_see(who, &doc).await? {
			let WorkItem { id, key, title, root_id, .. } = doc.item.bare();
			named.push(EventWorkItem { id, key, title, root_id });
		}
	}
	Ok(named)
}

pub async fn stream_events(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: EventQuery = cx.query()?;
	for (field, set) in [("order", query.order == Some(EventOrder::Newest)), ("before", query.before.is_some())] {
		if set {
			return Err(Fault::field(field, "is for the list only"));
		}
	}
	let filter = filter(cx, &who, &query).await?;
	let newest = cx.workspace().sequence;
	let resumed = cx.header("last-event-id").map(|id| Sequence::try_from(id.to_owned()));
	let resumed = resumed.transpose().map_err(|_| Fault::field("Last-Event-ID", "is not the id of an event here"))?;
	let after = match (resumed, query.after) {
		(Some(id), _) => cx.position("Last-Event-ID", id, newest)?,
		(None, Some(after)) => cx.position("after", after, newest)?,
		(None, None) => cx.newest(),
	};
	cx.not_gone(after).await?;
	Ok(Reply::stream(Opening::Workspace { id: cx.workspace_id(), after: after.get(), filter }))
}

pub async fn stream_runtime_events(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let runtime_id = cx.streaming_runtime().await?;
	let stream_id: StreamId = cx.id();
	cx.tx.put(&StreamDoc::new(runtime_id.clone(), Some(stream_id.clone()))).await?;
	cx.told.insert(runtime_id.to_string());
	Ok(Reply::stream(Opening::Runtime { id: runtime_id, stream_id }))
}

pub async fn acknowledge_events(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let runtime_id = cx.streaming_runtime().await?;
	let wanted: Acknowledge = cx.body()?;
	cx.open_stream(&runtime_id, wanted.stream_id).await?;
	let doc: Option<ConnectionDoc> = cx.tx.get(&within(&wanted.workspace_id, &runtime_id)).await?;
	let mut doc = doc.filter(|d| d.connected || d.closing.is_some()).ok_or_else(not_found)?;
	let workspace: Option<WorkspaceDoc> = cx.tx.get(wanted.workspace_id.as_str()).await?;
	let through = cx.position("/through", wanted.through, workspace.map_or(0, |d| d.sequence))?;
	if through > doc.connection.acknowledged {
		doc.connection.acknowledged = through;
		// A push from before a change of delivery began at the old position.
		doc.batch = None;
		doc.connection.last_acknowledged_at = Some(cx.time());
		doc.connection.last_seen_at = Some(cx.time());
		doc.closing = doc.closing.filter(|last| *last > through);
		cx.tx.put(&doc).await?;
	}
	Reply::json(200, &doc.connection)
}

/// Takes over the writes that the stream makes for a runtime that does not confirm, and adds none for each minute.
pub async fn confirm_stream(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	/// Much less than the minute between two calls, so that one which comes early still counts.
	const AGAIN: jiff::SignedDuration = jiff::SignedDuration::from_secs(30);
	let runtime_id = cx.streaming_runtime().await?;
	let wanted: ConfirmStream = cx.body()?;
	let mut stream = cx.open_stream(&runtime_id, wanted.stream_id).await?;
	let connections: Vec<ConnectionDoc> = cx.tx.find(Query::default().is("stream", runtime_id.as_str())).await?;
	let now = cx.time();
	let is_due = |last: Option<Timestamp>| last.is_none_or(|at| at.0 + AGAIN <= now.0);
	if stream.confirmed_at.is_none() || connections.is_empty() && is_due(stream.confirmed_at) {
		stream.confirmed_at = Some(now);
		cx.tx.put(&stream).await?;
	}
	for mut doc in connections.into_iter().filter(|doc| is_due(doc.connection.last_seen_at)) {
		doc.connection.last_seen_at = Some(now);
		cx.tx.put(&doc).await?;
	}
	Ok(Reply::empty())
}
