//! What a workspace used over time.

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use crate::{
	common::Timestamp,
	ids::{AskId, RunId},
};

/// The most days that one question may cover.
pub const MOST_USAGE_DAYS: i64 = 92;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Date(pub jiff::civil::Date);

impl JsonSchema for Date {
	fn schema_name() -> Cow<'static, str> {
		"Date".into()
	}

	fn json_schema(_: &mut SchemaGenerator) -> Schema {
		json_schema!({ "type": "string", "format": "date", "description": "A day in UTC, such as `2026-12-24`." })
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageBy {
	/// One row for the whole workspace.
	Workspace,
	/// Work without a department is in no row.
	Department,
	/// A root and all work below it. Questions to the coordinator are in no row.
	Root,
	/// What people did themselves is in no row.
	Agent,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UsageQuery {
	pub by: UsageBy,
	/// The first day.
	pub from: Date,
	/// The last day, which counts too. At most 92 days in all.
	pub to: Date,
	/// Only the row with this id.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(regex(pattern = r"^[a-z]{3}_[0-7][0-9a-hjkmnp-tv-z]{25}$"))]
	pub id: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 512))]
	pub cursor: Option<String>,
}

/// What was used on the days asked for. Each day begins at midnight UTC, so this is not the same as a rolling
/// period of a limit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageReport {
	/// Rows in the order of their ids. Something that used nothing on these days has none.
	pub items: Vec<UsageRow>,
	/// Use before this moment is not in the numbers.
	pub counted_since: Timestamp,
	/// Pass as `cursor` to continue. Only its absence says that this was the last page.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsageRow {
	/// The workspace, department, work item or agent.
	pub id: String,
	/// Its name or title now.
	pub name: String,
	/// The key of a root.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub key: Option<String>,
	/// Runs, and asks that started an agent, as the limits count them.
	pub runs: u64,
	/// How many of `runs` are of an agent and have reported no spend. Their cost is not known, so
	/// `spend_micros` can be too low.
	pub runs_of_unknown_cost: u64,
	pub input_tokens: u64,
	pub output_tokens: u64,
	/// Millionths of the workspace's `spend_unit`. Absent if you may not see all of it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub spend_micros: Option<u64>,
}

/// What the spend belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum SpendOn {
	Run(RunId),
	/// An answer that an agent gave without a run.
	Ask(AskId),
}

/// Send the newest total again until you get an answer. One that is not above the last one changes nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReportSpend {
	pub on: SpendOn,
	/// The NyxID subject that you charged. It must be whoever owned the agent when the run was claimed or the
	/// question was put to the agent. For an agent of the workspace, it is whoever the workspace belonged to then.
	#[schemars(length(min = 1, max = 200))]
	pub payer: String,
	/// All spend so far, in millionths of the workspace's `spend_unit`.
	pub spend_micros: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpendReported {
	/// The highest total that Guild has from you.
	pub spend_micros: u64,
}
