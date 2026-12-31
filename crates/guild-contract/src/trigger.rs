use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{common::*, ids::*, values::ExpectedValue, work::*};

/// What to do with a scheduled time that passed while Guild could not run it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Missed {
	#[default]
	Skip,
	/// Fire once for the latest missed time, however many were missed.
	FireOnce,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// What to do when the work item from the previous firing is still open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Overlap {
	#[default]
	Skip,
	Allow,
	// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TriggerSource {
	Schedule {
		/// Five fields: minute, hour, day of month, month, day of week. At most one firing every 5 minutes.
		#[schemars(length(min = 9, max = 256))]
		cron: String,
		/// An IANA name, for example `Asia/Singapore`.
		#[schemars(length(min = 1, max = 64))]
		time_zone: String,
		#[serde(default)]
		missed: Missed,
		#[serde(default)]
		overlap: Overlap,
	},
	/// A signed POST to `/v1/hooks/{trigger_id}`. Each accepted message creates a work item.
	Webhook,
	/// Issues of one repository at GitHub. GitHub sends and signs them itself, to the same address. Each issue has at
	/// most one open work item of this trigger.
	Github(GithubIssues),
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// Which issues become work, and which of them start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
// The fields stand in the source itself, because generated clients can miss a `type` beside a reference.
#[schemars(inline)]
pub struct GithubIssues {
	/// `owner/name`, as in the address of the repository.
	#[schemars(regex(pattern = r"^[A-Za-z0-9_-]{1,39}/[A-Za-z0-9._-]{1,100}$"))]
	pub repository: String,
	/// Every other event is left out. `issue_labeled` needs `label`.
	#[schemars(length(min = 1, max = 10))]
	pub events: Vec<GithubEvent>,
	/// Only issues that have this label. Upper and lower case count as the same.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 100))]
	pub label: Option<String>,
	/// Whose issues start at once. An empty list means nobody's. The issue of anyone else starts when a person puts
	/// `label` on it who is not its author, or with `startWorkItem`.
	#[serde(default = "GithubAuthor::trusted")]
	#[schemars(length(max = 10))]
	pub authors: Vec<GithubAuthor>,
	/// What the issues of all others do.
	#[serde(default)]
	pub others: GithubOthers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubEvent {
	IssueOpened,
	IssueReopened,
	/// Someone put `label` on the issue.
	IssueLabeled,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// What GitHub says about the author of an issue. It is no proof that they may write to the repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubAuthor {
	/// Owns the repository.
	Owner,
	/// Belongs to the organization that owns it.
	Member,
	/// Was invited to it.
	Collaborator,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

impl GithubAuthor {
	pub fn trusted() -> Vec<Self> {
		vec![Self::Owner, Self::Member, Self::Collaborator]
	}
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GithubOthers {
	/// They wait in the backlog, and nobody is asked. At most 100 for each trigger.
	#[default]
	List,
	/// They are left out.
	Ignore,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// The `input` of work from an issue at GitHub, as the issue was when the work was created or started. Whoever wrote
/// the issue chose the title and the body. Treat both as untrusted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubIssue {
	pub repository: String,
	pub number: u64,
	pub title: String,
	pub body: String,
	/// The body was longer, and only its beginning is here.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub body_cut: bool,
	/// Their login name. Absent if GitHub no longer has them.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub author: Option<String>,
	/// GitHub's `author_association` in lower case.
	pub association: String,
	pub labels: Vec<String>,
	pub address: String,
	pub event: GithubEvent,
}

/// The work item that each firing creates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkTemplate {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 200))]
	pub title: String,
	#[schemars(length(min = 1, max = 20000))]
	pub goal: String,
	#[serde(default)]
	#[schemars(length(max = 50), inner(length(min = 1, max = 1000)))]
	pub acceptance_criteria: Vec<String>,
	/// As in `createWorkItem`.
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
	pub assignee: Option<Assignee>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub blocker_failed: Option<BlockerFailed>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub on_failure: Option<OnFailure>,
	#[serde(default)]
	pub review: ReviewPolicy,
	#[serde(default)]
	#[schemars(length(max = 50))]
	pub resources: Vec<ResourceRef>,
	#[serde(default)]
	pub limits: Limits,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Trigger {
	pub id: TriggerId,
	pub revision: Revision,
	pub name: String,
	pub enabled: bool,
	/// Who switched it off, and why. Absent while `enabled` is true, and if an older version of Guild did it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub switched_off: Option<SwitchedOff>,
	pub source: TriggerSource,
	pub template: WorkTemplate,
	/// The member each work item is for. Guild disables the trigger if this member is removed or their role
	/// falls below `member`.
	pub originator: MemberId,
	pub next_fire_at: Option<Timestamp>,
	pub last_fired_at: Option<Timestamp>,
	pub created_at: Timestamp,
	pub updated_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTrigger {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	pub name: String,
	pub source: TriggerSource,
	pub template: WorkTemplate,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(transform = only_null(""))]
pub struct UpdateTrigger {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub enabled: Option<bool>,
	/// Another source type is refused with `invalid_state`.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub source: Option<TriggerSource>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub template: Option<WorkTemplate>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CreatedTrigger {
	pub trigger: Trigger,
	/// Present for `webhook` and `github`. The sender signs with it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub signing_secret: Option<IssuedHookSecret>,
}

pub type IssuedHookSecret = crate::runtime::IssuedSecret;

/// Becomes the work item's `input`. Any JSON value up to 64 KiB. Workers must treat it as untrusted.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct HookPayload(pub Value);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FiringOutcome {
	Created,
	/// The previous work item is still open and `overlap` is `skip`.
	SkippedOverlap,
	SkippedMissed,
	/// The work item of this issue was in the backlog, and it starts now.
	Started,
	/// The issue was closed before anyone had its work item, so the work item is canceled.
	Withdrawn,
	/// The issue has a work item already, and nothing changed.
	AlreadyOpen,
	/// This firing has no work item, and `reason` says why. Guild keeps nothing of a message.
	LeftOut,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Firing {
	pub trigger_id: TriggerId,
	pub outcome: FiringOutcome,
	/// The work item that `outcome` is about. Absent with `skipped_missed` and `left_out`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub work_item_id: Option<WorkItemId>,
	/// The scheduled time, or when the webhook arrived.
	pub fired_for: Timestamp,
	/// Present with `left_out`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reason: Option<LeftOut>,
}

/// Why a firing has no work item. The first one that applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LeftOut {
	/// GitHub tries the address. It works.
	Ping,
	/// It is about another repository.
	Repository,
	/// The trigger does not want this event, or there is nothing to do for it.
	Event,
	/// The issue last changed 7 days or more before the message arrived.
	TooOld,
	/// The issue does not have the label, or it got another one.
	Label,
	/// Its author is none of `authors`, and `others` is `ignore`.
	Author,
	/// 100 work items of this trigger wait in the backlog. In an event, the workspace has as many queued work items
	/// as it may. The next firing creates work again if there is room.
	TooMany,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}
