//! Who may see which event, and the operations that read events or move a position.

use std::collections::BTreeSet;

use guild_contract::{
	common::Sequence,
	error::ErrorCode,
	event::{Event, EventBody, EventSlice, EventsGone},
	ids::*,
	operation::EventQuery,
	runtime::*,
};

use crate::{
	cx::{Cx, Reply, Who},
	docs::*,
	fault::{Fault, not_found, refuse},
	store::Query,
	streams::Opening,
};

const DEFAULT_SLICE: usize = 50;
const READ_AT_ONCE: usize = 200;
/// How many events one request looks at. A caller who may see few of them continues from `through`.
const LOOKED_AT: usize = 1000;

/// What someone may see of a workspace's events.
pub enum Sight {
	Everything,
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
			Self::Everything => BTreeSet::new(),
			Self::Runtime { withheld, .. } => withheld.clone(),
		}
	}

	/// Hides an event that the caller may not see, and other runtimes' agents in an offer.
	pub fn of(&self, doc: &EventDoc) -> Option<Event> {
		let Self::Runtime { id, own, scopes, .. } = self else { return Some(doc.event.clone()) };
		if !scopes.contains(&Scope::WorkspaceRead) && doc.visible_to.is_disjoint(own) {
			return None;
		}
		let mut event = doc.event.clone();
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

/// Where the event names the creator's place. A message names it only when it is put to the creator.
fn creator_ref<'a>(body: &'a mut EventBody, creator: &AgentId) -> Option<&'a mut Option<String>> {
	use EventBody as B;
	match body {
		B::WorkItemCreated(e) | B::WorkItemOverdue(e) => Some(&mut e.work_item.creator_ref),
		B::WorkItemUpdated(e) => Some(&mut e.work_item.creator_ref),
		B::WorkItemOffered(e) => Some(&mut e.work_item.creator_ref),
		B::WorkItemMoved(e) => Some(&mut e.work_item.creator_ref),
		B::WorkItemBlockersChanged(e) => Some(&mut e.work_item.creator_ref),
		B::GuidanceSent(e) | B::GuidanceTaken(e) if e.to.as_ref() == Some(creator) => Some(&mut e.creator_ref),
		_ => None,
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

pub fn is_about(body: &EventBody, item: &WorkItemId) -> bool {
	use EventBody as B;
	let id = match body {
		B::WorkItemCreated(e) | B::WorkItemOverdue(e) => &e.work_item.id,
		B::WorkItemUpdated(e) => &e.work_item.id,
		B::WorkItemOffered(e) => &e.work_item.id,
		B::WorkItemMoved(e) => &e.work_item.id,
		B::WorkItemBlockersChanged(e) => &e.work_item.id,
		B::RunProgressedEvent(e) => &e.work_item_id,
		B::AskCreated(e) | B::AskAnswered(e) | B::AskCanceled(e) | B::AskEscalated(e) => {
			return e.work_item_id.as_ref() == Some(item);
		}
		B::GuidanceSent(e) | B::GuidanceTaken(e) => &e.work_item_id,
		B::CommentCreated(e) => &e.work_item_id,
		B::ArtifactCreated(e) => &e.work_item_id,
		B::TriggerFiredEvent(e) => return e.work_item_id.as_ref() == Some(item),
		B::LimitReached(e) => return e.root_id.as_ref() == Some(item),
		B::WorkspaceCreated(_)
		| B::WorkspaceUpdated(_)
		| B::DepartmentCreated(_)
		| B::DepartmentUpdated(_)
		| B::ProjectCreated(_)
		| B::ProjectUpdated(_)
		| B::MemberUpdated(_)
		| B::AgentUpdated(_)
		| B::ConnectionUpdated(_)
		| B::TriggerUpdated(_) => return false,
	};
	id == item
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
			Who::Member(_) => Ok(Sight::Everything),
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

	pub async fn kept(&mut self) -> Result<KeptDoc, Fault> {
		let workspace_id = self.workspace_id();
		let kept: Option<KeptDoc> = self.tx.get(workspace_id.as_str()).await?;
		let new = || KeptDoc { workspace_id, gone: Sequence::default(), held_by: BTreeSet::new(), writes: 0 };
		Ok(kept.unwrap_or_else(new))
	}

	/// Refuses to go on from a position after which events were deleted. An answer without them would look
	/// as if nothing had happened.
	pub async fn not_gone(&mut self, after: Sequence) -> Result<(), Fault> {
		let oldest = self.kept().await?.gone;
		if after >= oldest {
			return Ok(());
		}
		let newest = Sequence::new(self.workspace().sequence).unwrap_or_default();
		Err(events_gone().current(EventsGone { oldest, newest }))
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

pub async fn list_events(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: EventQuery = cx.query()?;
	if let Some(item) = &query.work_item_id {
		cx.seen(&who, item, "work_item_id").await?;
	}
	if let Some(after) = query.after {
		cx.not_gone(after).await?;
	}
	let sight = cx.sight(&who).await?;
	let workspace = cx.workspace_id();
	let limit = query.limit.map_or(DEFAULT_SLICE, |n| n as usize);
	let mut slice = EventSlice { items: vec![], through: query.after.unwrap_or_default(), more: true };
	'looked: for _ in 0..LOOKED_AT / READ_AT_ONCE {
		let after = Some(within(&workspace, String::from(slice.through)));
		let events = Query::default().is("workspace", workspace.as_str()).after(after).limit(READ_AT_ONCE);
		let events: Vec<EventDoc> = cx.tx.find(events).await?;
		for doc in &events {
			if slice.items.len() == limit {
				break 'looked;
			}
			slice.through = doc.event.sequence;
			let wanted = query.work_item_id.as_ref().is_none_or(|item| is_about(&doc.event.body, item));
			slice.items.extend(sight.of(doc).filter(|_| wanted));
		}
		if events.len() < READ_AT_ONCE {
			slice.more = false;
			break;
		}
	}
	Reply::json(200, &slice)
}

pub async fn stream_events(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: EventQuery = cx.query()?;
	if let Some(item) = &query.work_item_id {
		cx.seen(&who, item, "work_item_id").await?;
	}
	let newest = cx.workspace().sequence;
	let resumed = cx.header("last-event-id").map(|id| Sequence::try_from(id.to_owned()));
	let resumed = resumed.transpose().map_err(|_| Fault::field("Last-Event-ID", "is not the id of an event here"))?;
	let after = match (resumed, query.after) {
		(Some(id), _) => cx.position("Last-Event-ID", id, newest)?,
		(None, Some(after)) => cx.position("after", after, newest)?,
		(None, None) => Sequence::new(newest).unwrap_or_default(),
	};
	cx.not_gone(after).await?;
	Ok(Reply::stream(Opening::Workspace { id: cx.workspace_id(), after: after.get(), item: query.work_item_id }))
}

pub async fn stream_runtime_events(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let runtime_id = cx.streaming_runtime().await?;
	let stream_id: StreamId = cx.id();
	cx.tx.put(&StreamDoc { runtime_id: runtime_id.clone(), open: Some(stream_id.clone()) }).await?;
	cx.told.insert(runtime_id.to_string());
	Ok(Reply::stream(Opening::Runtime { id: runtime_id, stream_id }))
}

pub async fn acknowledge_events(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let runtime_id = cx.streaming_runtime().await?;
	let wanted: Acknowledge = cx.body()?;
	let stream: Option<StreamDoc> = cx.tx.get(runtime_id.as_str()).await?;
	if stream.and_then(|d| d.open) != Some(wanted.stream_id) {
		return Err(refuse(ErrorCode::InvalidState, "This stream is closed. Open a new one."));
	}
	let doc: Option<ConnectionDoc> = cx.tx.get(&within(&wanted.workspace_id, &runtime_id)).await?;
	let mut doc = doc.filter(|d| d.connected || d.closing.is_some()).ok_or_else(not_found)?;
	let workspace: Option<WorkspaceDoc> = cx.tx.get(wanted.workspace_id.as_str()).await?;
	let through = cx.position("/through", wanted.through, workspace.map_or(0, |d| d.sequence))?;
	if through > doc.connection.acknowledged {
		doc.connection.acknowledged = through;
		doc.connection.last_acknowledged_at = Some(cx.time());
		doc.connection.last_seen_at = Some(cx.time());
		doc.closing = doc.closing.filter(|last| *last > through);
		cx.tx.put(&doc).await?;
	}
	Reply::json(200, &doc.connection)
}
