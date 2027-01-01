use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use crate::{common::*, ids::*, org::Lifecycle, values::EXPECTED_VALUES};

/// How a runtime learns about work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Delivery {
	/// Guild posts signed batches of events to this URL.
	Push {
		/// HTTPS on port 443 or 8443, resolving only to public addresses. Only the runtime's owner and
		/// principal see all of it. Others see the scheme, host and port.
		#[schemars(length(min = 1, max = 2048), extend("format" = "uri"))]
		url: String,
		/// Most events in one batch.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[schemars(range(min = 1, max = 100), extend("default" = 100))]
		max_batch: Option<u32>,
	},
	/// The runtime holds an event stream open. For machines with no public address.
	Stream,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeVisibility {
	/// Its owner, its principal and the workspaces it is connected to can see it. An admin can connect it
	/// by its id if its owner is an active member of the workspace.
	Private,
	/// Any workspace admin can connect it. Only a platform administrator can set this.
	Public,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// A product or machine that runs agents, such as a hosted agent service or a laptop.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Runtime {
	pub id: RuntimeId,
	pub revision: Revision,
	/// The lasting id that a product of its owner gave it. Unique among the runtimes of the owner, archived ones
	/// too, and it never changes. Absent if it has none, and for a caller who is neither the owner nor `principal`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub external_id: Option<String>,
	pub name: String,
	/// The NyxID subject that created it and may change it. Can be absent for a caller who is neither this nor
	/// `principal`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub owner_subject: Option<String>,
	/// The NyxID subject the runtime authenticates as. Can be absent like `owner_subject`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub principal: Option<String>,
	pub visibility: RuntimeVisibility,
	pub delivery: Delivery,
	pub state: Lifecycle,
	pub created_at: Timestamp,
	pub updated_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateRuntime {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	pub name: String,
	/// Defaults to the caller.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 128))]
	pub principal: Option<String>,
	/// `public` is for platform administrators only.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(extend("default" = "private"))]
	pub visibility: Option<RuntimeVisibility>,
	pub delivery: Delivery,
	/// Your own lasting id for it. `listRuntimes` finds it by this, and a second one with the same id is refused.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 200))]
	pub external_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(transform = only_null(""))]
pub struct UpdateRuntime {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	#[schemars(length(min = 1, max = 128))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub principal: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub visibility: Option<RuntimeVisibility>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub delivery: Option<Delivery>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub state: Option<Lifecycle>,
	/// Only for a runtime that has none yet.
	#[schemars(length(min = 1, max = 200))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub external_id: Option<String>,
}

/// A signing secret. Only the request that created it can read it, by repeating the same
/// `Idempotency-Key`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IssuedSecret {
	/// `whsec_` followed by standard base64 of 32 random bytes.
	#[schemars(regex(pattern = r"^whsec_[A-Za-z0-9+/]{43}=$"))]
	pub secret: String,
	/// Until this time the previous secret is also valid.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub previous_expires_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RuntimeAndSecret {
	pub runtime: Runtime,
	/// Present when this request started `push` delivery.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub signing_secret: Option<IssuedSecret>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RotateSecret {
	/// How long the previous secret stays valid too. Zero ends it at once.
	#[schemars(range(min = 0, max = 604_800), extend("default" = 86_400))]
	pub overlap_seconds: Option<u32>,
}

/// What a workspace lets a runtime do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
	/// Register, change and archive its own agents.
	AgentsManage,
	/// Act for its own agents: claim, report, hand off, ask, answer, comment.
	WorkPerform,
	/// Create root work items.
	WorkCreate,
	/// Read what the workspace shows to all its members, and receive the events about it. Today that is every work
	/// item and every event, and a later version can add something that this scope does not show. Without it a
	/// runtime sees the directory of members, departments, projects and agents, and only the work items and asks
	/// that involve its own agents.
	WorkspaceRead,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
	/// Caught up, or sending.
	Healthy,
	/// The last attempt failed. Guild is retrying the same batch.
	Retrying,
	/// Guild stopped after 24 hours of failures and told the workspace admins. Resume to continue.
	Suspended,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// One workspace's permission for one runtime, with its delivery position.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Connection {
	pub workspace_id: WorkspaceId,
	pub runtime_id: RuntimeId,
	pub revision: Revision,
	pub scopes: Vec<Scope>,
	pub delivery_state: DeliveryState,
	/// Everything up to and including this position has been acknowledged.
	pub acknowledged: Sequence,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub last_acknowledged_at: Option<Timestamp>,
	/// When a stream was last seen open, or a push last succeeded.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub last_seen_at: Option<Timestamp>,
	/// The service that reports what runs of this runtime cost. Without it, the runtime does that itself.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub spend_reporter: Option<String>,
	pub created_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = only_null("spend_reporter"))]
pub struct PutConnection {
	#[schemars(length(min = 1, max = 4))]
	pub scopes: Vec<Scope>,
	/// The NyxID subject of a service that this installation accepts spend from. Null for none. Without this
	/// field, it stays as it is. A run keeps the one that it was claimed with.
	#[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 200))]
	pub spend_reporter: Option<Option<String>>,
}

impl PutConnection {
	/// Leaves the service that reports the spend as it is.
	pub fn new(scopes: Vec<Scope>) -> Self {
		Self { scopes, spend_reporter: None }
	}
}

/// Moves the acknowledged position. Moving it back replays events. Moving it forward skips them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeekConnection {
	pub acknowledged: Sequence,
}

/// Acknowledges a stream up to and including a position. An older position changes nothing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Acknowledge {
	/// From the `Stream-Id` header of the stream that delivered the events. Another id is refused.
	pub stream_id: StreamId,
	pub workspace_id: WorkspaceId,
	pub through: Sequence,
}

/// Says that this stream still arrives.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmStream {
	/// From the `Stream-Id` header of the stream. One that is closed is refused.
	pub stream_id: StreamId,
}

/// Who may start an agent, by work or by an ask. It must allow both the work item's `originator` and
/// whoever gives the work. An agent counts as its owner here. A narrower value also takes away work that
/// it does not allow, and ends active runs on it. `listAgents` with `may_start_for` says how it decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentAccess {
	/// Only its owner. For an agent that the workspace owns, the admins.
	Owner,
	/// People in an active department the agent belongs to, and its owner. A person is in a department if they
	/// are a member of it, or if they own an agent in it that is not archived.
	Department,
	/// Every member of the workspace.
	Workspace,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
	Active,
	/// Keeps its work, and what it runs goes on. It gets no offer and no ask until it is active again.
	Paused,
	/// Gets no work. Its open work goes to the leader for routing, or waits for a decision. `putAgent`
	/// can make it active again unless a person removed it.
	Archived,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// Who is answerable for an agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
#[schemars(extend("x-complete" = true))]
pub enum AgentOwner {
	Member(MemberId),
	/// The workspace itself and not one person. Its admins are answerable, and whoever it belongs to pays.
	Workspace,
}

/// Names an agent's owner in the terms a product has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum NewAgentOwner {
	/// The NyxID subject id of an active member.
	Person(#[schemars(length(min = 1, max = 128))] String),
	/// The workspace itself and not one person. Refused for a `private` runtime.
	Workspace,
}

/// A reusable instruction package held elsewhere. Guild passes the reference to the runtime.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SkillRef {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	pub name: String,
	/// Where the skill is, with the same rules as the `uri` of a resource. Leave it out to show only the name.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 2048), extend("format" = "uri"))]
	pub uri: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 100))]
	pub version: Option<String>,
}

/// A person took this agent off the team. A registration cannot undo it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AgentRemoval {
	pub at: Timestamp,
	/// The most recent state the runtime registered. Archived if it withdrew the agent or disconnected.
	pub on_restore: AgentState,
	/// The member who removed it. Only callers who can list members see this.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub by: Option<MemberId>,
}

/// Choose the person's authority even when they are also the runtime's principal.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ArchiveAgentQuery {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub as_person: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Agent {
	pub id: AgentId,
	pub revision: Revision,
	pub runtime_id: RuntimeId,
	/// The runtime's own lasting id for this agent. Unique per workspace and runtime. It names the agent
	/// and never a session, process, container, machine or model.
	pub external_id: String,
	pub name: String,
	pub description: String,
	/// The model that the agent usually works with, if its owner lets others know. It is a label for people.
	/// Nobody may route or decide by it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub model: Option<String>,
	pub owner: AgentOwner,
	pub access: AgentAccess,
	/// Set by the runtime. Always `archived` while `removed` is present.
	pub state: AgentState,
	/// Present until a workspace owner or admin calls `restoreAgent`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub removed: Option<AgentRemoval>,
	/// Set by the agent's owner or a workspace admin. False stops new offers and asks, whatever `state` says.
	pub enabled: bool,
	/// Who switched it off, and why. Absent while `enabled` is true, and if an older version of Guild did it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub switched_off: Option<SwitchedOff>,
	/// True if the agent calls Guild itself with a key of its own, and no runtime runs it. `runtime_id` and
	/// `external_id` then come from its own id, and there is no such runtime. Absent otherwise.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub calls_by_itself: bool,
	/// What an agent with `calls_by_itself` may do here. Absent for every other one, because the connection of its
	/// runtime says it.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub scopes: Vec<Scope>,
	/// Set by the runtime. False if the agent only gives work. Nobody can choose it then, and it gets no work, no
	/// question and no review. It is not off, so it does everything else that an agent can do without a run.
	#[serde(default = "yes")]
	pub takes_work: bool,
	pub max_concurrent_runs: u32,
	pub active_runs: u32,
	/// Words a leader can route by, for example `rust` or `legal-review`.
	pub capabilities: Vec<String>,
	/// Which optional parts of this contract its runtime can do for it. Each entry is a name, and more can come in
	/// v1. `expected_values` means that it returns the values that a work item expects. Without it the agent
	/// returns text only, and gets no work that requires a value.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub supports: Vec<String>,
	pub skills: Vec<SkillRef>,
	/// Where the agent keeps what is its own, such as its memory or profile. Shown only to the agent,
	/// its runtime, its owner and workspace admins.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub resources: Vec<ResourceRef>,
	/// Ids of the NyxID agent keys that sign in as this agent. Never the keys. Shown to the same callers
	/// as `resources`.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub key_ids: Vec<String>,
	/// What Guild knows about each of these keys, for the same callers. One that was tied before `1.0.0-draft.10` is
	/// here from its next call on.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub keys: Vec<KeyStatus>,
	#[serde(default, skip_serializing_if = "Extensions::is_empty")]
	pub extensions: Extensions,
	pub created_at: Timestamp,
	pub updated_at: Timestamp,
	/// When a stream of its runtime was last seen open, or a push to it last succeeded, or when it last came with a
	/// key of its own. Only in `listAgents`, and in `getAgent` with `may_start_for`. Absent if the runtime is not
	/// connected or none of this ever happened. A runtime with `push` delivery gets nothing while nothing happens, so
	/// an old time alone does not mean that it is away.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub last_seen_at: Option<Timestamp>,
	/// Only in `listAgents` and `getAgent` with `may_start_for`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub may_start: Option<MayStart>,
}

impl Agent {
	/// Whether it returns the values that a work item expects.
	pub fn returns_values(&self) -> bool {
		self.supports.iter().any(|name| name == EXPECTED_VALUES)
	}
}

/// Whether a key that is tied to an agent signs in here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct KeyStatus {
	/// NyxID's id of the key, never the key.
	pub id: String,
	pub state: KeyState,
	/// Since when `state` is so.
	pub since: Timestamp,
	/// Only with `refused`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reason: Option<KeyRefusal>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeyState {
	/// Guild let nobody in with it yet. If the agent has called already, NyxID did not accept the key for Guild. Its
	/// answer does not say which key that was, so Guild cannot show it here.
	Unused,
	/// Guild let the agent in with it.
	Works,
	/// It does not sign in any more, or never did. `reason` says why.
	Refused,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeyRefusal {
	/// A call came with it, and it belongs to someone else than the agent. Tie a key of the agent's owner. For an agent
	/// of the workspace, that is whoever owns the workspace.
	OtherOwner,
	/// NyxID said that it has ended, for example because its owner deleted it.
	Ended,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// The work that somebody wants to give to an agent. Either a work item's id, for this work or a new part of it,
/// or `new` for work without a parent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum StartFor {
	New,
	WorkItem(WorkItemId),
}

impl TryFrom<String> for StartFor {
	type Error = String;

	fn try_from(text: String) -> Result<Self, String> {
		if text == "new" {
			return Ok(Self::New);
		}
		text.try_into().map(Self::WorkItem).map_err(|error| format!("{error}, or `new`"))
	}
}

impl From<StartFor> for String {
	fn from(work: StartFor) -> String {
		match work {
			StartFor::New => "new".into(),
			StartFor::WorkItem(id) => id.into(),
		}
	}
}

impl JsonSchema for StartFor {
	fn schema_name() -> Cow<'static, str> {
		"StartFor".into()
	}

	fn json_schema(generator: &mut SchemaGenerator) -> Schema {
		json_schema!({
			"description": "The work that somebody wants to give to an agent. Either a work item's id, for this work or a new part of it, or `new` for work without a parent.",
			"anyOf": [{ "type": "string", "const": "new" }, generator.subschema_for::<WorkItemId>()],
		})
	}
}

/// Agents of one workspace, and for some work also which of them the caller may start.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AgentQuery {
	/// Adds `may_start` to each agent, for this work with the caller as the one who gives it. A work item's id
	/// stands for this work and for a new part of it, and `new` for work without a parent.
	pub may_start_for: Option<StartFor>,
	/// The NyxID subject id of the member that `new` work is for. Required and refused in the same cases as in
	/// `createWorkItem`.
	#[schemars(length(min = 1, max = 128))]
	pub originator_subject: Option<String>,
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
	#[schemars(length(max = 512))]
	pub cursor: Option<String>,
}

/// The part of an `AgentQuery` that fits a single agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct OneAgentQuery {
	/// Adds `may_start` and `last_seen_at`, for this work with the caller as the one who gives it. A work item's id
	/// stands for this work and for a new part of it, and `new` for work without a parent.
	pub may_start_for: Option<StartFor>,
	/// The NyxID subject id of the member that `new` work is for. Required and refused in the same cases as in
	/// `createWorkItem`.
	#[schemars(length(min = 1, max = 128))]
	pub originator_subject: Option<String>,
}

/// Whether the caller may start an agent for some work, as things are now. The assignment itself still decides.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MayStart {
	/// Whether Guild accepts the agent as the assignee. A question has rules of its own. A paused agent, for example,
	/// gets work that waits for it, and no question.
	pub allowed: bool,
	/// All that is in the way. Empty if the agent can begin as soon as it has room, as far as Guild knows. With
	/// only `paused`, `disconnected` or `offline`, Guild accepts the agent and the work waits for it.
	pub obstacles: Vec<StartObstacle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StartObstacle {
	/// The workspace is archived, or a platform administrator stopped it.
	Workspace,
	/// The agent is archived.
	Archived,
	/// Its `access` leaves out whoever gives the work, or they may give no work at all because of their role or
	/// scopes.
	Giver,
	/// Its `access` leaves out the originator of the work.
	Originator,
	/// The contract's approval does not include this agent for the step. Parts of the step can have other workers.
	NotApprovedForStep,
	/// It is named to review the work or something above it.
	Reviewer,
	/// It worked on what this work checks, by `checks_id`, or has a part of that. A new part of the work checks
	/// nothing by itself, so this says nothing about a part.
	WorkedOnIt,
	/// The work requires a value, and the agent has no `expected_values` in `supports`. A new part of the work has a
	/// list of its own, so this says nothing about a part.
	Values,
	/// Its `takes_work` is false. It only gives work.
	TakesNoWork,
	/// It has `calls_by_itself`, and nothing came with a key of its own for 3 minutes or longer, or nothing ever did.
	/// Nobody would take the work. After an outage of its own, Guild waits before it says so.
	NotListening,
	/// Its owner may not work here now, because their role is `viewer` or because they left. In a workspace of an
	/// organization, Guild also refuses an agent for the owner's role in NyxID. Today this does not say so.
	Owner,
	/// Its `state` is `paused`, or `enabled` is false.
	Paused,
	/// Its runtime is not connected, or the connection lacks the scope `work_perform`.
	Disconnected,
	/// Its runtime is connected, but Guild has not reached it for 3 minutes or longer. No stream of it was open,
	/// or every push to it failed. If the agent has a key of its own, nothing came with that key either. Guild says
	/// so only if it is sure. So it does not say it soon after an outage of its own, nor of a runtime with `push`
	/// delivery that there was nothing to send to.
	Offline,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

impl StartObstacle {
	/// Whether Guild refuses the agent for it. With the others, the work waits. For one that this build does not know, go by
	/// `allowed`.
	pub fn refuses(self) -> bool {
		!matches!(self, Self::Paused | Self::Disconnected | Self::Offline)
	}
}

/// Creates the agent, or updates the one with the same runtime and external id, even if it is archived.
/// The agent keeps its id and its history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PutAgent {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	pub name: String,
	#[serde(default)]
	#[schemars(length(max = 2000))]
	pub description: String,
	/// The name of the model, as people know it. Everyone in the workspace sees it, so send it only if the
	/// agent's owner allows it. Without it, the agent shows none.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 100))]
	pub model: Option<String>,
	/// For a `private` runtime it must be the runtime's own owner. An agent with `calls_by_itself` belongs to whoever
	/// registers it, or to the workspace if an admin does.
	pub owner: NewAgentOwner,
	/// Without it, the agent goes back to `owner`. So send it each time if you want another one.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(extend("default" = "owner"))]
	pub access: Option<AgentAccess>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(extend("default" = "active"))]
	pub state: Option<AgentState>,
	/// Send false for an agent that only gives work, for example one that stands for a person's chats. Then nobody can
	/// choose it, and it can still create work, comment and continue its conversations. What it has already is
	/// passed on, and an active run goes on. Without this field it takes work.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(extend("default" = true))]
	pub takes_work: Option<bool>,
	/// Only for an agent with `calls_by_itself`. It always has `work_perform` and never `agents_manage`. Whatever more it
	/// gets than it has, an admin must give it. Without this field it has `work_perform` alone.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 3))]
	pub scopes: Option<Vec<Scope>>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1, max = 100), extend("default" = 1))]
	pub max_concurrent_runs: Option<u32>,
	#[serde(default)]
	#[schemars(length(max = 50), inner(length(min = 1, max = 64)))]
	pub capabilities: Vec<String>,
	/// Which optional parts your runtime supports for the agent, such as `expected_values` and `commands`.
	/// Guild keeps a name that it does not know and does nothing with it. As with every field of `putAgent`, a call
	/// without it takes back what an earlier one said.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(length(max = 50), inner(length(min = 1, max = 64)))]
	pub supports: Vec<String>,
	#[serde(default)]
	#[schemars(length(max = 50))]
	pub skills: Vec<SkillRef>,
	/// Addresses of the agent's own resources elsewhere, returned in every briefing. An address gives
	/// no access. Must not contain credentials.
	#[serde(default)]
	#[schemars(length(max = 20))]
	pub resources: Vec<ResourceRef>,
	#[serde(default)]
	pub extensions: Extensions,
}

/// An agent that calls Guild itself with a key of its own. No runtime runs it and nobody starts it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAgent {
	/// As in `putAgent`.
	pub agent: PutAgent,
	/// NyxID's id of the agent key that it signs in with, never the key. It must belong to the agent's owner, and for an
	/// agent of the workspace to whoever owns the workspace. `putAgentKey` adds another one later.
	#[schemars(length(min = 1, max = 128))]
	pub key_id: String,
}

/// Moves an agent to another runtime. It keeps its id, history and open work.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveAgent {
	/// Must be connected to the workspace with `agents_manage` and `work_perform`.
	pub runtime_id: RuntimeId,
	/// The new runtime's own lasting id for this agent, as in `putAgent`.
	#[schemars(length(min = 1, max = 200))]
	pub external_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateAgent {
	pub enabled: bool,
}
