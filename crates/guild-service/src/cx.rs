//! One request or one background step, inside one transaction.

use std::{
	collections::{BTreeMap, BTreeSet},
	time::Instant,
};

use axum::{body::Bytes, http::HeaderMap};
use guild_contract::{
	ask::StopReason,
	common::*,
	error::{Conflict, ErrorCode},
	event::*,
	ids::*,
	inbox::{AgentMove, OwnerChange},
	operation::{Access, Operation},
	org::*,
	request,
	runtime::*,
	work::{Recipient, SendGuidance},
};
use nyxid_client::AgentKey;
use serde::{Serialize, de::DeserializeOwned};

use crate::{
	app::Shared,
	auth::{Called, Caller, Named, Profile},
	background::elsewhere,
	boxed::boxed,
	docs::*,
	due::Timed,
	events::about,
	fault::{Fault, not_found, refuse},
	gate::Entry,
	kept_out::closed_to,
	memberships::{self, Check, Held, Missing, Source, can_work, highest, role_here},
	meters::MeterDoc,
	store::{Doc, Key, Part, Query, Tx},
	streams::Opening,
	vault::{new_id, sha256},
};

pub const PAGE: usize = 50;
/// A list looks at no more documents than this in one call, so that a caller who may see few of them does
/// not make it read a whole workspace. It is more than the longest page.
const SCAN: usize = 250;
const SCAN_BATCH: usize = 50;
/// Nor does it read on after so much. A replica answers many callers at once, and each answer stays in its memory
/// until it is sent.
pub const ENOUGH_BYTES: usize = 2 << 20;

/// The caller, as one workspace sees it.
#[derive(Clone)]
pub enum Who {
	Member(Member),
	Agent(Box<Agent>, Box<Connection>),
	Runtime(Box<Connection>),
}

pub(crate) enum ActingAs {
	Runtime(RuntimeId),
	Agent(AgentId),
}

/// An older version stored a workspace of an organization without the field. That means `invite_only`.
fn complete(mut doc: WorkspaceDoc) -> WorkspaceDoc {
	if matches!(doc.workspace.owner, Owner::Organization(_)) {
		doc.workspace.organization_access.get_or_insert(OrganizationAccess::InviteOnly);
	}
	doc
}

impl Who {
	pub fn actor(&self) -> Actor {
		match self {
			Self::Member(member) => Actor::Member(member.id.clone()),
			Self::Agent(agent, _) => Actor::Agent(agent.id.clone()),
			Self::Runtime(connection) => Actor::Runtime(connection.runtime_id.clone()),
		}
	}

	pub fn party(&self) -> Option<Party> {
		match self {
			Self::Member(member) => Some(Party::Member(member.id.clone())),
			Self::Agent(agent, _) => Some(Party::Agent(agent.id.clone())),
			Self::Runtime(_) => None,
		}
	}

	pub fn connection(&self) -> Option<&Connection> {
		match self {
			Self::Member(_) => None,
			Self::Agent(_, connection) | Self::Runtime(connection) => Some(connection),
		}
	}

	/// Whether the caller may read who and what is in the workspace. A runtime needs it to do work or to follow
	/// all of it, and not to register agents or to create work.
	pub fn reads_directory(&self) -> bool {
		let reads = |scope: &Scope| matches!(scope, Scope::WorkPerform | Scope::WorkspaceRead);
		self.connection().is_none_or(|connection| connection.scopes.iter().any(reads))
	}

	/// Every runtime knows its own agents.
	pub fn may_know(&self, agent: &Agent) -> bool {
		self.reads_directory() || self.connection().is_some_and(|own| own.runtime_id == agent.runtime_id)
	}
}

/// What was asked, before anyone checked it.
pub struct Call {
	pub operation: &'static Operation,
	pub uri: axum::http::Uri,
	pub path: BTreeMap<String, String>,
	pub query: String,
	pub headers: HeaderMap,
	pub body: Bytes,
	pub caller: Caller,
	/// What NyxID calls the caller, if it had to be asked for that alone.
	pub asked_name: std::sync::OnceLock<Option<Named>>,
	pub log_runtime_refusal: std::sync::Once,
	/// The session of the web board that signed the caller in.
	pub session: Option<crate::board::SignedIn>,
	/// Only for the operation that shows it.
	pub profile: Option<Profile>,
	pub received: Instant,
	/// Whether a limit counted it that the operation itself applies.
	pub counted: std::sync::atomic::AtomicBool,
	/// Whether it waits for NyxID at this moment.
	pub asking: std::sync::atomic::AtomicBool,
	pub request_id: String,
	/// In whole milliseconds, like an id.
	pub arrived: jiff::Timestamp,
	pub audit_id: AuditId,
}

impl Call {
	/// Names the caller together with what they act as, without holding either.
	pub fn who(&self) -> String {
		let acting_as = self.headers.get("acting-as").map_or(&b""[..], |value| value.as_bytes());
		let key = self.caller.agent_key.as_ref().map_or("", |key| &key.id);
		let workspace = self.path.get("workspace_id").map_or("", String::as_str);
		sha256(&[workspace.as_bytes(), self.caller.subject.as_bytes(), key.as_bytes(), acting_as])
	}
}

pub struct Cx<'a> {
	pub app: &'a Shared,
	pub call: Option<&'a Call>,
	pub tx: Tx,
	/// After the transaction, because it ends in this order.
	_entry: Entry<'a>,
	pub now: jiff::Timestamp,
	pub actor: Actor,
	workspace: Option<WorkspaceDoc>,
	workspace_changed: bool,
	deleted: bool,
	/// Queued work items whose holds may have changed.
	pub(crate) recheck: BTreeSet<String>,
	/// Workers grouped by the root and order of each contract run.
	pub(crate) contract_workers: BTreeMap<WorkItemId, BTreeMap<WorkItemId, crate::review::StepWorkers>>,
	/// The workers on each tree that queued checks have in common.
	pub(crate) checked_trees: BTreeMap<WorkItemId, BTreeSet<String>>,
	/// How many work items this transaction took away from those who are gone.
	pub(crate) taken_away: usize,
	/// How many heard in this transaction that what they wait for is closed.
	pub(crate) told_waiting: usize,
	pub(crate) waiting_bytes: usize,
	/// The counts of the period that this transaction has read.
	pub(crate) meters: BTreeMap<String, MeterDoc>,
	/// Runs that end with this transaction.
	pub(crate) ended: Vec<String>,
	/// Events that this transaction stores, in their order.
	events: Vec<EventDoc>,
	/// Runtimes whose streams must look at this change.
	pub(crate) told: BTreeSet<String>,
	/// What the audit record names, if it is not what the path names.
	pub(crate) target: Option<String>,
	/// What the audit record names as changed.
	pub(crate) changed_fields: Vec<String>,
	/// What the audit record says about an agent that moved.
	pub(crate) moved: Option<AgentMove>,
	/// Whether NyxID can be asked about someone whom Guild chooses by itself. Whoever sets this runs the transaction
	/// again after a [`Fault::Wish`], and without it if there was no answer.
	pub(crate) asks: bool,
	pub(crate) runtime_app_refused: bool,
	/// What it says about an owner who was named with an erasure.
	pub(crate) owner_change: Option<OwnerChange>,
	/// Why a workspace was stopped, as it says too.
	pub(crate) reason: Option<String>,
}

pub struct Reply {
	pub status: u16,
	pub body: Option<String>,
	/// The run that this reply starts. A repeat must not start it again after it ended.
	pub run_id: Option<(WorkspaceId, RunId)>,
	/// The reply is this stream instead of a body.
	pub stream: Option<Opening>,
}

impl Reply {
	pub fn json(status: u16, body: &impl Serialize) -> Result<Self, Fault> {
		Ok(Self {
			status,
			body: Some(serde_json::to_string(body).map_err(Fault::internal)?),
			run_id: None,
			stream: None,
		})
	}

	pub fn empty() -> Self {
		Self { status: 204, body: None, run_id: None, stream: None }
	}

	pub fn stream(opening: Opening) -> Self {
		Self { status: 200, stream: Some(opening), ..Self::empty() }
	}
}

pub fn takes_no_work(field: &str) -> Fault {
	Fault::field(field, "is an agent that only gives work and takes none")
}

pub fn owner_may_not(field: &str) -> Fault {
	Fault::field(field, "is an agent whose owner may not work here")
}

impl<'a> Cx<'a> {
	pub async fn begin(app: &'a Shared, call: Option<&'a Call>) -> Result<Self, Fault> {
		Self::begin_holding(app, call, &[]).await
	}

	/// The first to commit wins, so small writes on other replicas can win over a large one every time.
	/// Nobody else can write what is `held` until the end.
	pub async fn begin_holding(app: &'a Shared, call: Option<&'a Call>, held: &[Key]) -> Result<Self, Fault> {
		let entry = match call {
			Some(call) => app.gate.enter(call).await?,
			None => None,
		};
		let tx = match held {
			[] => app.store.begin().await?,
			held => app.store.begin_holding(held).await?,
		};
		Ok(Self {
			app,
			call,
			tx,
			_entry: entry,
			now: jiff::Timestamp::now().round(jiff::Unit::Millisecond).map_err(Fault::internal)?,
			actor: Actor::System,
			workspace: None,
			workspace_changed: false,
			deleted: false,
			recheck: BTreeSet::new(),
			contract_workers: BTreeMap::new(),
			checked_trees: BTreeMap::new(),
			taken_away: 0,
			told_waiting: 0,
			waiting_bytes: 0,
			meters: BTreeMap::new(),
			ended: vec![],
			events: vec![],
			told: BTreeSet::new(),
			target: None,
			changed_fields: vec![],
			moved: None,
			asks: false,
			runtime_app_refused: false,
			owner_change: None,
			reason: None,
		})
	}

	pub async fn commit(mut self) -> Result<(), Fault> {
		boxed(|| self.settle_all()).await?;
		if !self.deleted && (self.workspace_changed || self.tx.wrote_together) {
			let ids_at = self.ids_at();
			let workspace = self.change_workspace();
			workspace.writes += 1;
			workspace.last_ids_at = Some(Timestamp(ids_at));
			self.tx.put(self.workspace.as_ref().expect("it was just changed")).await?;
		}
		let wrote = self.tx.wrote();
		if let Some(call) = self.call {
			crate::http::may_start(self.app, call.operation, wrote)?;
		}
		// Whoever has the workspace's share hears of the commit, and looks by itself.
		let here = |(key, at): (&str, i64)| (!elsewhere(self.app, workspace_of(key))).then_some(at);
		let due = Timed::ALL.map(|timed| {
			let (kind, field) = timed.field();
			(timed, self.tx.written(kind, field).filter_map(here).min())
		});
		let app = self.app.clone();
		self.tx
			.commit_then(move |stored| {
				// Also if it failed, since it can be stored although the answer got lost.
				due.into_iter()
					.filter_map(|(timed, at)| Some((timed, at?)))
					.for_each(|(timed, at)| app.due.expect(timed, at));
				if stored {
					app.feeds.stored(self.events);
					if let Some(workspace) = self.workspace.filter(|_| wrote) {
						app.wakes.add(workspace.workspace.id.as_str());
					}
					self.told.iter().for_each(|runtime| app.wakes.add(runtime));
				}
			})
			.await
	}

	pub fn call(&self) -> &'a Call {
		self.call.expect("a handler always has a call")
	}

	pub fn time(&self) -> Timestamp {
		Timestamp(self.now)
	}

	pub fn now_ms(&self) -> i64 {
		self.now.as_millisecond()
	}

	pub fn after(&self, seconds: i64) -> Timestamp {
		self.after_ms(seconds * 1000)
	}

	pub fn after_ms(&self, milliseconds: i64) -> Timestamp {
		Timestamp(self.now + jiff::SignedDuration::from_millis(milliseconds))
	}

	/// Sorts after every id that an earlier change to this workspace gave out.
	pub fn id<I: Id>(&self) -> I {
		new_id(self.ids_at())
	}

	/// Later than the same of every earlier change to this workspace, whichever replica made it.
	pub fn time_in_order(&self) -> Timestamp {
		Timestamp(self.ids_at())
	}

	/// Two changes can fall into one millisecond, and the clock of the replica before this one can be ahead.
	fn ids_at(&self) -> jiff::Timestamp {
		let last = self.workspace.as_ref().and_then(|workspace| workspace.last_ids_at);
		last.map_or(self.now, |last| self.now.max(last.0 + jiff::SignedDuration::from_millis(1)))
	}

	pub fn header(&self, name: &str) -> Option<&'a str> {
		self.call().headers.get(name).and_then(|value| value.to_str().ok())
	}

	pub fn segment(&self, name: &str) -> &'a str {
		self.call().path.get(name).map_or("", |value| value)
	}

	/// An id that is malformed cannot exist.
	pub fn path_id<I: Id>(&self, name: &str) -> Result<I, Fault> {
		I::try_from(self.segment(name).to_owned()).map_err(|_| not_found())
	}

	pub fn body<T: DeserializeOwned + Serialize>(&self) -> Result<T, Fault> {
		self.body_with_fields().map(|(body, _)| body)
	}

	/// Keep the original fields when a patch must distinguish an omitted field from an explicit null.
	pub fn body_with_fields<T: DeserializeOwned + Serialize>(&self) -> Result<(T, serde_json::Value), Fault> {
		let body: &[u8] = &self.call().body;
		let value = serde_json::from_slice(body).map_err(|error| Fault::field("", error.to_string()))?;
		self.app.checks.body(self.call().operation.id, &value)?;
		let parsed = request::parse(body).map_err(|error| match error {
			request::BadBody::Unknown(field) => Fault::field(field, "is not a field of this request"),
			request::BadBody::Null(field) => Fault::field(field, "cannot be null"),
			request::BadBody::Malformed(error) => Fault::field("", error.to_string()),
		})?;
		Ok((parsed, value))
	}

	pub fn query<T: DeserializeOwned + Serialize>(&self) -> Result<T, Fault> {
		let query: T =
			serde_urlencoded::from_str(&self.call().query).map_err(|error| Fault::field("query", error.to_string()))?;
		let mut value = serde_json::to_value(&query).map_err(Fault::internal)?;
		value.as_object_mut().into_iter().for_each(|fields| fields.retain(|_, v| !v.is_null()));
		self.app.checks.query(self.call().operation.id, &value)?;
		Ok(query)
	}

	pub fn has_workspace(&self) -> bool {
		self.workspace.is_some()
	}

	pub fn workspace(&self) -> &WorkspaceDoc {
		self.workspace.as_ref().expect("the workspace is loaded first")
	}

	pub fn workspace_id(&self) -> WorkspaceId {
		self.workspace().workspace.id.clone()
	}

	/// What this transaction is about to write and others write often. Whoever loses with it can take
	/// just these first the next time, and gets in nobody else's way.
	pub fn contested(&self) -> Vec<Key> {
		let Some(workspace) = &self.workspace else { return vec![] };
		let id = &workspace.workspace.id;
		let runs = self.ended.iter().map(|run| (RunDoc::NAME, within(id, run)));
		let own = (self.workspace_changed || self.tx.wrote_together).then(|| (WorkspaceDoc::NAME, id.to_string()));
		own.into_iter().chain(runs).collect()
	}

	pub fn change_workspace(&mut self) -> &mut WorkspaceDoc {
		self.workspace_changed = true;
		self.workspace.as_mut().expect("the workspace is loaded first")
	}

	pub fn new_workspace(&mut self, workspace: Workspace) {
		self.workspace = Some(WorkspaceDoc {
			workspace,
			sequence: 0,
			items: 0,
			writes: 0,
			counted_since: Some(self.time()),
			same_prefix: false,
			owner_since: None,
			owner_agreed: false,
			stopped_ms: 0,
			last_ids_at: None,
		});
		self.workspace_changed = true;
	}

	/// Nobody can enter the workspace from now on, and whoever is changing it has to start again.
	pub fn delete_workspace(&mut self) {
		let id = self.workspace_id();
		self.tx.delete::<WorkspaceDoc>(id.as_str());
		self.workspace = None;
		self.workspace_changed = false;
		self.deleted = true;
	}

	/// This transaction changes documents of a workspace that is gone.
	pub fn has_no_workspace(&mut self) {
		self.deleted = true;
	}

	pub async fn load_workspace(&mut self, id: &str) -> Result<(), Fault> {
		self.workspace = Some(complete(self.tx.get(id).await?.ok_or_else(not_found)?));
		Ok(())
	}

	/// Loads the workspace in the path and finds out who the caller is in it. Someone with no place in
	/// it learns nothing, not even that it exists. While it is stopped, only what the contract allows gets in.
	pub async fn enter(&mut self) -> Result<Who, Fault> {
		let who = self.come_in().await?;
		self.may_go_on()?;
		// Check here so that the same role is needed on a repeat. A worker can still reply to the requester.
		if matches!(&who, Who::Member(member) if member.role < Role::Member) {
			let needs_member = match self.call().operation.access {
				Access::Planner | Access::Addressee => true,
				Access::Messenger => self.body::<SendGuidance>()?.to == Recipient::Worker,
				_ => false,
			};
			if needs_member {
				return Err(refuse(ErrorCode::Forbidden, "This needs the role `member` or higher."));
			}
		}
		Ok(who)
	}

	/// For a caller who reads the directory of the workspace.
	pub async fn look_around(&mut self) -> Result<Who, Fault> {
		let who = self.enter().await?;
		if who.reads_directory() {
			return Ok(who);
		}
		Err(refuse(ErrorCode::Forbidden, "The connection needs the scope `work_perform` or `workspace_read`."))
	}

	pub(crate) fn acting_as(&self) -> Result<Option<ActingAs>, Fault> {
		let Some(value) = self.call().headers.get("acting-as") else { return Ok(None) };
		let invalid = || Fault::field("Acting-As", "is not an agent or runtime id");
		let id = value.to_str().map_err(|_| invalid())?;
		if let Ok(runtime) = RuntimeId::try_from(id.to_owned()) {
			return Ok(Some(ActingAs::Runtime(runtime)));
		}
		let agent = AgentId::try_from(id.to_owned()).map_err(|_| invalid())?;
		Ok(Some(ActingAs::Agent(agent)))
	}

	async fn come_in(&mut self) -> Result<Who, Fault> {
		if let Some(key) = &self.call().caller.agent_key {
			let who = self.by_key(key).await?;
			self.actor = who.actor();
			return Ok(who);
		}
		let acting_as = self.acting_as()?;
		let unnamed =
			acting_as.is_none() && !self.call().caller.person_present && !self.call().path.contains_key("runtime_id");
		let who = match self.load_workspace(self.segment("workspace_id")).await {
			Ok(()) => self.who(acting_as).await,
			Err(fault) => Err(fault),
		};
		let who = who.map_err(|fault| if unnamed { fault.of_unnamed() } else { fault })?;
		self.actor = who.actor();
		Ok(who)
	}

	async fn who(&mut self, acting_as: Option<ActingAs>) -> Result<Who, Fault> {
		let workspace = self.workspace_id();
		let Some(acting_as) = acting_as else {
			let subject = &self.call().caller.subject;
			let member: Option<MemberDoc> = self.tx.get(&within(&workspace, subject)).await?;
			let member = match member {
				Some(doc) => match self.here(&self.workspace().workspace.owner, doc.member.clone())? {
					Some(here) => Some(self.renamed(doc, here).await?),
					None => None,
				},
				None => self.admit(subject).await?,
			};
			return member.map(Who::Member).ok_or_else(not_found);
		};
		match acting_as {
			ActingAs::Runtime(id) => Ok(Who::Runtime(Box::new(self.connection_of_caller(&id).await?))),
			ActingAs::Agent(id) => {
				let agent: AgentDoc = self.tx.get(&within(&workspace, &id)).await?.ok_or_else(not_found)?;
				let connection = self.connection_of_caller(&agent.agent.runtime_id).await?;
				self.may_act(agent, connection).await
			}
		}
	}

	/// The agent that this key stands for here. Every other key learns nothing, not even that the workspace
	/// exists.
	pub async fn by_key(&mut self, key: &AgentKey) -> Result<Who, Fault> {
		let unknown = || refuse(ErrorCode::Unauthenticated, "This key belongs to no agent in this workspace.");
		let workspace: Option<WorkspaceDoc> = self.tx.get(self.segment("workspace_id")).await?;
		self.workspace = Some(complete(workspace.ok_or_else(unknown)?));
		let query = Query::default().is("key", within(&self.workspace_id(), &key.id));
		let agent = self.tx.find::<AgentDoc>(query).await?.into_iter().next().ok_or_else(unknown)?;
		// The agent can have another owner by now.
		if self.owner_subject(&agent.agent.owner).await?.as_deref() != Some(key.owner.as_str()) {
			self.app.key_uses.signed_in(&agent, &key.id, Some(KeyRefusal::OtherOwner), self.now_ms());
			return Err(unknown());
		}
		self.app.key_uses.signed_in(&agent, &key.id, None, self.now_ms());
		if self.header("acting-as").is_some_and(|id| id != agent.agent.id.as_str()) {
			return Err(refuse(ErrorCode::Forbidden, "This key can only act as its own agent."));
		}
		let connection = match ConnectionDoc::of(&self.workspace_id(), &agent.agent) {
			Some(own) => own.connection,
			None => {
				let runtime: Option<RuntimeDoc> = self.tx.get(agent.agent.runtime_id.as_str()).await?;
				let runtime = runtime.map(|doc| doc.runtime).filter(|runtime| runtime.state == Lifecycle::Active);
				self.connection_of(&runtime.ok_or_else(unknown)?).await?
			}
		};
		// Each open stream comes by here too, every few seconds.
		self.app.key_uses.note(within(&self.workspace_id(), &agent.agent.id), self.now_ms());
		self.may_act(agent, connection).await
	}

	pub async fn effective_owner(&mut self, owner: AgentOwner) -> Result<AgentOwner, Fault> {
		if owner == AgentOwner::Workspace
			&& let Owner::Person(subject) = &self.workspace().workspace.owner
		{
			let key = within(&self.workspace_id(), subject);
			if let Some(doc) = self.tx.get::<MemberDoc>(&key).await? {
				return Ok(AgentOwner::Member(doc.member.id));
			}
		}
		Ok(owner)
	}

	/// The subject in NyxID that answers for the agent.
	pub async fn owner_subject(&mut self, owner: &AgentOwner) -> Result<Option<String>, Fault> {
		Ok(match owner {
			AgentOwner::Member(id) => self.member(id).await?.map(|owner| owner.subject),
			AgentOwner::Workspace => Some(match &self.workspace().workspace.owner {
				Owner::Person(id) | Owner::Organization(id) => id.clone(),
			}),
		})
	}

	async fn may_act(&mut self, agent: AgentDoc, connection: Connection) -> Result<Who, Fault> {
		// A run of an archived agent has ended, and its worker hears that from the check of the run.
		if agent.agent.state == AgentState::Archived && self.call().operation.access != Access::Holder {
			self.acting(&agent.agent).await?;
			let why = if agent.agent.removed.is_some() {
				"A person removed this agent. A workspace owner or admin can restore it."
			} else {
				"The agent is archived. `putAgent` makes it active again."
			};
			return Err(refuse(ErrorCode::Forbidden, why));
		}
		// The same with the runs of an agent whose owner got a lower role.
		if self.call().operation.access != Access::Holder && !self.idle(&[&agent.agent]).await?.is_empty() {
			self.acting(&agent.agent).await?;
			return Err(refuse(ErrorCode::Forbidden, "The agent's owner may not work here, by their role."));
		}
		if !connection.scopes.contains(&Scope::WorkPerform) {
			return Err(refuse(ErrorCode::Forbidden, "The connection has no `work_perform` scope."));
		}
		if !self.without_access(std::slice::from_ref(&agent)).await?.is_empty() {
			let why = "The agent's owner may not work here, by their role in the organization.";
			return Err(refuse(ErrorCode::Forbidden, why));
		}
		Ok(self.as_agent(agent.agent, connection))
	}

	/// The coordinator reads all of the workspace.
	pub fn as_agent(&self, agent: Agent, mut connection: Connection) -> Who {
		let scopes = &mut connection.scopes;
		if self.workspace().workspace.coordinator.as_ref() == Some(&agent.id) && !scopes.contains(&Scope::WorkspaceRead)
		{
			scopes.push(Scope::WorkspaceRead);
		}
		Who::Agent(Box::new(agent), Box::new(connection))
	}

	async fn connection_of_caller(&mut self, runtime: &RuntimeId) -> Result<Connection, Fault> {
		let runtime = self.own_runtime(runtime).await?;
		self.connection_of(&runtime).await
	}

	pub async fn connection_of(&mut self, runtime: &Runtime) -> Result<Connection, Fault> {
		// First, because a runtime from outside may not learn that the workspace exists.
		let key = within(&self.workspace_id(), &runtime.id);
		let doc: Option<ConnectionDoc> = self.tx.get(&key).await?;
		let connection = doc.filter(|d| d.connected).map(|d| d.connection).ok_or_else(not_found)?;
		if !self.may_connect(&self.workspace().workspace.owner, runtime)? {
			let why = "The runtime's owner has no access, by their role in the organization.";
			return Err(refuse(ErrorCode::Forbidden, why));
		}
		Ok(connection)
	}

	/// What NyxID says about this person. None if it has no say in a workspace of this owner.
	pub fn standing(&self, owner: &Owner, subject: &str) -> Result<Option<Held>, Fault> {
		let Owner::Organization(id) = owner else { return Ok(None) };
		let Some(memberships) = self.app.identity.memberships() else { return Ok(None) };
		match memberships.source() {
			Source::Never => Ok(None),
			Source::Unread => Err(Missing::Silent.into()),
			Source::Confirmed => {
				let check = Check { organization_id: id.clone(), subject: subject.to_owned() };
				let held = memberships.carried(&check, self.call.and_then(memberships::since));
				held.map(Some).ok_or_else(|| Fault::Membership(BTreeSet::from([check])))
			}
		}
	}

	/// Those of these people whom NyxID still lets in, as it says during this request. The transaction starts
	/// again if NyxID has to be asked, so pass every error on.
	pub fn can_sign_in(&self, people: BTreeSet<String>) -> Result<BTreeSet<String>, Fault> {
		let known = self.app.identity.memberships().and_then(|m| m.people(&people, self.call().received));
		known.ok_or(Fault::People(people))
	}

	/// Asks for all of them together, so that the transaction starts again only once.
	pub fn need<'b>(&self, all: impl IntoIterator<Item = (&'b Owner, &'b str)>) -> Result<(), Fault> {
		let mut missing = BTreeSet::new();
		for (owner, subject) in all {
			match self.standing(owner, subject) {
				Err(Fault::Membership(checks)) => missing.extend(checks),
				other => drop(other?),
			}
		}
		if missing.is_empty() { Ok(()) } else { Err(Fault::Membership(missing)) }
	}

	/// The member with the role that counts now. None if they have no access.
	pub fn here(&self, owner: &Owner, member: Member) -> Result<Option<Member>, Fault> {
		if !member.active {
			return Ok(None);
		}
		let role = role_here(Some(member.role), self.ceiling(owner, &member.subject)?);
		Ok(role.map(|role| Member { role, ..member }))
	}

	/// The member as an answer shows it, with the role that counts now. The database never holds that one.
	pub fn with_effective_role(&self, member: Member) -> Result<Member, Fault> {
		let counts = self.here(&self.workspace().workspace.owner, member.clone())?;
		Ok(Member { effective_role: counts.map(|member| member.role), ..member })
	}

	/// The highest role that this person can have in a workspace of this owner. None is no access.
	fn ceiling(&self, owner: &Owner, subject: &str) -> Result<Option<Role>, Fault> {
		Ok(self.standing(owner, subject)?.map_or(Some(Role::Owner), highest))
	}

	/// The highest role that this person can have in the loaded workspace. None is no access. The transaction
	/// starts again if NyxID has to be asked, so pass every error on. An operation that gives a role belongs
	/// into `memberships::CHANGES_ACCESS`, so that the answer is from that moment.
	pub fn role_ceiling(&self, subject: &str) -> Result<Option<Role>, Fault> {
		self.ceiling(&self.workspace().workspace.owner, subject)
	}

	/// Refuses to give someone a role in the loaded workspace above their ceiling.
	pub fn may_get(&self, subject: &str, role: Role) -> Result<(), Fault> {
		let most = self.role_ceiling(subject)?;
		let most = most.ok_or_else(|| Fault::field("subject", "has no role in the organization"))?;
		if role > most {
			let why = format!("is above `{}`, the most that the role in the organization allows", word(most));
			return Err(Fault::field("/role", why));
		}
		Ok(())
	}

	/// Someone new enters, if the workspace is open to everyone in its organization. They are stored as
	/// `member`, so that a viewer who becomes a member of the organization can work here at once.
	async fn admit(&mut self, subject: &str) -> Result<Option<Member>, Fault> {
		let workspace = self.workspace().workspace.clone();
		if workspace.organization_access != Some(OrganizationAccess::Members) {
			return Ok(None);
		}
		if self.standing(&workspace.owner, subject)?.and_then(highest).is_none() {
			return Ok(None);
		}
		if !closed_to(&mut self.tx, subject, std::iter::once(&workspace.id)).await?.is_empty() {
			return Ok(None);
		}
		self.room_here::<MemberDoc>(StopReason::MembersPerWorkspace).await?;
		let mut doc = MemberDoc::new(workspace.id, self.id(), subject.to_owned(), Role::Member, self.time());
		// Someone who reads was perhaps let in by an answer from the cache.
		let named = match (&self.call().caller.name, self.call().asked_name.get()) {
			(Called::Unread, None) => return Err(Fault::Name),
			(Called::Unread, Some(asked)) => asked.as_ref(),
			_ => self.named(),
		};
		if let Some(named) = named {
			doc.rename(named);
		}
		self.actor = Actor::Member(doc.member.id.clone());
		self.tx.put(&doc).await?;
		crate::org::member_changed(self, &doc.member, &[]).await?;
		self.changed_fields.push("members".into());
		self.here(&workspace.owner, doc.member)
	}

	/// What NyxID calls the caller, if it said so for this request.
	pub fn named(&self) -> Option<&'a Named> {
		match &self.call().caller.name {
			Called::By(named) => Some(named),
			Called::Nothing | Called::Unread => None,
		}
	}

	/// The member as they are here, with the name that NyxID says now.
	async fn renamed(&mut self, mut doc: MemberDoc, here: Member) -> Result<Member, Fault> {
		if self.named().is_some_and(|named| doc.rename(named)) {
			doc.member.revision = crate::org::next(doc.member.revision);
			self.actor = Actor::Member(here.id.clone());
			self.tx.put(&doc).await?;
			crate::org::member_changed(self, &doc.member, &["display_name"]).await?;
		}
		Ok(Member { role: here.role, ..doc.member })
	}

	/// Whether a runtime may be connected. A `private` one needs its owner's access.
	pub fn may_connect(&self, owner: &Owner, runtime: &Runtime) -> Result<bool, Fault> {
		if runtime.visibility != RuntimeVisibility::Private {
			return Ok(true);
		}
		Ok(self.standing(owner, owner_of(runtime)?)?.is_none_or(|held| highest(held).is_some()))
	}

	/// The people whose agents these are, with the role that Guild stores.
	pub async fn owners_of(
		&mut self,
		workspace: &WorkspaceId,
		agents: impl IntoIterator<Item = &Agent>,
	) -> Result<BTreeMap<MemberId, Member>, Fault> {
		let owners = agents.into_iter().filter_map(|agent| match &agent.owner {
			AgentOwner::Member(id) => Some(id.as_str()),
			AgentOwner::Workspace => None,
		});
		self.members_among(workspace, owners.collect()).await
	}

	/// Those of these people who are or were members, with one read for all of them.
	pub async fn members_among(
		&mut self,
		workspace: &WorkspaceId,
		people: BTreeSet<&str>,
	) -> Result<BTreeMap<MemberId, Member>, Fault> {
		let query = match people.first() {
			None => return Ok(BTreeMap::new()),
			Some(one) if people.len() == 1 => Query::default().is("id", *one),
			Some(_) => Query::default().one_of("id", people),
		};
		let found: Vec<MemberDoc> = self.tx.find(query).await?;
		let here = found.into_iter().filter(|doc| doc.workspace_id == *workspace);
		Ok(here.map(|doc| (doc.member.id.clone(), doc.member)).collect())
	}

	/// Those of these agents that do nothing for now, because their owner may not work here. This goes by the role
	/// that Guild stores and asks NyxID nothing.
	pub async fn idle(&mut self, agents: &[&Agent]) -> Result<BTreeSet<AgentId>, Fault> {
		let owners = self.owners_of(&self.workspace_id(), agents.iter().copied()).await?;
		let idle = agents.iter().filter(|agent| match &agent.owner {
			AgentOwner::Member(id) => !can_work(owners.get(id).filter(|m| m.active).map(|m| m.role)),
			AgentOwner::Workspace => false,
		});
		Ok(idle.map(|agent| agent.id.clone()).collect())
	}

	/// Whether Guild can choose this agent for something now, as far as its owner goes.
	pub async fn owner_works(&mut self, agent: &Agent) -> Result<bool, Fault> {
		match &agent.owner {
			AgentOwner::Member(id) => self.works_here(id).await,
			AgentOwner::Workspace => Ok(true),
		}
	}

	/// Whether Guild can choose this person for something now. The role that Guild stores counts alone while NyxID
	/// does not say theirs, so that its silence never looks like a lower role.
	pub async fn works_here(&mut self, id: &MemberId) -> Result<bool, Fault> {
		let member = self.member(id).await?.filter(|member| member.active && can_work(Some(member.role)));
		let Some(member) = member else { return Ok(false) };
		let works = |most| Ok(can_work(role_here(Some(member.role), most)));
		let owner = self.workspace().workspace.owner.clone();
		let checks = match self.ceiling(&owner, &member.subject) {
			Ok(most) => return works(most),
			Err(Fault::Membership(checks)) => checks,
			Err(_) => return Ok(true),
		};
		if let (Some(memberships), Some(check)) = (self.app.identity.memberships(), checks.first())
			&& let Some(held) = memberships.remembered(check).await
		{
			return works(highest(held));
		}
		if self.asks { Err(Fault::Wish(checks)) } else { Ok(true) }
	}

	/// Whoever gives work to an agent, or asks it, hears at once that it takes none, or that its owner may not work
	/// here.
	pub async fn can_be_chosen(&mut self, agent: &Agent, field: &str) -> Result<(), Fault> {
		if !agent.takes_work {
			return Err(takes_no_work(field));
		}
		self.has_able_owner(agent, field).await
	}

	pub async fn has_able_owner(&mut self, agent: &Agent, field: &str) -> Result<(), Fault> {
		match &agent.owner {
			AgentOwner::Member(owner) if !self.able(owner).await? => Err(owner_may_not(field)),
			_ => Ok(()),
		}
	}

	/// The ids of those agents whose owner is not even a `member` by their role in the organization.
	pub async fn without_access(&mut self, agents: &[AgentDoc]) -> Result<BTreeSet<String>, Fault> {
		let Some(first) = agents.first() else { return Ok(BTreeSet::new()) };
		let owner = self.owner_of(&first.workspace_id).await?;
		if self.standing(&owner, "").is_ok_and(|held| held.is_none()) {
			return Ok(BTreeSet::new());
		}
		let owners = self.owners_of(&first.workspace_id, agents.iter().map(|doc| &doc.agent)).await?;
		self.need(owners.values().map(|member| (&owner, member.subject.as_str())))?;
		let mut without = BTreeSet::new();
		for doc in agents {
			if let AgentOwner::Member(id) = &doc.agent.owner
				&& !match owners.get(id) {
					Some(member) => can_work(self.ceiling(&owner, &member.subject)?),
					None => false,
				} {
				without.insert(doc.agent.id.to_string());
			}
		}
		Ok(without)
	}

	/// Whose workspace it is, also in a step that loads none.
	pub async fn owner_of(&mut self, id: &WorkspaceId) -> Result<Owner, Fault> {
		if let Some(loaded) = self.workspace.as_ref().filter(|d| d.workspace.id == *id) {
			return Ok(loaded.workspace.owner.clone());
		}
		let doc: Option<WorkspaceDoc> = self.tx.get(id.as_str()).await?;
		doc.map(|d| d.workspace.owner).ok_or_else(not_found)
	}

	/// A member who can do work, as far as anyone knows at this moment.
	pub async fn able(&mut self, id: &MemberId) -> Result<bool, Fault> {
		let Some(member) = self.member(id).await? else { return Ok(false) };
		Ok(can_work(self.here(&self.workspace().workspace.owner, member)?.map(|member| member.role)))
	}

	/// The caller must be this runtime's principal.
	pub async fn own_runtime(&mut self, id: &RuntimeId) -> Result<Runtime, Fault> {
		let runtime: Option<RuntimeDoc> = self.tx.get(id.as_str()).await?;
		let runtime = runtime.map(|d| d.runtime).filter(|r| r.principal.as_ref() == Some(&self.call().caller.subject));
		let runtime = runtime.filter(|r| r.state == Lifecycle::Active).ok_or_else(not_found)?;
		let call = self.call();
		if let Some(app) = &call.caller.app
			&& !self.app.runtime_apps.contains(app)
		{
			call.log_runtime_refusal.call_once(|| {
				tracing::warn!(
					app,
					operation = call.operation.id,
					request_id = call.request_id,
					"Cannot act as a runtime because the app is missing from GUILD_NYXID_RUNTIME_APPS"
				);
			});
			if let Some(workspace) = &self.workspace {
				let key = within(&workspace.workspace.id, id);
				let connection: Option<ConnectionDoc> = self.tx.get(&key).await?;
				if !connection.is_some_and(|doc| doc.connected) {
					return Err(not_found());
				}
			}
			self.runtime_app_refused = true;
			return Err(refuse(ErrorCode::Forbidden, "This app may not act as a runtime."));
		}
		Ok(runtime)
	}

	pub async fn member(&mut self, id: &MemberId) -> Result<Option<Member>, Fault> {
		let workspace = self.workspace_id();
		let found: Vec<MemberDoc> = self.tx.find(Query::default().is("id", id.as_str())).await?;
		Ok(found.into_iter().find(|d| d.workspace_id == workspace).map(|d| d.member))
	}

	/// Gives the event the next place in the workspace's order.
	pub async fn emit(
		&mut self,
		subject: &str,
		visible_to: BTreeSet<String>,
		body: EventBody,
	) -> Result<Sequence, Fault> {
		self.emit_with(subject, visible_to, None, body).await
	}

	/// Stores an event that names a place to one runtime only.
	pub async fn emit_with(
		&mut self,
		subject: &str,
		visible_to: BTreeSet<String>,
		place: Option<Place>,
		body: EventBody,
	) -> Result<Sequence, Fault> {
		self.tell_people(&body).await?;
		let doc = self.change_workspace();
		doc.sequence += 1;
		let workspaceid = doc.workspace.id.clone();
		let sequence = Sequence::new(doc.sequence).ok_or_else(|| Fault::Internal("the event order ran out".into()))?;
		let kind = body.name();
		let (actortype, actorid) = match &self.actor {
			Actor::Agent(id) => (ActorType::Agent, Some(id.to_string())),
			Actor::Member(id) => (ActorType::Member, Some(id.to_string())),
			Actor::Runtime(id) => (ActorType::Runtime, Some(id.to_string())),
			Actor::Trigger(id) => (ActorType::Trigger, Some(id.to_string())),
			Actor::System => (ActorType::System, None),
			Actor::Unknown => (ActorType::Unknown, None),
		};
		let event = Event {
			specversion: SpecVersion::V1,
			id: self.id(),
			source: format!("/v1/workspaces/{workspaceid}"),
			subject: subject.to_owned(),
			time: self.time(),
			datacontenttype: JsonMediaType::Json,
			dataschema: format!("{SCHEMA_BASE}/{kind}.json"),
			workspaceid,
			sequence,
			actortype,
			actorid,
			traceparent: self.call.and_then(|c| c.headers.get("traceparent")?.to_str().ok().map(str::to_owned)),
			body,
		};
		let about = Some(boxed(|| about(&mut self.tx, &event)).await?);
		let actor_needs_directory = event.actortype == ActorType::Member
			&& self.call.is_some_and(|call| matches!(call.operation.id, "archiveAgent" | "putAgent" | "restoreAgent"))
			&& self.changed_fields.iter().any(|field| field == "removed");
		let doc = EventDoc { event, actor_needs_directory, visible_to, place, about };
		self.tx.put(&doc).await?;
		self.events.push(doc);
		Ok(sequence)
	}

	/// Refuses a change to something that the caller has not seen in its newest state.
	pub fn if_match(&self, now: Revision) -> Result<(), Fault> {
		let sent = self.header("if-match");
		let sent = sent.ok_or_else(|| refuse(ErrorCode::PreconditionRequired, "`If-Match` is required."))?;
		let revision = sent.strip_prefix('"').and_then(|s| s.strip_suffix('"')).and_then(|s| s.parse().ok());
		match revision.map(Revision) {
			None => Err(Fault::field("If-Match", "is a revision in double quotes")),
			Some(sent) => same_revision(sent, now),
		}
	}

	/// Reads one page of documents. `keep` drops what the caller may not see.
	pub async fn page<D: crate::store::Doc, T: Serialize>(
		&mut self,
		query: Query,
		limit: Option<u32>,
		cursor: Option<String>,
		mut keep: impl FnMut(D) -> Option<T>,
	) -> Result<Reply, Fault> {
		let mut pages = Pages::new(query, limit, cursor)?;
		while let Some(doc) = pages.next(self).await? {
			keep(doc).into_iter().for_each(|item| pages.add(item));
		}
		pages.reply(self)
	}
}

/// What somebody looks for. Capital letters make no difference.
pub struct Words(pub Vec<String>);

impl Words {
	pub fn of(q: Option<&str>) -> Self {
		Self(q.into_iter().flat_map(str::split_whitespace).map(str::to_lowercase).collect())
	}

	/// Whether the text has all of them, also as a part of longer words.
	pub fn are_in(&self, text: &str) -> bool {
		let text = if self.0.is_empty() { String::new() } else { text.to_lowercase() };
		self.0.iter().all(|word| text.contains(word))
	}
}

/// One page of a list. Take each document with `next` and `add` what the caller may see.
pub struct Pages<D, T> {
	query: Query,
	limit: usize,
	/// How many documents `next` gave.
	looked: usize,
	/// How much was read for them.
	bytes: usize,
	/// It ends the page after so many documents, or after so much.
	most: usize,
	enough: usize,
	/// After the first read, it reads so many at once.
	batch: usize,
	read: std::vec::IntoIter<D>,
	/// Another read may find more.
	more: bool,
	/// The keys of the document that `next` gave last, and of the one before.
	last: Option<String>,
	before: Option<String>,
	pub items: Vec<T>,
	next_cursor: Option<String>,
}

impl<D: crate::store::Doc, T: Serialize> Pages<D, T> {
	pub fn new(query: Query, limit: Option<u32>, cursor: Option<String>) -> Result<Self, Fault> {
		Ok(Self {
			query,
			limit: limit.map_or(PAGE, |n| n as usize),
			looked: 0,
			bytes: 0,
			most: SCAN,
			enough: ENOUGH_BYTES,
			batch: SCAN_BATCH,
			read: vec![].into_iter(),
			more: true,
			last: cursor.map(|c| open_cursor(&c)).transpose()?,
			before: None,
			items: vec![],
			next_cursor: None,
		})
	}

	/// The first page has this document first, and what comes after it.
	pub fn begin_with(&mut self, doc: D) {
		if self.last.is_none() {
			self.read = vec![doc].into_iter();
		}
	}

	/// For a page that shows only a few of many. It looks at up to `most`, or `enough` bytes, and reads `batch` at once.
	pub fn look_through(&mut self, most: usize, enough: usize, batch: usize) {
		(self.most, self.enough, self.batch) = (most, enough, batch);
	}

	pub async fn next(&mut self, cx: &mut Cx<'_>) -> Result<Option<D>, Fault> {
		if self.next_cursor.is_some() {
			return Ok(None);
		}
		if self.read.len() == 0 && self.more && self.bytes < self.enough {
			// The first may be the one that the page begins with.
			let most = if self.looked <= 1 { self.limit + 1 } else { self.batch };
			let query = self.query.clone().after(self.last.clone()).limit(most);
			let Part { mut docs, bytes, next } = cx.tx.find_part(query, self.enough - self.bytes).await?;
			(self.bytes, self.more) = (self.bytes + bytes, next.is_some());
			if self.query.newest {
				docs.reverse();
			}
			self.read = docs.into_iter();
		}
		let looked = self.looked >= self.most && self.read.len() > 0;
		if looked || (self.read.len() == 0 && self.more) {
			self.next_cursor = self.last.as_deref().map(seal_cursor);
			return Ok(None);
		}
		let doc = self.read.next();
		if let Some(doc) = &doc {
			self.looked += 1;
			self.before = self.last.replace(doc.key());
		}
		Ok(doc)
	}

	/// What was read already, and `next` gives after this.
	pub fn ahead(&self) -> &[D] {
		self.read.as_slice()
	}

	pub fn add(&mut self, item: T) {
		if self.items.len() == self.limit {
			self.next_cursor = self.before.as_deref().map(seal_cursor);
		} else {
			self.items.push(item);
		}
	}

	pub fn reply(self, cx: &Cx<'_>) -> Result<Reply, Fault> {
		let as_of = cx.workspace.as_ref().and_then(|w| Sequence::new(w.sequence));
		Reply::json(200, &Page { items: self.items, next_cursor: self.next_cursor, as_of })
	}
}

/// Refuses what was meant for an earlier state.
pub fn same_revision(sent: Revision, now: Revision) -> Result<(), Fault> {
	if sent == now {
		return Ok(());
	}
	let changed = refuse(ErrorCode::RevisionMismatch, "It changed since you read it.");
	Err(changed.conflict(Conflict { revision: Some(now), ..Default::default() }))
}

pub fn seal_cursor(key: &str) -> String {
	use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
	URL_SAFE_NO_PAD.encode(key)
}

pub fn open_cursor(cursor: &str) -> Result<String, Fault> {
	use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
	let bytes = URL_SAFE_NO_PAD.decode(cursor).ok();
	bytes.and_then(|b| String::from_utf8(b).ok()).ok_or_else(|| Fault::field("cursor", "is not a cursor from a list"))
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use super::*;
	use crate::{
		app::{App, PushPolicy},
		auth::Identity,
		keys::Keys,
		store::Store,
		vault::random,
	};

	/// Makes something in the workspace on a replica whose clock is this much off.
	async fn make(app: &Shared, workspace: &str, off_ms: i64) -> CommentId {
		let mut cx = Cx::begin(app, None).await.unwrap();
		cx.now += jiff::SignedDuration::from_millis(off_ms);
		cx.load_workspace(workspace).await.unwrap();
		cx.change_workspace();
		let id = cx.id();
		cx.commit().await.unwrap();
		id
	}

	async fn with_workspace() -> (Shared, WorkspaceId) {
		let keys = Keys::local(&random(), false, Arc::default());
		let app = Arc::new(App::new(Store::memory(), Identity::Nobody, keys, PushPolicy::Local));
		let mut cx = Cx::begin(&app, None).await.unwrap();
		let (id, member): (WorkspaceId, MemberId) = (cx.id(), cx.id());
		let workspace = serde_json::json!({
			"id": id, "revision": 1, "owner": { "type": "person", "id": "alice" }, "name": "Clocks",
			"key_prefix": "CLK", "state": "active", "escalation_contact": member, "spend_unit": "usd", "limits": {},
			"created_at": cx.time(), "updated_at": cx.time(),
		});
		cx.new_workspace(serde_json::from_value(workspace).unwrap());
		cx.commit().await.unwrap();
		(app, id)
	}

	#[tokio::test]
	async fn ids_sort_in_the_order_of_the_changes() {
		let (app, id) = with_workspace().await;
		let mut ids = vec![];
		for off_ms in [0, 0, 0, 2_000, 0, -2_000, 1_000, 0] {
			ids.push(make(&app, id.as_str(), off_ms).await);
		}
		assert!(ids.is_sorted(), "{ids:?}");
	}

	#[tokio::test]
	async fn a_commit_brings_the_next_look_forward() {
		let (app, workspace_id) = with_workspace().await;
		let mut cx = Cx::begin(&app, None).await.unwrap();
		let now = cx.now_ms();
		let looks = || [Timed::Queue, Timed::Lease].map(|timed| app.due.take(timed, now));
		assert_eq!(looks(), [true, true], "nobody has looked yet");
		assert_eq!(looks(), [false, false]);
		cx.load_workspace(workspace_id.as_str()).await.unwrap();
		let of = "somebody".to_owned();
		cx.tx.put(&crate::queues::QueueDoc { workspace_id, of, after: None, gone: None }).await.unwrap();
		cx.commit().await.unwrap();
		assert_eq!(looks(), [true, false], "a queue waits, and no lease");
	}
}
