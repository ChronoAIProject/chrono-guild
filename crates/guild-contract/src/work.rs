use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
	ask::*,
	common::*,
	contracts::{WorkItemContract, WorkItemStep},
	ids::*,
	lifecycle::{Cause, Status},
	operation::EventOrder,
	org::Department,
	runtime::SkillRef,
	values::ExpectedValue,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-complete" = true))]
pub enum Priority {
	Low,
	#[default]
	Normal,
	High,
	Urgent,
}

/// What happens when a blocker closes without completing. Defaults to `ask`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlockerFailed {
	#[default]
	Ask,
	Cancel,
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

impl BlockerFailed {
	pub(crate) fn is_ask(&self) -> bool {
		*self == Self::Ask
	}
}

/// What happens when a run fails, expires, is released or is revoked. `ask` (the default) keeps retries
/// and decisions at limits. `end` fails the item permanently. A pause can still resume.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnFailure {
	#[default]
	Ask,
	End,
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

impl OnFailure {
	pub(crate) fn is_ask(&self) -> bool {
		*self == Self::Ask
	}
}

/// Who checks the result before the work item completes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReviewPolicy {
	/// A submitted result completes the work item.
	#[default]
	None,
	/// Someone with the requested role reviews, or the department leader. If the leader worked on the item
	/// or cannot review, Guild asks the coordinator, then the escalation contact if the coordinator cannot.
	Leader {
		/// The name of one of the `roles` of the department or of a department below it. Whoever has it and did not
		/// work on the result reviews. If nobody can, the leader does. A Guild from before `1.1.0` refuses this with
		/// `invalid_request`.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[schemars(length(min = 1, max = 100))]
		role: Option<String>,
	},
	/// This agent or person reviews, and cannot be given the work.
	Reviewer { reviewer: Party },
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// How someone reviews a result. For `ask`, Guild asks for a verdict on a submission.
/// For `work_item`, the reviewer has separate work. Guild does not know which submission
/// they read, and the result is text, so the review has no `run_id`, `round` or `verdict`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewKind {
	Ask,
	WorkItem,
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// One review of a work item's result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ItemReview {
	pub kind: ReviewKind,
	/// The review ask, for `ask`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ask_id: Option<AskId>,
	/// The work item that carries out the review, if separate.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub work_item_id: Option<WorkItemId>,
	/// For an ask, its recipient. For a separate check, the active run holder. Without an active run,
	/// Guild names the submitting agent if known and the check is `in_review` or `completed`.
	/// Otherwise it names the assignee, if any.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reviewer: Option<Assignee>,
	/// When the review began, even if it later went to someone else.
	pub since: Timestamp,
	/// For `ask`, the run that submitted the result.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub run_id: Option<RunId>,
	/// For `ask`, which submission this is, starting at 1.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1))]
	pub round: Option<u32>,
	/// Whether the review is still in progress.
	pub open: bool,
	/// The answer to a review ask.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub verdict: Option<Verdict>,
	/// The status of the separate work item, if any.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub status: Option<Status>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ended_at: Option<Timestamp>,
}

/// With `review_by_itself`, Guild asks for review on submission. With `review_open`, the assignee already
/// has an open review of an item in `checks_id` or `blocked_by`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoteCode {
	ReviewByItself,
	ReviewOpen,
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// Advice about work that Guild has just created.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Note {
	pub code: NoteCode,
	/// A sentence for the caller. Use `code` to decide what to do.
	pub detail: String,
	/// For `review_open`, the item whose result is under review.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub work_item_id: Option<WorkItemId>,
	/// For `review_open`, the review that the assignee already has.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub review: Option<ItemReview>,
}

/// What ends a pause.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WaitFor {
	/// Every listed ask is answered or canceled.
	Asks {
		#[schemars(length(min = 1, max = 20))]
		ask_ids: Vec<AskId>,
	},
	/// Every child is closed.
	Children {
		/// The pause also ends when a child fails for good, while others go on. Only one that failed after the paused
		/// run began counts, so nobody is started twice for the same failure. A Guild from before `1.0.0-draft.10`
		/// refuses this with `invalid_request`. Pause without it then.
		#[serde(default, skip_serializing_if = "std::ops::Not::not")]
		or_failed: bool,
	},
	/// Someone grants access outside Guild, then resumes the work item. Guild grants nothing itself.
	Authorization {
		/// Shown to a person. Must not contain credentials.
		#[schemars(length(min = 1, max = 1000))]
		reason: String,
		/// Where the person can grant it. Begins with `https://`, or with `http://` for `localhost`, `127.0.0.1` and
		/// `[::1]`. Must not contain credentials.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[schemars(length(max = 2048), extend("format" = "uri"))]
		url: Option<String>,
	},
	Time {
		until: Timestamp,
	},
	/// Guild stopped, and a person must answer this ask. Guild sets it. A pause cannot ask for it.
	Decision {
		ask_id: AskId,
	},
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// Why a queued work item is not on offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Hold {
	Blocked,
	NotBefore,
	/// No assignee, or a department whose leader has not routed it.
	Unrouted,
	/// The assignee or department is paused, switched off or at its concurrency limit. Or nobody in an open
	/// department may do this work now, for example because it requires a value and all of them return text only.
	Capacity,
	/// A period limit or the root's spend limit is used up. Ends when the period moves on or
	/// someone raises the limit.
	Limit,
	/// A platform administrator stopped the workspace. Other reasons show again after that.
	Stopped,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// A limit that is used up, and whose limit it is. The fields that `PeriodLimit` has too mean the same there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsedUpLimit {
	/// `runs_per_period`, `spend_per_period`, `spend_per_root`, `runs_per_day` or `spend_per_day`. The last two are
	/// limits of the deployment, and nobody in the workspace can raise them. A refused comment can have
	/// `comments_per_hour`, which nobody can raise either.
	pub reason: StopReason,
	/// Present for a limit of a department.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub department_id: Option<DepartmentId>,
	/// Present for a limit of a work item, and names that one. It can be above the work that it holds. With one of the
	/// reasons above and without this and `department_id`, it is a limit of the workspace, or of the deployment. A
	/// later version can add a field for something else, so for a `reason` that you do not know, name only the limit.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub work_item_id: Option<WorkItemId>,
	/// Present for a limit of one agent on that work item.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub agent_id: Option<AgentId>,
	/// Runs, comments, or spend in millionths of the workspace's `spend_unit`.
	pub limit: u64,
	/// What counts now, in the same unit. Absent for spend unless the caller is an owner or admin of the
	/// workspace.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub used: Option<u64>,
	/// When less than the limit is used again. Absent if waiting never makes room, as for `spend_per_root`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub resets_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "WorkItem")]
#[serde(bound(deserialize = "I: Deserialize<'de>"))]
pub struct WorkItem<I = Value> {
	pub id: WorkItemId,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub contract: Option<WorkItemContract>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub step: Option<WorkItemStep>,
	/// For people, for example `OPS-42`. Never changes and is never reused.
	pub key: String,
	pub workspace_id: WorkspaceId,
	pub revision: Revision,
	pub title: String,
	/// Markdown. What should be true when the work is done.
	pub goal: String,
	pub acceptance_criteria: Vec<String>,
	/// The values that `result.output.values` should have.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub expected_values: Vec<ExpectedValue>,
	pub status: Status,
	/// Reasons a queued work item is not on offer. Empty means it can be claimed now.
	pub holds: Vec<Hold>,
	/// Until when the work waits for an agent to claim it. After that, the leader of its department or the coordinator
	/// chooses again who does it, and without either a person decides. It can move later by the length of an outage.
	/// It is also there while no agent can take the work because each one is paused or switched off. Absent while no such
	/// time runs, for example once the work is claimed, while something else holds it, or if people can take it too.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub unclaimed_until: Option<Timestamp>,
	/// The limit behind `limit` in `holds`. If several are used up, it is the one that lasts longest. Absent without
	/// that hold, for a runtime without `workspace_read`, and when there is room again and the offer is about to come.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub used_up_limit: Option<UsedUpLimit>,
	/// How many comments the work item has. Only in the answer of `getWorkItem`, and only for a caller that can read
	/// them with `listComments`. Where it is absent, it means "not counted here" and never zero.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub comment_count: Option<u64>,
	/// Up to 20 recent visible reviews from asks and checking work, oldest first. Only in `getWorkItem`.
	/// Guild checks visibility after limiting each read. In briefings all items share those reads, so
	/// rounds or whole lists can be missing. Guild omits the field when the caller cannot read the asks,
	/// older asks or work items still need a rebuild, or a read reaches its count or byte limit without
	/// a visible match. Only an empty list means no visible reviews.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 20))]
	pub reviews: Option<Vec<ItemReview>>,
	/// Only in the `201` answer to `createWorkItem`. A repeat returns the original notes.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub notes: Vec<Note>,
	/// Which of the runtime's agents can claim it. The first claim gets it, and only the claim decides. Only in
	/// `listWorkItems` with `claimable=true`, in a call for the runtime itself.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub claimable_by: Vec<AgentId>,
	/// Present when `status` is `waiting`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub waiting_for: Option<WaitFor>,
	/// The run that paused. `resumeWorkItem` takes it as `run_id`. Present when `status` is `waiting`, except while
	/// it waits for a decision. Go by `waiting_for` to see whether somebody can end the pause. That is so for
	/// `authorization` and `time`, and the others end by themselves.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub paused_run_id: Option<RunId>,
	pub priority: Priority,
	pub labels: Vec<String>,
	pub department_id: Option<DepartmentId>,
	pub project_id: Option<ProjectId>,
	pub parent_id: Option<WorkItemId>,
	/// The top of the tree. Equals `id` when there is no parent.
	pub root_id: WorkItemId,
	pub depth: u32,
	pub blocked_by: Vec<WorkItemId>,
	#[serde(default, skip_serializing_if = "BlockerFailed::is_ask")]
	pub blocker_failed: BlockerFailed,
	#[serde(default, skip_serializing_if = "OnFailure::is_ask")]
	pub on_failure: OnFailure,
	pub assignee: Option<Assignee>,
	/// The agents that take part in the conversation without holding the work item. They read it and comment on it
	/// while it is open.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub participants: Vec<Participant>,
	/// The person this work is ultimately for. Children inherit it. Agent access is checked against it.
	pub originator: MemberId,
	pub created_by: Actor,
	/// What the creating agent's runtime set. Only that runtime sees it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub creator_ref: Option<String>,
	/// The work item whose event led to this one.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub follows_id: Option<WorkItemId>,
	/// The work item whose result this one checks. Nobody who worked on that one gets this one.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub checks_id: Option<WorkItemId>,
	pub review: ReviewPolicy,
	pub due_at: Option<Timestamp>,
	pub not_before: Option<Timestamp>,
	pub resources: Vec<ResourceRef>,
	/// Structured input. Treat it as untrusted. From a trigger with the source `github` it is a `GithubIssue`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub input: Option<I>,
	pub limits: Limits,
	/// The active run, if any.
	pub run_id: Option<RunId>,
	/// The fence of the latest claim. Absent before the first claim.
	pub fence: Option<Fence>,
	pub attempts: u32,
	pub revisions_requested: u32,
	/// Times it went back to the queue with no attempt counted.
	pub returns: u32,
	/// How often this work item was handed on. `max_handoffs` counts those of the whole tree.
	pub handoffs: u32,
	/// Totals over every run of this work item and every answer of an agent to an ask about it. The parts of the
	/// work item have their own.
	pub usage: Used,
	/// The accepted or latest submitted result.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub result: Option<Submission>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub failure: Option<Failure>,
	#[serde(default, skip_serializing_if = "Extensions::is_empty")]
	pub extensions: Extensions,
	pub created_at: Timestamp,
	pub updated_at: Timestamp,
	/// The start of the first run held by an agent, even after a handoff or restart. Absent before
	/// that claim, on older servers and while Guild recovers the time from earlier runs.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub first_agent_started_at: Option<Timestamp>,
	/// When the work ended. It has a time exactly while the work is over, whatever `status` says, and is null
	/// otherwise. Only failed work can start again.
	pub closed_at: Option<Timestamp>,
}

impl<I> WorkItem<I> {
	/// Whether the work is over, also with a `status` that this build does not know.
	pub fn is_over(&self) -> bool {
		self.closed_at.is_some()
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateWorkItem {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 200))]
	pub title: String,
	#[schemars(length(min = 1, max = 20000))]
	pub goal: String,
	#[serde(default)]
	#[schemars(length(max = 50), inner(length(min = 1, max = 1000)))]
	pub acceptance_criteria: Vec<String>,
	/// The values that the result should have, so that a program can read them. If one is required, an agent
	/// without `expected_values` in its `supports` cannot be the assignee. At most 64 KiB.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(length(max = 30))]
	pub expected_values: Vec<ExpectedValue>,
	#[serde(default)]
	pub priority: Priority,
	/// Each is one line with at least one character that people can see.
	#[serde(default)]
	#[schemars(length(max = 20), inner(length(min = 1, max = 50)))]
	pub labels: Vec<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub department_id: Option<DepartmentId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub project_id: Option<ProjectId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub parent_id: Option<WorkItemId>,
	#[serde(default)]
	#[schemars(length(max = 50))]
	pub blocked_by: Vec<WorkItemId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub assignee: Option<Assignee>,
	/// Agents that take part in the conversation without holding the work item. Only a person or the leader of the
	/// department that the work is in can name them here. `putParticipant` adds one later.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(length(max = 20))]
	pub participants: Vec<Participant>,
	/// The NyxID subject id of the member this work is for. Required when a runtime creates a root work
	/// item for itself or for an agent that the workspace owns. Refused elsewhere. A person is their
	/// own originator, an agent's owner is the originator of its roots, and a child inherits.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 128))]
	pub originator_subject: Option<String>,
	/// For agents only. Your own name for the place where the agent creates this, such as a conversation
	/// id. It comes back in the work item and its events, to your runtime alone. No secret and no text.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 200))]
	pub creator_ref: Option<String>,
	/// For a root that an agent creates in a conversation which an event continued. Names the work item of
	/// that event, which the same agent must have created. The coordinator can name any work item.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub follows_id: Option<WorkItemId>,
	/// The work item whose result this one checks. Then nobody gets this one who worked on that one or on a part of
	/// it. It never changes. Name it in `blocked_by` too, to begin when the result is there.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub checks_id: Option<WorkItemId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub blocker_failed: Option<BlockerFailed>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub on_failure: Option<OnFailure>,
	#[serde(default)]
	pub review: ReviewPolicy,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub due_at: Option<Timestamp>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub not_before: Option<Timestamp>,
	#[serde(default)]
	#[schemars(length(max = 50))]
	pub resources: Vec<ResourceRef>,
	/// At most 64 KiB.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub input: Option<Value>,
	#[serde(default)]
	pub limits: Limits,
	/// True queues it. False leaves it in the backlog. Defaults to true.
	#[serde(default = "yes")]
	pub start: bool,
	#[serde(default)]
	pub extensions: Extensions,
}

/// Absent leaves a field alone. Null clears it where the schema allows null.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(transform = only_null("project_id due_at not_before"))]
pub struct UpdateWorkItem {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 200))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub title: Option<String>,
	#[schemars(length(min = 1, max = 20000))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub goal: Option<String>,
	#[schemars(length(max = 50), inner(length(min = 1, max = 1000)))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub acceptance_criteria: Option<Vec<String>>,
	/// Replaces the whole list. An empty one expects nothing. The first required value is refused while the work is
	/// with an agent that cannot return it.
	#[schemars(length(max = 30))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub expected_values: Option<Vec<ExpectedValue>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub priority: Option<Priority>,
	/// Each is one line with at least one character that people can see.
	#[schemars(length(max = 20), inner(length(min = 1, max = 50)))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub labels: Option<Vec<String>>,
	#[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
	pub project_id: Option<Option<ProjectId>>,
	#[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
	pub due_at: Option<Option<Timestamp>>,
	#[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
	pub not_before: Option<Option<Timestamp>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub blocker_failed: Option<BlockerFailed>,
	/// After the first claim, `end` cannot change back to `ask`. Switching to `end` requires the latest holder to be
	/// available, with an active run, a saved pause continuation or a submitted result. Routing and decisions must be settled.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub on_failure: Option<OnFailure>,
	/// During `in_review` this replaces the reviewer and keeps the round. `none` is refused then.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub review: Option<ReviewPolicy>,
	#[schemars(length(max = 50))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub resources: Option<Vec<ResourceRef>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub limits: Option<UpdateLimits>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub extensions: Option<UpdateExtensions>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkItemQuery {
	pub status: Option<Status>,
	pub department_id: Option<DepartmentId>,
	pub project_id: Option<ProjectId>,
	pub parent_id: Option<WorkItemId>,
	pub root_id: Option<WorkItemId>,
	#[schemars(length(max = 64))]
	pub assignee_id: Option<String>,
	/// Work items that this agent or member created, is or was assigned, offered or holding, or had an ask on, or that
	/// name it in `participants`. The id of a department finds those that name the department there, and the ids of its
	/// agents do not.
	/// An agent finds its own past work with its own id. For a trigger with the source `github`, its id finds what it
	/// created, and its id with `/` and the number of an issue finds the work of that issue.
	#[schemars(length(max = 64))]
	pub involves_id: Option<String>,
	/// Only work items with exactly this label. It combines with the other filters. Right after an update of Guild
	/// it can answer `unavailable`, because it never gives a list that may lack work.
	#[schemars(length(min = 1, max = 50))]
	pub label: Option<String>,
	/// Only work items that the caller can claim now. In a call for an agent, these are the ones for that agent. In
	/// a call for the runtime itself, they are for any of its agents, and `claimable_by` names which.
	pub claimable: Option<bool>,
	/// Matches words in the title, and the whole key. Small letters find both.
	#[schemars(length(max = 200))]
	pub q: Option<String>,
	/// By the time at which the work items were created. Defaults to `oldest`. During an update of Guild, a replica
	/// of the version before it can still refuse this with `invalid_request`.
	pub order: Option<EventOrder>,
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
	#[schemars(length(max = 512))]
	pub cursor: Option<String>,
}

/// Ends any active run first. Its holder's next write is refused.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = require("assignee"))]
pub struct Assign {
	/// Null returns the work item to its department for routing, or leaves it unassigned.
	#[serde(deserialize_with = "Option::deserialize")]
	pub assignee: Option<Assignee>,
	#[serde(default)]
	#[schemars(length(max = 2000))]
	pub note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CloseAs {
	Canceled,
	Rejected,
}

/// Closes the work item and every open descendant.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Close {
	pub outcome: CloseAs,
	#[serde(default)]
	#[schemars(length(max = 2000))]
	pub reason: String,
}

/// Refuses an offer. The work item returns for routing, or to the originator when there is no leader.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Decline {
	#[schemars(length(min = 1, max = 2000))]
	pub reason: String,
}

/// Ends an `authorization` or `time` pause early.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Resume {
	/// The run that paused. Required from a runtime, and refused if a later run paused since. If the run
	/// is still active, its next pause ends at once.
	pub run_id: Option<RunId>,
	#[schemars(length(max = 2000))]
	pub note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
	Active,
	Submitted,
	Paused,
	HandedOff,
	Released,
	Failed,
	/// The lease ran out.
	Expired,
	/// Reassigned, restarted, closed or stopped by a limit while active.
	Revoked,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Progress {
	pub message: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub percent: Option<u8>,
	pub at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Failure {
	/// Stable and machine-readable, for example `provider_quota`.
	#[schemars(regex(pattern = r"^[a-z0-9][a-z0-9_]{0,63}$"))]
	pub code: String,
	/// Must not contain credentials.
	#[schemars(length(max = 2000))]
	pub message: String,
}

/// One claim of a work item and the attempt that follows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Run {
	pub id: RunId,
	pub work_item_id: WorkItemId,
	pub fence: Fence,
	pub holder: Party,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub runtime_id: Option<RuntimeId>,
	pub state: RunState,
	/// Absent when a person holds the run. People do not send heartbeats.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub lease_expires_at: Option<Timestamp>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub progress: Option<Progress>,
	/// Whether the holder can take guidance while it works.
	pub accepts_guidance: bool,
	/// The model that did the work, if the holder said so. It is a label for people. Nobody may route or decide
	/// by it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub model: Option<String>,
	pub usage: Used,
	/// The service that reports the spend of this run. If it is there, the holder must send `spend_micros` as 0.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub spend_reporter: Option<String>,
	#[serde(default)]
	pub spend_source: SpendSource,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub failure: Option<Failure>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub result: Option<Submission>,
	/// What the worker wrote when it handed off or released the work.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub note: Option<String>,
	pub started_at: Timestamp,
	pub ended_at: Option<Timestamp>,
}

/// Who said what a run cost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpendSource {
	Reporter,
	Holder,
	/// Nobody so far. So a spend of 0 does not mean that the run was free.
	#[default]
	#[serde(other)]
	Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Claim {
	/// Ignored for people.
	#[schemars(range(min = 30, max = LONGEST_LEASE_S), extend("default" = 120))]
	pub lease_seconds: Option<u32>,
	pub accepts_guidance: bool,
}

/// What the worker needs to start. Text written by other agents and people is untrusted input.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "Briefing")]
pub struct Briefing<I = Value> {
	pub run: Run,
	pub work_item: WorkItem<I>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub department: Option<Department>,
	/// Resources from the project and every ancestor.
	pub inherited_resources: Vec<ResourceRef>,
	pub skills: Vec<SkillRef>,
	/// The agent's own `resources`, such as its memory. The agent opens them with its own identity.
	pub agent_resources: Vec<ResourceRef>,
	/// Results of blockers and children. When they are more than 1 MiB together, the oldest are left out, first
	/// their `output` and then their `summary`.
	pub related: Vec<RelatedResult>,
	/// The latest 50 asks on this work item with their answers, oldest first. Includes review feedback.
	pub asks: Vec<Ask>,
	/// The latest 50 comments, oldest first.
	pub comments: Vec<Comment>,
	/// The oldest 50 messages that nobody has confirmed yet, for this work item or put to this agent about
	/// another one. When there are 50, more can wait.
	pub guidance: Vec<Guidance>,
	/// Other open work items with the same parent. Their workers can be sent messages.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub peers: Vec<Peer>,
	/// What the same holder last saved for this work item, in any earlier run.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub continuation: Option<String>,
	/// The latest 20 ended runs with their results and notes, oldest first.
	pub earlier_runs: Vec<Run>,
}

/// A work item beside this one. Nothing else about it can be read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Peer {
	pub work_item_id: WorkItemId,
	pub key: String,
	pub title: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub assignee: Option<Assignee>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RelatedResult {
	pub work_item_id: WorkItemId,
	pub key: String,
	pub title: String,
	pub status: Status,
	/// Up to 20 recent visible reviews per item, oldest first. All items share one read of asks and one
	/// of checking work. A list may show only the newest rounds. Guild omits the field if the caller
	/// cannot read the asks, if either read reaches its count or byte limit without a visible match
	/// for this item, or if the workspace still has older asks or work items to rebuild.
	/// Only an empty list means no visible reviews.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 20))]
	pub reviews: Option<Vec<ItemReview>>,
	/// True when the work is over, whatever `status` says. Absent while it goes on.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub closed: bool,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub result: Option<Submission>,
	/// True if the result or its `output` is missing here, because all results together are too large.
	/// `getWorkItem` has it.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub result_left_out: bool,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub failure: Option<Failure>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Heartbeat {
	/// How long the lease lasts from now on. Without it, as long as before.
	#[schemars(range(min = 30, max = LONGEST_LEASE_S))]
	pub lease_seconds: Option<u32>,
	/// Shown on the board. An event is sent only when it differs from the last one, at most once every 2 seconds.
	#[schemars(length(max = 500))]
	pub progress: Option<String>,
	/// How much is done, shown beside `progress`. The last one that was sent stays. Ignored before the first
	/// `progress`.
	#[schemars(range(max = 100))]
	pub percent: Option<u8>,
	/// The model that does the work, as people know it. Send it only if the agent's owner allows it. The last one
	/// that was sent stays.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 100))]
	pub model: Option<String>,
	pub usage: Option<Usage>,
	/// A reference from which the same agent can continue if this worker dies. Replaces the last one.
	/// Opaque. Must not contain credentials.
	#[schemars(length(max = 4096))]
	pub continuation: Option<String>,
}

/// The longest lease.
const LONGEST_LEASE_S: u32 = 900;

/// The most that `input` and `output` may be as JSON.
pub const MAX_JSON_BYTES: usize = 65_536;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Submission {
	/// Markdown.
	#[schemars(length(min = 1, max = 20000))]
	pub summary: String,
	/// Structured output. At most 64 KiB. The `expected_values` of the work item go under their names into
	/// `values`. A command report includes `values.commit` when the folder has a repository.
	/// It is the full id at HEAD when the command ends.
	/// For a run that ended as `stopped` with delegation on, `getWorkItem` returns
	/// the root's output as described by `StoppedResult`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub output: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Submit {
	pub result: Submission,
	#[serde(default)]
	#[schemars(length(max = 50))]
	pub artifacts: Vec<NewArtifact>,
	/// As in a heartbeat.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 100))]
	pub model: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub usage: Option<Usage>,
	/// Returned to the same holder if a reviewer asks for changes.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 4096))]
	pub continuation: Option<String>,
}

/// Ends the run and frees the worker. When the wait is over the work item is offered to it again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pause {
	pub until: WaitFor,
	/// Opaque. Returned in the next briefing to the same holder. Must not contain credentials.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 4096))]
	pub continuation: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub usage: Option<Usage>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandOff {
	pub to: Assignee,
	/// What is done, what is left and what to watch for.
	#[schemars(length(min = 1, max = 20000))]
	pub note: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub usage: Option<Usage>,
}

/// Gives the work item back. It counts as an attempt only when `counts` is true.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Release {
	#[serde(default)]
	#[schemars(length(max = 2000))]
	pub reason: String,
	/// False for a planned shutdown. Defaults to true.
	#[serde(default = "yes")]
	pub counts: bool,
	/// Returned in the next briefing to the same holder. Must not contain credentials.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 4096))]
	pub continuation: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub usage: Option<Usage>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fail {
	pub failure: Failure,
	/// With the default `on_failure`, true queues another attempt after a growing delay, up to `max_attempts`.
	/// Defaults to false. Servers before 1.1.0 require this field.
	#[serde(default)]
	pub retryable: bool,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub usage: Option<Usage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LogKind {
	Message,
	ToolCall,
	ToolResult,
	Error,
	Notice,
	// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// One line of what an agent did. Runtimes must remove secrets before sending it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LogEntry {
	/// Chosen by the runtime. Starts at 1 and rises by 1. A repeated number is ignored.
	#[schemars(range(min = 1))]
	pub number: u64,
	pub at: Timestamp,
	pub kind: LogKind,
	#[schemars(length(max = 8192))]
	pub text: String,
	/// The tool's name, for `tool_call` and `tool_result`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 200))]
	pub tool: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppendLog {
	#[schemars(length(min = 1, max = 100))]
	pub entries: Vec<LogEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LogPosition {
	/// The highest number stored with no gap before it. Send from the next one.
	pub stored_through: u64,
}

/// Part of a run's log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LogSlice {
	pub items: Vec<LogEntry>,
	/// The last number looked at. Send it as `after` to continue.
	pub through: u64,
	pub more: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct LogQuery {
	/// Return entries after this number.
	#[schemars(extend("default" = 0))]
	pub after: Option<u64>,
	#[schemars(range(min = 1, max = 500), extend("default" = 100))]
	pub limit: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceState {
	Pending,
	/// A worker confirmed that its agent has the guidance.
	Taken,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// A message about work that is under way. Untrusted, like every text from someone else.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Guidance {
	pub id: GuidanceId,
	pub work_item_id: WorkItemId,
	pub from: Actor,
	/// The work item that the sender held. To answer a sender with the same parent, send guidance on it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub from_work_item_id: Option<WorkItemId>,
	/// The agent it is put to. `recipient` says it too, and also names someone who is no agent.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub to: Option<AgentId>,
	/// Who it is put to. Absent when it is for whoever works on the work item. If someone else is named here,
	/// the message is not for you.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub recipient: Option<Party>,
	pub text: String,
	pub state: GuidanceState,
	/// The run that took it. Absent when the agent took it outside a run.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub taken_by: Option<RunId>,
	pub created_at: Timestamp,
}

/// What sending a message did at the time of the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceEffect {
	/// The time pause ended. The work is on offer at once or after a return delay of at most 10 seconds.
	Woken,
	/// A run that accepts guidance has the message pending.
	Told,
	/// The active run ended. The work is on offer at once or after a return delay of at most 10 seconds.
	Restarted,
	/// Guild saved the message for the next run, if there is one. The pause or run may have ended.
	/// Read the work item's `status` and `holds` to see what keeps it from starting.
	NextStart,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// The reply to `sendGuidance`. Only this reply includes the effect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SentGuidance {
	#[serde(flatten)]
	pub guidance: Guidance,
	/// Treat a missing effect as unknown. Older servers omit it, as does a reply to a requester
	/// without a run that accepts guidance.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub effect: Option<GuidanceEffect>,
}

/// Who should read a message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Recipient {
	/// Whoever works on the work item.
	#[default]
	Worker,
	/// The agent that holds the parent, or else the agent that created the work item.
	Requester,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GuidanceQuery {
	pub state: Option<GuidanceState>,
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
	#[schemars(length(max = 512))]
	pub cursor: Option<String>,
}

/// Sends a message to the worker or the requester.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendGuidance {
	#[schemars(length(min = 1, max = 8000))]
	pub text: String,
	#[serde(default)]
	pub to: Recipient,
	/// For `worker`, end the active run or a pause until a time. Other waits continue.
	/// Guild refuses to restart an active run with `on_failure` set to `end`.
	#[serde(default)]
	pub restart: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Artifact {
	pub id: ArtifactId,
	pub work_item_id: WorkItemId,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub run_id: Option<RunId>,
	pub added_by: Actor,
	pub name: String,
	pub uri: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub media_type: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub size_bytes: Option<u64>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub sha256: Option<String>,
	#[serde(default, skip_serializing_if = "Extensions::is_empty")]
	pub extensions: Extensions,
	pub created_at: Timestamp,
}

/// One change to a work item, for people who ask what happened and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryEntry {
	pub sequence: Sequence,
	pub at: Timestamp,
	pub actor: Actor,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub run_id: Option<RunId>,
	pub change: HistoryChange,
	/// The reason or note that came with the change. Untrusted.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HistoryChange {
	Created,
	Moved {
		from: Status,
		cause: Cause,
		to: Status,
	},
	/// A field changed. Null means that it was or became empty.
	Edited {
		field: String,
		before: Value,
		after: Value,
	},
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// A comment never starts, wakes or steers an agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Comment {
	pub id: CommentId,
	pub work_item_id: WorkItemId,
	pub author: Actor,
	/// Markdown. Untrusted.
	pub text: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reply_to: Option<CommentId>,
	/// Members who get an inbox entry.
	pub mentions: Vec<MemberId>,
	/// Agents that the comment is for. This starts, wakes and steers none of them, and they get no inbox entry. Each
	/// finds the comment with `listEvents` and its own id in `agent_id`. Absent if it names none.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub mentioned_agents: Vec<AgentId>,
	pub created_at: Timestamp,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct CommentQuery {
	/// By the time at which the comments were written. Defaults to `oldest`. During an update of Guild, a replica of the
	/// version before it can still refuse this with `invalid_request`.
	pub order: Option<EventOrder>,
	/// Only comments whose text has all of these words. Small letters find capital letters too. One call looks through
	/// a part of the comments, so a page can be short or empty and still have a `next_cursor`. A replica of the version
	/// before it refuses this in the same way.
	#[schemars(length(max = 200))]
	pub q: Option<String>,
	/// Begins with this comment, and `order` says in which direction the list goes on from there. One that is not on
	/// this work item is `not_found`. A replica of the version before it refuses this in the same way.
	pub from_comment_id: Option<CommentId>,
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
	#[schemars(length(max = 512))]
	pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateComment {
	#[schemars(length(min = 1, max = 20000))]
	pub text: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reply_to: Option<CommentId>,
	/// Members who get an inbox entry.
	#[serde(default)]
	#[schemars(length(max = 20))]
	pub mentions: Vec<MemberId>,
	/// Agents that the comment is for. Naming an agent starts, wakes and steers nobody, so ask it or give it work if it
	/// has to act. Each must be able to read the work item. `mentions` and this name at most 20 together. During an
	/// update of Guild, a replica of the version before it can still refuse this with `invalid_request`.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(length(max = 20))]
	pub mentioned_agents: Vec<AgentId>,
}
