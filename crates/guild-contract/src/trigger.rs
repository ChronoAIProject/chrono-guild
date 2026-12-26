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
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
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
	/// Present for a webhook. The sender signs with it.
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
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Firing {
	pub trigger_id: TriggerId,
	pub outcome: FiringOutcome,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub work_item_id: Option<WorkItemId>,
	/// The scheduled time, or when the webhook arrived.
	pub fired_for: Timestamp,
}
