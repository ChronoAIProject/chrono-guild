use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{common::*, confirmation::Confirmation, ids::*, org::*};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InboxReason {
	/// An ask is waiting for this member.
	Ask,
	Assigned,
	/// A comment names this member. `comment_id` says which.
	Mentioned,
	/// A watched work item completed, failed or was closed.
	Finished,
	/// `due_at` passed. For the originator and an assigned person.
	Overdue,
	/// Nobody was asked to do the work item for `max_unclaimed_seconds`. For the originator, once.
	Unrouted,
	/// The work item was on offer to people of its department and to no agent, and nobody claimed it for
	/// `max_unclaimed_seconds`. It stays on offer. For the originator, once.
	Unclaimed,
	/// A period limit or a limit on a root was used up. Sent once for each limit and period.
	LimitReached,
	/// A runtime's delivery was suspended. For admins.
	DeliverySuspended,
	/// A connected runtime does not take its events, so Guild keeps them longer than it should. For admins.
	EventsHeld,
	/// A platform administrator stopped the workspace. For admins. `stopped` in the workspace says why.
	WorkspaceStopped,
	/// The stop is over. For admins.
	WorkspaceResumed,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InboxState {
	Unread,
	Read,
	Archived,
	// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// Something one member should look at. An `ask` entry archives itself when the ask is answered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InboxEntry {
	pub id: InboxEntryId,
	pub workspace_id: WorkspaceId,
	pub reason: InboxReason,
	pub state: InboxState,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub work_item_id: Option<WorkItemId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ask_id: Option<AskId>,
	/// The comment that `mentioned` is about. `getComment` reads it. Absent on an entry from before `1.0.0-draft.10`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub comment_id: Option<CommentId>,
	/// Which runtime `delivery_suspended` and `events_held` are about.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub runtime_id: Option<RuntimeId>,
	pub created_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateInboxEntry {
	pub state: InboxState,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct InboxQuery {
	pub state: Option<InboxState>,
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
	#[schemars(length(max = 512))]
	pub cursor: Option<String>,
}

/// Who the caller is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Me {
	pub subject: String,
	/// True when the token proves that a person is signed in. Person-only operations need it.
	pub person_present: bool,
	/// The workspaces where the caller is an active member.
	pub memberships: Vec<Membership>,
	/// The runtimes that the caller owns or authenticates as.
	pub runtimes: Vec<RuntimeId>,
	/// True if there can be more. Guild looks at 1,000 of each at most.
	#[serde(default)]
	pub partial: bool,
	/// The version of the contract that this Guild serves, for example `1.0.0`. Absent before `1.0.0-draft.10`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Membership {
	pub workspace_id: WorkspaceId,
	pub workspace_name: String,
	pub member_id: MemberId,
	pub role: Role,
}

/// Who did what, for security review.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuditRecord {
	pub id: AuditId,
	pub at: Timestamp,
	/// Absent for a platform administrator who acts outside a workspace.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub actor: Option<Actor>,
	/// The NyxID subject that authenticated. In a workspace, `platform_administrator` stands for the one who
	/// stopped it, and only `listOperatorAudit` says who that was.
	pub subject: String,
	/// The app named by the signed identity. If absent, the app is unknown. This never implies a session.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub app: Option<String>,
	/// The operation id in the OpenAPI document.
	pub operation: String,
	/// The id of what the call was about. It is empty if there is none, or if the call named a person of whom
	/// Guild keeps no record.
	pub target: String,
	pub request_id: String,
	pub outcome: AuditOutcome,
	/// Names of the fields that changed.
	pub fields: Vec<String>,
	/// Where the agent ran before and where it runs now. Only for a `moveAgent` that changed something.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub moved: Option<AgentMove>,
	/// Only if a workspace went to a new owner, because the earlier one left, got a lower role or was erased.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub owner_change: Option<OwnerChange>,
	/// Why the workspace was stopped. Only for a `stopWorkspace` that changed something.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reason: Option<String>,
	/// Only for an answer confirmed elsewhere or a request approved on a page.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub confirmation: Option<Confirmation>,
}

/// Who the workspace belonged to, and who took their place.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OwnerChange {
	pub workspace_id: WorkspaceId,
	/// The erasure that it came with. Absent if there was none.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub erasure_id: Option<ErasureId>,
	pub from_member_id: MemberId,
	pub to_member_id: MemberId,
}

/// An agent's change from one runtime to another. Both are the same if only its `external_id` changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentMove {
	pub from_runtime_id: RuntimeId,
	pub to_runtime_id: RuntimeId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
	Allowed,
	Denied,
	// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
	Ready,
	/// The shared cache is down, so rate limits can be lower and events a little later. Or NyxID does not answer.
	Degraded,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Readiness {
	pub status: ReadinessStatus,
	/// As in `getMe`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub version: Option<String>,
}
