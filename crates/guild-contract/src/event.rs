use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};

use crate::{
	ask::*,
	common::*,
	ids::*,
	lifecycle::*,
	org::Lifecycle,
	request::Received,
	runtime::*,
	trigger::{FiringOutcome, LeftOut},
	work::*,
};

/// A changed resource. Read it for the current content.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Changed<I> {
	pub id: I,
	pub revision: Revision,
	/// Names of the fields that changed. Empty on creation.
	pub fields: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContractChanged {
	#[serde(flatten)]
	pub change: Changed<ContractId>,
	pub newest_version: u32,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub approved_version: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceChanged {
	#[serde(flatten)]
	pub change: Changed<WorkspaceId>,
	pub state: Lifecycle,
	/// True while a platform administrator has stopped the workspace.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub stopped: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DepartmentChanged {
	#[serde(flatten)]
	pub change: Changed<DepartmentId>,
	pub state: Lifecycle,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectChanged {
	#[serde(flatten)]
	pub change: Changed<ProjectId>,
	pub state: Lifecycle,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MemberChanged {
	#[serde(flatten)]
	pub change: Changed<MemberId>,
	pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentChanged {
	#[serde(flatten)]
	pub change: Changed<AgentId>,
	pub runtime_id: RuntimeId,
	pub external_id: String,
	pub state: AgentState,
	/// A person removed this agent. Its next registration leaves it archived.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub removed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConnectionChanged {
	pub runtime_id: RuntimeId,
	pub revision: Revision,
	pub scopes: Vec<Scope>,
	/// False after the workspace disconnects the runtime.
	pub connected: bool,
	pub delivery_state: DeliveryState,
}

/// Where a work item stands. Every work item event carries it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkState {
	pub id: WorkItemId,
	pub key: String,
	pub revision: Revision,
	pub status: Status,
	pub root_id: WorkItemId,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub parent_id: Option<WorkItemId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub department_id: Option<DepartmentId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub project_id: Option<ProjectId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub assignee: Option<Assignee>,
	pub originator: MemberId,
	pub priority: Priority,
	#[serde(default, skip_serializing_if = "BlockerFailed::is_ask")]
	pub blocker_failed: BlockerFailed,
	#[serde(default, skip_serializing_if = "OnFailure::is_ask")]
	pub on_failure: OnFailure,
	/// What the creating agent's runtime set. Only that runtime sees it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub creator_ref: Option<String>,
	/// True when the work is over, whatever `status` says. Absent while it goes on.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub closed: bool,
}

impl WorkState {
	/// Whether the work is over, also with a `status` that this build does not know.
	pub fn is_over(&self) -> bool {
		// A Guild before `1.0.0-draft.9` sends no `closed`.
		self.closed || self.status.is_terminal()
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkItemNotice {
	pub work_item: WorkState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkUpdated {
	pub work_item: WorkState,
	pub fields: Vec<String>,
}

/// The work item can be claimed now by any of `candidates`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkOffered {
	pub work_item: WorkState,
	/// One entry for a direct assignee. Several for an `open` department. A runtime sees only its own agents.
	pub candidates: Vec<Party>,
	/// Rises on every offer. Guild repeats an unclaimed offer every 5 minutes.
	pub offer: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkMoved {
	pub work_item: WorkState,
	pub from: Status,
	pub cause: Cause,
	/// The run that ended or began, if any.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub run: Option<RunSummary>,
	/// Present when the new status is `waiting`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub waiting_for: Option<WaitKind>,
	/// Present when a run or the work item failed.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub failure_code: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitKind {
	Asks,
	Children,
	Authorization,
	Time,
	Decision,
	// A doc comment here would change the schema.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunSummary {
	pub id: RunId,
	pub fence: Fence,
	pub holder: Party,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub runtime_id: Option<RuntimeId>,
	pub state: RunState,
	pub usage: Used,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunProgressed {
	pub work_item_id: WorkItemId,
	pub run: RunSummary,
	pub progress: Progress,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BlockersChanged {
	pub work_item: WorkState,
	pub added: Vec<WorkItemId>,
	pub removed: Vec<WorkItemId>,
	/// Blockers that have not completed.
	pub open: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AskChanged {
	pub id: AskId,
	pub revision: Revision,
	/// Absent for a question to the coordinator.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub work_item_id: Option<WorkItemId>,
	pub kind: AskKind,
	pub state: AskState,
	pub from: Actor,
	pub to: Party,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub answered_by: Option<Party>,
	/// Who had it before, or who would have got it and could not.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub escalated_from: Option<Party>,
	/// Why it moved, as in the ask itself. It is on `ask.canceled` too, if nobody else could answer.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub pass_reason: Option<PassReason>,
	/// Present for a decision.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub stop_reason: Option<StopReason>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
	Question,
	Review,
	Routing,
	Decision,
	// A doc comment here would change the schema.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GuidanceChanged {
	pub id: GuidanceId,
	pub work_item_id: WorkItemId,
	/// The active run that should read it now. Absent when there is none that accepts guidance.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub run_id: Option<RunId>,
	/// The agent it is put to. Its run can be about another work item. `recipient` says it too, and also names
	/// someone who is no agent.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub to: Option<AgentId>,
	/// Who it is put to. Absent when it is for whoever works on the work item. If someone else is named here,
	/// the message is not for you.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub recipient: Option<Party>,
	/// The place where the agent in `to` created the work item. Only for the runtime that set it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub creator_ref: Option<String>,
	pub state: GuidanceState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CommentAdded {
	pub id: CommentId,
	pub work_item_id: WorkItemId,
	pub author: Actor,
	pub mentions: Vec<MemberId>,
	/// Agents that the comment is for. It starts none of them. Absent if it names none.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub mentioned_agents: Vec<AgentId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactAdded {
	pub id: ArtifactId,
	pub work_item_id: WorkItemId,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub run_id: Option<RunId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TriggerChanged {
	#[serde(flatten)]
	pub change: Changed<TriggerId>,
	pub enabled: bool,
	/// True when the trigger is gone.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub deleted: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TriggerFired {
	pub id: TriggerId,
	pub outcome: FiringOutcome,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub work_item_id: Option<WorkItemId>,
	pub fired_for: Timestamp,
	/// Present with `left_out`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reason: Option<LeftOut>,
}

/// A limit that applies to more than one work item was used up.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LimitUsedUp {
	pub reason: StopReason,
	/// Present when the department's own limit was used up.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub department_id: Option<DepartmentId>,
	/// Present for a limit on a root. For messages, questions and follow-ups, the first root
	/// of the line. For open questions, the root of the work item that the event is about.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub root_id: Option<WorkItemId>,
	/// When the period has room again. Absent for a root's limit.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub resets_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
	pub specversion: SpecVersion,
	pub id: EventId,
	pub source: String,
	pub subject: String,
	pub time: Timestamp,
	pub datacontenttype: JsonMediaType,
	pub dataschema: String,
	pub workspaceid: WorkspaceId,
	pub sequence: Sequence,
	pub actortype: ActorType,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub actorid: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub traceparent: Option<String>,
	#[serde(flatten)]
	pub body: EventBody,
}

/// CloudEvents attributes cannot be objects, so an event carries the two parts of an `Actor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ActorType {
	Agent,
	Member,
	Runtime,
	Trigger,
	System,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpecVersion {
	#[serde(rename = "1.0")]
	V1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum JsonMediaType {
	#[serde(rename = "application/json")]
	Json,
}

/// The two positions in `conflict` when the code is `events_gone`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsGone {
	/// The earliest position from which every later event is still there, except old `run.progressed`.
	pub oldest: Sequence,
	/// The position of the newest event. Go on from here after you have read the current state.
	pub newest: Sequence,
}

/// Part of a workspace's events, in the order that was asked for.
#[derive(Clone, Debug, Default, PartialEq, Serialize, JsonSchema)]
pub struct EventSlice {
	pub items: Vec<Event>,
	/// The last position looked at, even if the caller may not see the event there or a filter leaves it out.
	/// Send it as `after` to continue, or as `before` with `order=newest`.
	pub through: Sequence,
	/// There can be more. `items` can be empty all the same, because one call looks at a bounded number of events.
	pub more: bool,
	/// The work items that `items` are about, as they are now, without those that the caller may not read.
	#[serde(skip_serializing_if = "Vec::is_empty")]
	#[schemars(default)]
	pub work_items: Vec<EventWorkItem>,
	/// Events that this version of the contract cannot read. A server never sends this field.
	#[serde(skip)]
	#[schemars(skip)]
	pub unknown: Vec<serde_json::Value>,
}

/// What a page calls a work item. Events themselves never hold titles.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EventWorkItem {
	pub id: WorkItemId,
	pub key: String,
	pub title: String,
	pub root_id: WorkItemId,
}

/// A newer server can send types that did not exist yet. They must not spoil the other events.
impl<'de> Deserialize<'de> for EventSlice {
	fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
		#[derive(Deserialize)]
		struct Sent {
			items: Vec<Received<Event>>,
			through: Sequence,
			more: bool,
			#[serde(default)]
			work_items: Vec<EventWorkItem>,
		}
		let Sent { items, through, more, work_items } = Sent::deserialize(deserializer)?;
		let mut slice = Self { through, more, work_items, ..Self::default() };
		for item in items {
			match item {
				Received::Known(event) => slice.items.push(*event),
				Received::Unknown(event) => slice.unknown.push(event),
			}
		}
		Ok(slice)
	}
}

pub struct EventType {
	pub name: &'static str,
	pub when: &'static str,
	pub data: fn(&mut SchemaGenerator) -> Schema,
}

macro_rules! events {
	($($variant:ident($data:ty) $name:literal $when:literal;)*) => {
		#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
		#[serde(tag = "type", content = "data")]
		pub enum EventBody {
			$(#[serde(rename = $name)] $variant($data),)*
		}

		impl EventBody {
			/// The `type` of the event.
			pub fn name(&self) -> &'static str {
				match self {
					$(Self::$variant(_) => $name,)*
				}
			}
		}

		pub const EVENT_TYPES: &[EventType] = &[
			$(EventType { name: $name, when: $when, data: |g| g.subschema_for::<$data>() },)*
		];
	};
}

events! {
	WorkspaceCreated(WorkspaceChanged) "workspace.created" "A workspace was created.";
	WorkspaceUpdated(WorkspaceChanged) "workspace.updated" "A workspace's settings, limits or state changed, or a platform administrator stopped it or ended the stop. Then `fields` has `stopped`, and every connected runtime gets it.";
	DepartmentCreated(DepartmentChanged) "department.created" "A department was created.";
	DepartmentUpdated(DepartmentChanged) "department.updated" "A department changed, including its leader, members and state.";
	ProjectCreated(ProjectChanged) "project.created" "A project was created.";
	ProjectUpdated(ProjectChanged) "project.updated" "A project changed.";
	MemberUpdated(MemberChanged) "member.updated" "A person was added, changed role, left or was removed.";
	AgentUpdated(AgentChanged) "agent.updated" "An agent was registered, changed, paused or archived.";
	ConnectionUpdated(ConnectionChanged) "connection.updated" "A runtime was connected or disconnected, its scopes changed, or its delivery was suspended or resumed.";
	WorkItemCreated(WorkItemNotice) "work_item.created" "A work item was created.";
	WorkItemUpdated(WorkUpdated) "work_item.updated" "A work item's description, plan or assignee changed without a status change.";
	WorkItemOffered(WorkOffered) "work_item.offered" "A work item can be claimed now. This is the event that starts agents.";
	WorkItemMoved(WorkMoved) "work_item.moved" "A work item changed status. `cause` says why.";
	WorkItemOverdue(WorkItemNotice) "work_item.overdue" "`due_at` passed and the work item is still open. Sent once for each `due_at`.";
	WorkItemUnrouted(WorkItemNotice) "work_item.unrouted" "Nobody was asked to do the work item for `max_unclaimed_seconds`. It still waits for an assignee. Sent once for each work item.";
	WorkItemUnclaimed(WorkItemNotice) "work_item.unclaimed" "For `max_unclaimed_seconds`, the work item was on offer to people of its department and to no agent, and nobody claimed it. It stays on offer. Sent once for each work item.";
	WorkItemBlockersChanged(BlockersChanged) "work_item.blockers_changed" "Blockers were added or removed, or one completed.";
	RunProgressedEvent(RunProgressed) "run.progressed" "A worker reported new progress. Sent at most once every 2 seconds for each run.";
	AskCreated(AskChanged) "ask.created" "Something needs an answer from `to`. This starts an agent when `to` is an agent.";
	AskAnswered(AskChanged) "ask.answered" "An ask was answered.";
	AskCanceled(AskChanged) "ask.canceled" "An ask no longer needs an answer.";
	AskEscalated(AskChanged) "ask.escalated" "An agent passed the ask on, did not answer in time or is gone, so the ask moved to a person.";
	GuidanceSent(GuidanceChanged) "guidance.sent" "Someone sent a message about work that is under way. The worker with this `run_id` reads it now. It must not start an agent, except to continue the conversation in `creator_ref`.";
	GuidanceTaken(GuidanceChanged) "guidance.taken" "The receiver has the message.";
	CommentCreated(CommentAdded) "comment.created" "A comment was added. It must not start an agent, not even one that it names. A session of a participant that is open already may answer it.";
	ArtifactCreated(ArtifactAdded) "artifact.created" "An artifact reference was added.";
	LimitReached(LimitUsedUp) "limit.reached" "A period limit or a limit on a root was used up. Runs and spend put new claims on hold. Messages, questions and follow-ups stop only the next one.";
	TriggerUpdated(TriggerChanged) "trigger.updated" "A trigger was created, changed, enabled, disabled or deleted.";
	TriggerFiredEvent(TriggerFired) "trigger.fired" "A trigger fired or skipped a firing.";
	ContractChanged(ContractChanged) "contract.changed" "A contract, its versions or its approval changed. The subject is the contract id.";
}

/// The events a runtime needs for the core operations.
pub const CORE_EVENTS: &[&str] = &["connection.updated", "work_item.offered", "work_item.moved"];

pub const SCHEMA_BASE: &str = "https://spec.chrono-ai.fun/coordination/v1/events";

impl JsonSchema for Event {
	fn schema_name() -> std::borrow::Cow<'static, str> {
		"Event".into()
	}

	fn json_schema(g: &mut SchemaGenerator) -> Schema {
		let variants: Vec<_> = EVENT_TYPES.iter().map(|t| envelope(t, g)).collect();
		schemars::json_schema!({
			"description": "A CloudEvents 1.0 event. `type` selects the shape of `data`. Ignore types you do not know. Data holds ids and states and one short progress message. It never holds titles, goals, comments or results, so a receiver reads content with its own permissions.",
			"oneOf": variants,
		})
	}
}

/// The full schema of one event type.
pub fn envelope(t: &EventType, g: &mut SchemaGenerator) -> Schema {
	let data = (t.data)(g);
	schemars::json_schema!({
		"type": "object",
		"title": t.name,
		"description": t.when,
		"properties": {
			"specversion": { "const": "1.0" },
			"id": g.subschema_for::<EventId>(),
			"source": { "type": "string", "description": "The workspace, as a path relative to the API root.", "pattern": "^/v1/workspaces/wsp_[0-7][0-9a-hjkmnp-tv-z]{25}$" },
			"type": { "const": t.name },
			"subject": { "type": "string", "description": "The id of the resource the event is about." },
			"time": g.subschema_for::<Timestamp>(),
			"datacontenttype": { "const": "application/json" },
			"dataschema": { "const": format!("{SCHEMA_BASE}/{}.json", t.name) },
			"workspaceid": g.subschema_for::<WorkspaceId>(),
			"sequence": g.subschema_for::<Sequence>(),
			"actortype": g.subschema_for::<ActorType>(),
			"actorid": { "type": "string", "description": "Absent when `actortype` is `system`. A kind that comes later can have it or not." },
			"traceparent": { "type": "string", "description": "W3C Trace Context of the request that caused the event." },
			"data": data,
		},
		"required": ["specversion", "id", "source", "type", "subject", "time", "datacontenttype", "dataschema", "workspaceid", "sequence", "actortype", "data"],
	})
}
