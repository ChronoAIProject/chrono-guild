use std::{borrow::Cow, collections::BTreeMap};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
	ask::StopReason,
	common::{Actor, Assignee, Party, Revision, Timestamp},
	ids::*,
	org::Lifecycle,
	values::ExpectedValue,
	work::Priority,
};

macro_rules! growing_enum {
	($name:ident { $($value:ident),+ }) => {
		#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
		#[serde(rename_all = "snake_case")]
		pub enum $name {
			$($value,)+
			#[serde(other)]
			#[schemars(skip)]
			Unknown,
		}
	};
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Contract {
	pub id: ContractId,
	pub workspace_id: WorkspaceId,
	pub revision: Revision,
	pub name: String,
	pub state: Lifecycle,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub built_in: Option<String>,
	pub newest_version: u32,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub approved_version: Option<u32>,
	pub created_by: Actor,
	pub created_at: Timestamp,
	pub updated_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BuiltInContract {
	pub key: String,
	pub name: String,
	/// What this version of the workflow does.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub description: Option<String>,
	/// Key of the preceding built-in version of this workflow.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub replaces: Option<String>,
	pub version: ContractVersion,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContractVersion {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub contract_id: Option<ContractId>,
	pub number: u32,
	/// SHA-256 of both source files.
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub hash: String,
	pub state: VersionState,
	pub outline: Outline,
	pub promises: Vec<Promise>,
	/// True only when there is at least one promise and all have proofs.
	pub proven: bool,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub build: Option<BuildRecord>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub problems: Vec<Problem>,
	#[schemars(length(max = 2))]
	pub examples: Vec<Example>,
	/// Only in `getContractVersion`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub source: Option<Source>,
	pub published_by: Actor,
	pub published_at: Timestamp,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub approval: Option<Approval>,
}

growing_enum!(VersionState { Submitted, Built, Refused });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Promise {
	#[schemars(length(min = 1, max = 64), regex(pattern = "^[a-z0-9_]+$"))]
	pub id: String,
	#[schemars(length(max = 300))]
	pub text: String,
	pub proven: bool,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reason: Option<PromiseReason>,
}

growing_enum!(PromiseReason { AuthorRule, NoProof });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BuildRecord {
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub source_sha256: String,
	/// SHA-256 of the files the prover checked, including the library, generated tables and wrappers, and author’s file.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub logic_sha256: Option<String>,
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub module_sha256: String,
	#[schemars(length(max = 100))]
	pub compiler: String,
	#[schemars(length(max = 100))]
	pub verus: String,
	#[schemars(length(max = 100))]
	pub library: String,
	pub built_by: Actor,
	pub built_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "ContractProblem")]
pub struct Problem {
	pub file: String,
	pub line: u32,
	pub column: u32,
	#[schemars(length(max = 2000))]
	pub text: String,
}

/// At most 96 KiB together, of which the outline takes at most 32 KiB.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Source {
	#[schemars(length(max = 32768))]
	pub outline: String,
	#[schemars(length(max = 98304))]
	pub rust: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Example {
	pub example: ExampleKind,
	pub needs: BTreeMap<String, Value>,
	pub graph: ContractGraph,
}

growing_enum!(ExampleKind { AllGood, ChangesOnce });

/// The position of each need, role, step and state gives its number in the module.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Outline {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 200))]
	pub name: String,
	pub needs: Vec<Need>,
	pub roles: Vec<RoleOutline>,
	pub limits: ContractLimits,
	pub steps: Vec<StepOutline>,
	pub states: Vec<StateOutline>,
	#[schemars(inner(length(min = 1, max = 56), regex(pattern = "^[A-Za-z0-9_.-]+$")))]
	pub commands: Vec<String>,
	/// Selects the library blocks for a reviewed plan and two stages of checks.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reviewed: Option<Reviewed>,
}

impl Outline {
	pub fn library_phase<'a>(&self, state: &'a StateOutline) -> Option<&'a str> {
		let phase = state.phase.as_deref().unwrap_or(&state.name);
		if self.reviewed.as_ref().is_some_and(|r| {
			matches!(phase, "Challenging" | "Reviewing" | "Trying" | "Draining")
				|| r.plan_input.is_some() && matches!(phase, "PlanDecision" | "RiskChecks" | "Judging")
		}) {
			Some(phase)
		} else {
			state.library_phase()
		}
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Reviewed {
	pub replans: u32,
	pub repairs: u32,
	/// Name of the required yes/no input that asks for a vote.
	#[schemars(length(min = 1, max = 64), regex(pattern = "^[A-Za-z0-9_.-]+$"))]
	pub vote_input: String,
	/// Required yes/no input for a person to confirm the plan. Set with delegate_input and replan_choice.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 64), regex(pattern = "^[A-Za-z0-9_.-]+$"))]
	pub plan_input: Option<String>,
	/// Required yes/no input for a judge to decide risks after the data check passes.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 64), regex(pattern = "^[A-Za-z0-9_.-]+$"))]
	pub delegate_input: Option<String>,
	/// Exact option in PlanDecision that requests a new plan.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 200))]
	pub replan_choice: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Need {
	#[schemars(length(min = 1, max = 64), regex(pattern = "^[A-Za-z0-9_.-]+$"))]
	pub name: String,
	#[serde(rename = "type")]
	pub kind: NeedType,
	pub required: bool,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 500))]
	pub about: Option<String>,
	/// Only for `choice`.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(length(max = 50), inner(length(min = 1, max = 200)))]
	pub choices: Vec<String>,
}

growing_enum!(NeedType { Text, Number, YesNo, Choice, Url, Commit });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RoleOutline {
	#[schemars(length(min = 1, max = 64), regex(pattern = "^[a-z0-9_]+$"))]
	pub name: String,
	#[schemars(length(max = 500))]
	pub about: String,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(inner(length(min = 1, max = 64), regex(pattern = "^[a-z0-9_]+$")))]
	pub never: Vec<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub apart: Option<Apart>,
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub person: bool,
}

growing_enum!(Apart { Owners });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContractLimits {
	#[schemars(range(min = 1, max = 200))]
	pub steps: u32,
	#[schemars(range(min = 1, max = 20))]
	pub at_once: u32,
	#[schemars(range(min = 1, max = 30))]
	pub days: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StepOutline {
	#[schemars(range(min = 1))]
	pub number: u32,
	pub kind: StepKind,
	#[schemars(length(max = 200))]
	pub name: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 64), regex(pattern = "^[a-z0-9_]+$"))]
	pub role: Option<String>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(length(max = 30))]
	pub gives: Vec<ExpectedValue>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 56), regex(pattern = "^[A-Za-z0-9_.-]+$"))]
	pub run: Option<String>,
	/// Only for a check. Passing also requires a nonblank report from the command.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub report: bool,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(length(max = 10), inner(length(min = 1, max = 200)))]
	pub options: Vec<String>,
	/// Only for `decide`: the option that lets the work go on, word for word one of `options`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 200))]
	pub release: Option<String>,
}

pub const CHECK_REPORTS: &str = "check_reports";
pub const MAX_CHECK_REPORT_BYTES: usize = 2048;

growing_enum!(StepKind { Work, Check, Review, Decide });

/// Library blocks that a state can select by phase or by name.
pub const LIBRARY_PHASES: &[&str] = &[
	"Planning",
	"Building",
	"Checking",
	"Repairing",
	"Deciding",
	"Merging",
	"Asking",
	"Done",
	"Stopped",
	"Weighing",
	"Confirming",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StateOutline {
	#[schemars(range(min = 1))]
	pub number: u32,
	#[schemars(length(max = 100))]
	pub name: String,
	/// The library block to use when its name differs from the state’s name.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 100))]
	pub phase: Option<String>,
	#[schemars(inner(range(min = 1)))]
	pub steps: Vec<u32>,
	pub next: Vec<Follow>,
}

impl StateOutline {
	pub fn library_phase(&self) -> Option<&str> {
		let phase = self.phase.as_deref().unwrap_or(&self.name);
		LIBRARY_PHASES.contains(&phase).then_some(phase)
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Follow {
	#[schemars(range(min = 1))]
	pub to: u32,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 200))]
	pub when: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Approval {
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub hash: String,
	#[schemars(extend("propertyNames" = {"pattern": "^[a-z0-9_]{1,64}$"}))]
	pub roles: BTreeMap<String, Assignee>,
	#[schemars(extend("propertyNames" = {"pattern": "^[A-Za-z0-9_.-]{1,56}$"}))]
	pub checks: BTreeMap<String, AgentId>,
	pub approved_by: MemberId,
	pub approved_at: Timestamp,
	pub revision: Revision,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveContract {
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub hash: String,
	#[schemars(extend("propertyNames" = {"pattern": "^[a-z0-9_]{1,64}$"}))]
	pub roles: BTreeMap<String, Assignee>,
	#[schemars(extend("propertyNames" = {"pattern": "^[A-Za-z0-9_.-]{1,56}$"}))]
	pub checks: BTreeMap<String, AgentId>,
}

pub const MAX_OUTLINE_BYTES: usize = 32 * 1024;
pub const MAX_CONTRACT_BYTES: usize = 96 * 1024;

/// Choose a built-in contract or send both files.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum CreateContract {
	BuiltIn { built_in: String },
	Source { outline: String, source: String },
}

impl JsonSchema for CreateContract {
	fn schema_name() -> Cow<'static, str> {
		"CreateContract".into()
	}

	// The compatibility checker cannot tell two untagged object variants apart.
	fn json_schema(_: &mut SchemaGenerator) -> Schema {
		json_schema!({
			"type": "object",
			"description": "Send `built_in` alone or `outline` and `source` together. Guild refuses an empty object, either file alone, or any file with `built_in`. The UTF-8 outline takes at most 32,768 bytes and the two files together at most 98,304 bytes.",
			"additionalProperties": false,
			"properties": {
				"built_in": { "type": "string", "minLength": 1, "maxLength": 64, "pattern": "^[a-z0-9_][a-z0-9_-]*$" },
				"outline": { "type": "string", "x-max-bytes": MAX_OUTLINE_BYTES },
				"source": { "type": "string", "x-max-bytes": MAX_CONTRACT_BYTES }
			}
		})
	}
}

pub type PublishContractVersion = CreateContract;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartContract {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1))]
	pub version: Option<u32>,
	pub needs: BTreeMap<String, Value>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 200))]
	pub title: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub department_id: Option<DepartmentId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub project_id: Option<ProjectId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub priority: Option<Priority>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(length(max = 20), inner(length(min = 1, max = 50)))]
	pub labels: Vec<String>,
	/// The same rule as in `createWorkItem` for a root.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 128))]
	pub originator_subject: Option<String>,
	/// The same rule as in `createWorkItem`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 200))]
	pub creator_ref: Option<String>,
	/// The same rule as in `createWorkItem` for a root.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub follows_id: Option<WorkItemId>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ContractQuery {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub state: Option<Lifecycle>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 200))]
	pub q: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 512))]
	pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContractRun {
	pub work_item_id: WorkItemId,
	pub contract_id: ContractId,
	pub version: u32,
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub hash: String,
	pub state: ContractRunState,
	pub head: Head,
	pub steps: StepCounts,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ordered_in: Option<u32>,
	pub started_by: Actor,
	pub started_at: Timestamp,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ended_at: Option<Timestamp>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ended: Option<ContractEnd>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContractEnd {
	pub reason: ContractEndReason,
	/// Only for `work_limit`. One of `depth`, `children` or `descendants`.
	/// Runs that ended before this field was added omit it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub limit: Option<StopReason>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub code: Option<InvalidTurnCode>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub detail: Option<String>,
}

growing_enum!(ContractEndReason {
	Contract,
	Closed,
	AssigneeGone,
	AccessLost,
	OrderRefused,
	InvalidTurn,
	WorkLimit,
	TimeLimit
});
growing_enum!(InvalidTurnCode { TooMuchComputing, TooMuchMemory, StepNotAllowed });

growing_enum!(ContractRunState { Running, Stopped, Done, Failed, Canceled });

/// The output of a delegated contract run that stopped, as returned by `getWorkItem`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoppedResult {
	pub open_points: Vec<OpenPoint>,
	pub merges: Vec<StoppedOrder>,
	/// True when the caller cannot see every step.
	pub partial: bool,
	/// Number of entries left out to keep the output within 64 KiB.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub omitted: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OpenPoint {
	pub reason: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 500))]
	pub findings: Option<String>,
	/// Present with `findings`. True if Guild shortened them.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cut: Option<bool>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(extend("x-max-bytes" = MAX_CHECK_REPORT_BYTES))]
	pub report: Option<String>,
	#[serde(flatten)]
	pub source: StoppedOrder,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoppedOrder {
	pub step: String,
	pub order: u32,
	pub key: String,
	pub work_item_id: WorkItemId,
	/// Path to the work item.
	pub item: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub run_id: Option<RunId>,
	/// Path to the run log when there is a run.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub log: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub commit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Head {
	pub number: u64,
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub hash: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StepCounts {
	pub ordered: u32,
	pub open: u32,
	pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkItemContract {
	pub contract_id: ContractId,
	pub version: u32,
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub hash: String,
	pub state: ContractRunState,
	pub head: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkItemStep {
	pub run_item_id: WorkItemId,
	/// The order number in the run.
	pub number: u32,
	/// The step number in the outline.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1))]
	pub step: Option<u32>,
	/// The contract version that gave this order.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1))]
	pub version: Option<u32>,
	pub kind: StepKind,
	#[schemars(length(max = 200))]
	pub name: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 64), regex(pattern = "^[a-z0-9_]+$"))]
	pub role: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveContractRun {
	#[schemars(range(min = 1))]
	pub to_version: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ContractGraph {
	pub contract: GraphContract,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub run: Option<GraphRun>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub example: Option<ExampleKind>,
	pub partial: bool,
	pub nodes: Vec<GraphNode>,
	pub edges: Vec<GraphEdge>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GraphContract {
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub id: Option<ContractId>,
	pub version: u32,
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub hash: String,
	pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GraphRun {
	pub work_item_id: WorkItemId,
	pub state: ContractRunState,
	pub head: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GraphNode {
	pub id: String,
	/// The order number in the run, or zero for the start.
	pub number: u32,
	/// The step number in the outline. Absent at the start and end.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1))]
	pub step: Option<u32>,
	/// The contract version that gave this order.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1))]
	pub version: Option<u32>,
	pub kind: NodeKind,
	pub name: String,
	pub wave: u32,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ordered_in: Option<u32>,
	pub state: NodeState,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub outcome: Option<NodeOutcome>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 64), regex(pattern = "^[a-z0-9_]+$"))]
	pub role: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub who: Option<Party>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub waits_for: Option<WaitReason>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub work_item_id: Option<WorkItemId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub key: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ask_id: Option<AskId>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(length(max = 10), inner(length(min = 1, max = 200)))]
	pub options: Vec<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub subject: Option<NodeSubject>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub evidence: Option<Evidence>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub replaced_by: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub started_at: Option<Timestamp>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ended_at: Option<Timestamp>,
}

growing_enum!(NodeKind { Start, Work, Check, Review, Decide, End });

growing_enum!(NodeState { Planned, Pending, Queued, Working, Waiting, InReview, Done, Failed, Canceled, Stale });

growing_enum!(NodeOutcome { Passed, Failed, Approved, Changes, Chosen, Done, Canceled });

growing_enum!(WaitReason { Blocked, Capacity, Limit, Unrouted, NotBefore, Stopped, Person, Decision, Place });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NodeSubject {
	pub of: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub digest: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub commit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Evidence {
	Work {
		values: BTreeMap<String, Value>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		run_id: Option<RunId>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		by: Option<Party>,
	},
	Check {
		command: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
		argv_sha256: Option<String>,
		exit_code: u32,
		/// Only true if the agent stopped the command at its time limit. Exit code 124 alone does not imply a timeout.
		#[serde(default, skip_serializing_if = "std::ops::Not::not")]
		timed_out: bool,
		duration_ms: u64,
		/// Over the raw bytes of standard output and standard error in the order they arrived.
		#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
		output_sha256: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		output_bytes: Option<u64>,
		/// The full id of the commit that the command ended on. Absent if it ran outside a repository.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[schemars(regex(pattern = "^([0-9a-f]{40}|[0-9a-f]{64})$"))]
		commit: Option<String>,
		/// Up to 2,048 bytes of UTF-8 from the command, including on failure.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[schemars(extend("x-max-bytes" = MAX_CHECK_REPORT_BYTES))]
		report: Option<String>,
		/// Why a required report check failed, including a timeout or nonzero exit when the report is missing.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		reason: Option<String>,
		passed: bool,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		run_id: Option<RunId>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		by: Option<Party>,
	},
	Review {
		approved: bool,
		#[schemars(length(max = 500))]
		findings: String,
		cut: bool,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		by: Option<Party>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		run_id: Option<RunId>,
	},
	Decide {
		choice: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		by: Option<Party>,
		at: Timestamp,
	},
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GraphEdge {
	pub from: String,
	pub to: String,
	pub kind: EdgeKind,
}

growing_enum!(EdgeKind { Result, After, Order });

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChainEntry {
	pub number: u64,
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub prev: String,
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub contract: String,
	pub kind: ChainKind,
	pub at: Timestamp,
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub body_sha256: String,
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub hash: String,
	/// Always an object. Absent only after erasure.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub body: Option<BTreeMap<String, Value>>,
	/// Current evidence for a visible child. Outside the hashed body and absent after erasure.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub evidence: Option<Evidence>,
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub erased: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChainKind {
	Started,
	Event,
	Turn,
	Moved,
	Stopped,
	Continued,
	Ended,
	/// The entry hash includes the exact text of the kind.
	#[serde(untagged)]
	#[schemars(skip, !untagged)]
	Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Verification {
	pub ok: bool,
	pub head: Head,
	pub entries: Vec<VerifiedEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VerifiedEntry {
	pub number: u64,
	pub result: VerificationResult,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub problem: Option<String>,
}

growing_enum!(VerificationResult { Follows, Differs, Erased });
