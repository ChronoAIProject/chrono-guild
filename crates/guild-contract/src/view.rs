//! Reads that show a whole picture in one call: who is in a workspace, and one tree of work.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
	ask::PassReason,
	common::*,
	event::AskKind,
	ids::*,
	lifecycle::*,
	org::DepartmentRole,
	runtime::{AgentState, MayStart},
	work::{Hold, RunState, UsedUpLimit},
};

/// One page of the departments and agents of a workspace. All departments come before the first agent.
/// Archived ones are left out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Team {
	/// The agent that finds someone for work in no department.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub coordinator: Option<AgentId>,
	pub departments: Vec<TeamDepartment>,
	pub agents: Vec<TeamAgent>,
	/// True if there was too much to look at, and some of `asks`, `works_on` or `department_ids` can be too
	/// short on this page.
	pub partial: bool,
	/// The workspace position read before this page. Stream events after it to miss nothing.
	pub as_of: Sequence,
	/// Pass as `cursor` to continue. Only its absence says that this was the last page.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TeamDepartment {
	pub id: DepartmentId,
	pub revision: Revision,
	pub name: String,
	/// The agent that leads it. `led_by` says it too, and also names a leader that is no agent.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub leader: Option<AgentId>,
	/// Who leads it, as in `getDepartment`. Missing only in an old department that a person led.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub led_by: Option<Leader>,
	/// A person is a member. `getDepartment` says who.
	pub person: bool,
	/// The agents and people in it, with the leader.
	pub member_count: u32,
	/// As in `getDepartment`. Absent if it has none.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub roles: Vec<DepartmentRole>,
	/// Runs the department may have active at once.
	pub max_concurrent_runs: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TeamAgent {
	pub id: AgentId,
	pub revision: Revision,
	pub name: String,
	/// The runtime that runs the agent, so the product that can open a chat with it. With `calls_by_itself`, there is
	/// no such runtime, and no list has this one.
	pub runtime_id: RuntimeId,
	pub runtime_name: String,
	/// The runtime's own lasting id for this agent.
	pub external_id: String,
	pub capabilities: Vec<String>,
	/// As in `listAgents`.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub supports: Vec<String>,
	pub state: AgentState,
	/// Set by the agent's owner or a workspace admin. False stops new offers.
	pub enabled: bool,
	/// True if it calls by itself and no runtime runs it. Then `runtime_name` is empty and `connected` is true, and only
	/// `last_seen_at` and the obstacle `not_listening` say whether it is there. Absent otherwise.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub calls_by_itself: bool,
	/// False if it only gives work, so nobody can choose it.
	#[serde(default = "yes")]
	pub takes_work: bool,
	/// Whether its runtime is connected to the workspace. This is a permission, and does not mean that the
	/// runtime is running. `last_seen_at` and the obstacle `offline` tell about that.
	pub connected: bool,
	/// When a stream of its runtime was last seen open, or a push to it last succeeded, or when it last came with a
	/// key of its own. Absent if the runtime is not connected or none of this ever happened. A runtime with `push`
	/// delivery gets nothing while nothing happens, so an old time alone does not mean that it is away.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub last_seen_at: Option<Timestamp>,
	/// The departments it is in, 10 at most. `department_count` has all. Those that it leads are among them.
	pub department_ids: Vec<DepartmentId>,
	pub department_count: u32,
	pub active_runs: u32,
	pub max_concurrent_runs: u32,
	/// What it works on now, 10 at most. `active_runs` has all. Absent if the caller may not read this work.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub works_on: Option<Vec<TeamWork>>,
	/// How many open asks it has not answered. Absent if the caller may not read them.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub asks: Option<Vec<TeamAsks>>,
	/// Only with `may_start_for`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub may_start: Option<MayStart>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TeamWork {
	pub run_id: RunId,
	pub work_item_id: WorkItemId,
	pub root_id: WorkItemId,
	pub key: String,
	pub title: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TeamAsks {
	pub kind: AskKind,
	pub count: u32,
}

/// One page of a tree of work, in the order of creation. So a parent comes before its parts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkTree {
	pub root_id: WorkItemId,
	pub items: Vec<TreeItem>,
	/// Every agent that `items` name as the assignee, the holder of a run or the one who is asked.
	pub agents: Vec<TreeAgent>,
	/// Blockers of `items` that are in another tree.
	pub outside: Vec<TreeBlocker>,
	/// Work items on this page that the caller may not read.
	pub left_out: u32,
	/// True if there was too much to look at, and an ask, the last run or the details of a blocker can be
	/// missing on this page.
	pub partial: bool,
	/// The workspace position read before this page. Stream events after it to miss nothing.
	pub as_of: Sequence,
	/// Pass as `cursor` to continue. Only its absence says that this was the last page.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TreeItem {
	pub id: WorkItemId,
	pub key: String,
	pub revision: Revision,
	pub title: String,
	pub status: Status,
	/// True when the work is over, whatever `status` says. Absent while it goes on.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub closed: bool,
	/// Reasons a queued work item is not on offer.
	pub holds: Vec<Hold>,
	/// The limit behind `limit` in `holds`, as in the work item.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub used_up_limit: Option<UsedUpLimit>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub parent_id: Option<WorkItemId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub department_id: Option<DepartmentId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub assignee: Option<Assignee>,
	/// The active run, or else the last one.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub last_run: Option<TreeRun>,
	pub blocked_by: Vec<WorkItemId>,
	/// The open ones.
	pub asks: Vec<TreeAsk>,
	/// How often this work item was handed on.
	pub handoffs: u32,
	pub created_at: Timestamp,
	pub updated_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TreeRun {
	pub id: RunId,
	pub holder: Party,
	pub state: RunState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TreeAsk {
	pub id: AskId,
	pub kind: AskKind,
	pub to: Party,
	/// Why it moved, as in the ask itself. Absent if the ask is still where it was put first.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub pass_reason: Option<PassReason>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TreeAgent {
	pub id: AgentId,
	pub name: String,
	/// The runtime that runs the agent, so the product that can open a chat with it. No list has the one of an agent
	/// that calls by itself.
	pub runtime_id: RuntimeId,
	/// The runtime's own lasting id for this agent.
	pub external_id: String,
	pub state: AgentState,
}

/// A blocker in another tree. One that the caller may not read has only its id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TreeBlocker {
	pub id: WorkItemId,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub root_id: Option<WorkItemId>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub key: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub title: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub status: Option<Status>,
	/// True when the work is over, whatever `status` says. Absent while it goes on, and if the caller may not read it.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub closed: bool,
}
