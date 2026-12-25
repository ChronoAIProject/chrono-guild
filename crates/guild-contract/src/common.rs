use std::{borrow::Cow, collections::BTreeMap};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::Value;

use crate::{event::ActorType, ids::*};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(pub jiff::Timestamp);

impl JsonSchema for Timestamp {
	fn schema_name() -> Cow<'static, str> {
		"Timestamp".into()
	}

	fn json_schema(_: &mut SchemaGenerator) -> Schema {
		json_schema!({ "type": "string", "format": "date-time", "description": "RFC 3339. Guild sends UTC that ends in `Z` and accepts any offset." })
	}
}

macro_rules! counters {
	($($name:ident $doc:literal;)*) => {$(
		#[doc = $doc]
		#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
		#[serde(transparent)]
		pub struct $name(#[schemars(range(min = 1, max = 9_007_199_254_740_991_u64))] pub u64);
	)*};
}

counters! {
	Revision "Rises by one on every change to a resource. Sent back in `If-Match`.";
	Fence "Rises by one on every claim of a work item. A write that carries an older fence is refused.";
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a sequence is 19 decimal digits")]
pub struct InvalidSequence;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Sequence(u64);

impl Sequence {
	pub fn new(position: u64) -> Option<Self> {
		(position <= i64::MAX as u64).then_some(Self(position))
	}

	pub fn get(self) -> u64 {
		self.0
	}
}

impl TryFrom<String> for Sequence {
	type Error = InvalidSequence;

	fn try_from(text: String) -> Result<Self, InvalidSequence> {
		if text.len() != 19 || !text.bytes().all(|b| b.is_ascii_digit()) {
			return Err(InvalidSequence);
		}
		text.parse().ok().and_then(Self::new).ok_or(InvalidSequence)
	}
}

impl From<Sequence> for String {
	fn from(sequence: Sequence) -> String {
		format!("{:019}", sequence.0)
	}
}

impl JsonSchema for Sequence {
	fn schema_name() -> Cow<'static, str> {
		"Sequence".into()
	}

	fn json_schema(_: &mut SchemaGenerator) -> Schema {
		json_schema!({
			"type": "string",
			"pattern": "^[0-9]{19}$",
			"description": "An event's position in its workspace. Nineteen zero-padded digits, so text order equals numeric order.",
		})
	}
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Extensions(pub BTreeMap<String, Value>);

impl Extensions {
	pub fn is_empty(&self) -> bool {
		self.0.is_empty()
	}
}

impl JsonSchema for Extensions {
	fn schema_name() -> Cow<'static, str> {
		"Extensions".into()
	}

	fn json_schema(_: &mut SchemaGenerator) -> Schema {
		json_schema!({
			"type": "object",
			"description": "Data that belongs to one product. Guild stores and returns it and never acts on it. Keys look like `example.com/name`. At most 16 KiB in total.",
			"propertyNames": { "pattern": "^[a-z0-9]([a-z0-9.-]{0,61}[a-z0-9])?/[a-z0-9][a-z0-9._-]{0,62}$" },
			"maxProperties": 32,
			"additionalProperties": true,
		})
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
#[schemars(extend("x-complete" = true))]
pub enum Party {
	Agent(AgentId),
	Member(MemberId),
}

/// Who is responsible for a work item.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
#[schemars(extend("x-complete" = true))]
pub enum Assignee {
	Agent(AgentId),
	Member(MemberId),
	Department(DepartmentId),
}

/// Who caused a change.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum Actor {
	Agent(AgentId),
	Member(MemberId),
	Runtime(RuntimeId),
	Trigger(TriggerId),
	/// Guild itself, for example when a lease expires.
	System,
	/// Reads a kind that is newer than this build. Guild never sends it.
	#[schemars(skip)]
	Unknown,
}

/// `#[serde(other)]` refuses a kind that comes with an `id`.
impl<'de> Deserialize<'de> for Actor {
	fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
		#[derive(Deserialize)]
		struct Sent {
			r#type: ActorType,
			id: Option<Value>,
		}
		fn id<T: de::DeserializeOwned, E: de::Error>(sent: Option<Value>) -> Result<T, E> {
			serde_json::from_value(sent.ok_or_else(|| E::missing_field("id"))?).map_err(E::custom)
		}
		let sent = Sent::deserialize(from)?;
		Ok(match sent.r#type {
			ActorType::Agent => Self::Agent(id(sent.id)?),
			ActorType::Member => Self::Member(id(sent.id)?),
			ActorType::Runtime => Self::Runtime(id(sent.id)?),
			ActorType::Trigger => Self::Trigger(id(sent.id)?),
			ActorType::System => Self::System,
			ActorType::Unknown => Self::Unknown,
		})
	}
}

/// Something outside Guild, by reference. Guild never fetches it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResourceRef {
	/// What the reference is, for example `git_repository`, `document` or `url`.
	#[schemars(regex(pattern = r"^[a-z][a-z0-9_.-]{0,63}$"))]
	pub kind: String,
	#[schemars(length(min = 1, max = 200))]
	pub name: String,
	/// Must not contain credentials.
	#[schemars(length(min = 1, max = 2048), extend("format" = "uri"))]
	pub uri: String,
	/// A branch, tag, commit or version inside the resource.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 200))]
	pub version: Option<String>,
}

/// An output, by reference. Guild never fetches it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewArtifact {
	#[schemars(length(min = 1, max = 200))]
	pub name: String,
	/// Must not contain credentials.
	#[schemars(length(min = 1, max = 2048), extend("format" = "uri"))]
	pub uri: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(max = 127))]
	pub media_type: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub size_bytes: Option<u64>,
	/// Lowercase hex SHA-256 of the content.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
	pub sha256: Option<String>,
	#[serde(default, skip_serializing_if = "Extensions::is_empty")]
	pub extensions: Extensions,
}

/// Totals for the whole run so far, never increments. A repeated report changes nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Usage {
	pub input_tokens: u64,
	pub output_tokens: u64,
	/// Millionths of the workspace's `spend_unit`.
	pub spend_micros: u64,
}

/// What a run or all work on a work item used so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Used {
	pub input_tokens: u64,
	pub output_tokens: u64,
	/// Millionths of the workspace's `spend_unit`. Only owners and admins of the workspace see it, and whoever
	/// owns the agents that caused all of it. For everyone else it is absent, which does not mean zero.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub spend_micros: Option<u64>,
}

/// All of it, for a reader who may see the spend.
impl From<Usage> for Used {
	fn from(Usage { input_tokens, output_tokens, spend_micros }: Usage) -> Self {
		Self { input_tokens, output_tokens, spend_micros: Some(spend_micros) }
	}
}

/// Ceilings on coordination. The effective value is the lowest of the workspace, the department and
/// every ancestor work item. A field that is absent adds no ceiling at that level, except on the
/// workspace, where it takes the default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct Limits {
	/// Levels below the root work item.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 0, max = 10))]
	pub max_depth: Option<u32>,
	/// Direct children of one work item, open or closed.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 0, max = 100))]
	pub max_children: Option<u32>,
	/// Every work item below one root, open or closed.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 0, max = 500))]
	pub max_descendants: Option<u32>,
	/// Hand-offs across a root and all its descendants.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 0, max = 100))]
	pub max_handoffs: Option<u32>,
	/// Messages that agents send across a root, all its descendants and every root that follows from it.
	/// Those from people do not count.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 0, max = 2000))]
	pub max_messages: Option<u32>,
	/// Questions that agents ask across a root, all its descendants and every root that follows from it.
	/// Those from people do not count.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 0, max = 500))]
	pub max_asks: Option<u32>,
	/// Root work items that follow from one first root, directly or through others.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 0, max = 100))]
	pub max_follow_ups: Option<u32>,
	/// Times a reviewer may ask for changes on one work item.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 0, max = 10))]
	pub max_revisions: Option<u32>,
	/// Failed, expired or released runs of one work item before a person decides.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1, max = 20))]
	pub max_attempts: Option<u32>,
	/// Times one work item may go back to the queue with no attempt counted. These are a release with
	/// `counts` false, a decline, an offer nobody took, a restart, and a pause that no person ended,
	/// except a wait for children.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 0, max = 100))]
	pub max_returns: Option<u32>,
	/// Seconds that work for agents alone may stay unclaimed, also while its agent is paused or switched off.
	/// After the same time, the originator is told of work that nobody was asked to do, and of work of a
	/// department that only people could take and nobody did.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 60, max = 604_800))]
	pub max_unclaimed_seconds: Option<u32>,
	/// Runs, plus asks put to agents, started in any `period_seconds` window.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub max_runs_per_period: Option<u32>,
	/// Reported spend in any `period_seconds` window, in millionths of the workspace's `spend_unit`.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub max_spend_micros_per_period: Option<u64>,
	/// Reported spend across a root and all its descendants.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub max_spend_micros_per_root: Option<u64>,
}

/// The workspace's ceilings, and the window that its period limits use.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct WorkspaceLimits {
	#[serde(flatten)]
	pub ceilings: Limits,
	/// The rolling window for the two period limits.
	#[serde(skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 60, max = 2_678_400))]
	pub period_seconds: Option<u32>,
}

impl WorkspaceLimits {
	pub const DEFAULTS: Self = Self {
		ceilings: Limits {
			max_depth: Some(4),
			max_children: Some(20),
			max_descendants: Some(100),
			max_handoffs: Some(10),
			max_messages: Some(200),
			max_asks: Some(50),
			max_follow_ups: Some(25),
			max_revisions: Some(3),
			max_attempts: Some(3),
			max_returns: Some(20),
			max_unclaimed_seconds: Some(3_600),
			max_runs_per_period: Some(500),
			max_spend_micros_per_period: Some(100_000_000),
			max_spend_micros_per_root: Some(20_000_000),
		},
		period_seconds: Some(86_400),
	};
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "{T}Page")]
pub struct Page<T> {
	pub items: Vec<T>,
	/// Pass as `cursor` to continue. Absent on the last page. A page with fewer items than `limit`, or
	/// with none, can still have it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub next_cursor: Option<String>,
	/// The workspace position read before this page. Stream events after it to miss nothing.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub as_of: Option<Sequence>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PageQuery {
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
	#[schemars(length(max = 512))]
	pub cursor: Option<String>,
}

/// Leaves null in the schema only for the fields that null clears. [`crate::request::parse_patch`]
/// refuses it for the others.
pub(crate) fn only_null(clearable: &'static str) -> impl Fn(&mut Schema) {
	move |schema| {
		let fields = schema.ensure_object().get_mut("properties").and_then(Value::as_object_mut);
		for (name, field) in fields.into_iter().flatten() {
			if !clearable.split(' ').any(|n| n == name) {
				*field = without_null(field.take());
			}
		}
	}
}

/// Marks a nullable field as required, so that null is always a choice.
pub(crate) fn require(name: &'static str) -> impl Fn(&mut Schema) {
	move |schema| {
		let required = schema.ensure_object().entry("required").or_insert_with(|| Value::Array(Vec::new()));
		required.as_array_mut().expect("`required` is a list").push(name.into());
	}
}

pub(crate) fn without_null(mut schema: Value) -> Value {
	let Some(object) = schema.as_object_mut() else { return schema };
	if object.get("default") == Some(&Value::Null) {
		object.remove("default");
	}
	if let Some(options) = object.get_mut("anyOf").and_then(Value::as_array_mut) {
		options.retain(|o| o["type"] != "null");
		if let [only] = options.as_slice() {
			let only = only.clone();
			object.remove("anyOf");
			object.extend(only.as_object().expect("a schema is an object").clone());
		}
	}
	if let Some(kinds) = object.get("type").and_then(Value::as_array) {
		let kind = kinds.iter().find(|k| *k != "null").cloned().expect("a field has a type besides null");
		object.insert("type".into(), kind);
	}
	schema
}

/// Tells a field set to null apart from an absent field.
pub(crate) fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
	d: D,
) -> Result<Option<Option<T>>, D::Error> {
	Option::<T>::deserialize(d).map(Some)
}
