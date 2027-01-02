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

/// The highest number in the contract. Every reader of JSON keeps it exactly, also one that has only doubles.
pub const HIGHEST: u64 = 9_007_199_254_740_991;

/// Stops at [`HIGHEST`].
pub fn plus(one: u64, other: u64) -> u64 {
	one.saturating_add(other).min(HIGHEST)
}

macro_rules! counters {
	($($name:ident $doc:literal;)*) => {$(
		#[doc = $doc]
		#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
		#[serde(transparent)]
		pub struct $name(#[schemars(range(min = 1, max = HIGHEST))] pub u64);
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

/// What a `PATCH` makes of a stored value. Most changes put a new one in its place.
pub trait Change<T> {
	fn on(self, old: &T) -> T;
}

impl<T> Change<T> for T {
	fn on(self, _: &T) -> T {
		self
	}
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Extensions(pub BTreeMap<String, Value>);

impl Extensions {
	/// The highest number of keys.
	pub const MOST: usize = 32;

	pub fn is_empty(&self) -> bool {
		self.0.is_empty()
	}
}

/// A key with null counts as absent, as after an [`UpdateExtensions`].
impl<'de> Deserialize<'de> for Extensions {
	fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
		Ok(UpdateExtensions::deserialize(from)?.on(&Self::default()))
	}
}

/// A change of some keys. Null removes one, and the others stay.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UpdateExtensions(pub BTreeMap<String, Option<Value>>);

impl Change<Extensions> for UpdateExtensions {
	fn on(self, old: &Extensions) -> Extensions {
		let mut all = old.clone();
		for (key, value) in self.0 {
			match value {
				Some(value) => all.0.insert(key, value),
				None => all.0.remove(&key),
			};
		}
		all
	}
}

impl From<Extensions> for UpdateExtensions {
	fn from(all: Extensions) -> Self {
		Self(all.0.into_iter().map(|(key, value)| (key, Some(value))).collect())
	}
}

fn extensions(about: &str, most: usize) -> Schema {
	json_schema!({
		"type": "object",
		"description": about,
		"propertyNames": { "pattern": "^[a-z0-9]([a-z0-9.-]{0,61}[a-z0-9])?/[a-z0-9][a-z0-9._-]{0,62}$" },
		"maxProperties": most,
		"additionalProperties": true,
	})
}

impl JsonSchema for Extensions {
	fn schema_name() -> Cow<'static, str> {
		"Extensions".into()
	}

	fn json_schema(_: &mut SchemaGenerator) -> Schema {
		extensions(
			"Data that belongs to one product. Guild stores and returns it and never acts on it. Keys look like `example.com/name`. At most 16 KiB in total.",
			Self::MOST,
		)
	}
}

impl JsonSchema for UpdateExtensions {
	fn schema_name() -> Cow<'static, str> {
		"UpdateExtensions".into()
	}

	fn json_schema(_: &mut SchemaGenerator) -> Schema {
		extensions(
			"Changes only the keys that are sent, and null removes one. So the data of other products stays. What is stored then has at most 32 keys and 16 KiB in total.",
			2 * Extensions::MOST,
		)
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
#[schemars(extend("x-complete" = true))]
pub enum Party {
	Agent(AgentId),
	Member(MemberId),
}

/// Who leads a department. It is always an agent or a person, and today always an agent.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum Leader {
	Agent(AgentId),
	/// Reads a kind that is newer than this build. Guild never sends it.
	#[schemars(skip)]
	Unknown,
}

impl Leader {
	pub fn agent(&self) -> Option<&AgentId> {
		match self {
			Self::Agent(id) => Some(id),
			Self::Unknown => None,
		}
	}
}

/// `#[serde(other)]` refuses a kind that comes with an `id`.
impl<'de> Deserialize<'de> for Leader {
	fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
		#[derive(Deserialize)]
		struct Sent {
			r#type: String,
			id: Option<Value>,
		}
		let sent = Sent::deserialize(from)?;
		if sent.r#type != "agent" {
			return Ok(Self::Unknown);
		}
		let id = sent.id.ok_or_else(|| de::Error::missing_field("id"))?;
		serde_json::from_value(id).map(Self::Agent).map_err(de::Error::custom)
	}
}

impl Change<Option<Leader>> for Leader {
	fn on(self, _: &Option<Leader>) -> Option<Leader> {
		Some(self)
	}
}

/// Who is responsible for a work item.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(from = "SentAssignee", into = "SentAssignee")]
pub enum Assignee {
	Agent(AgentId),
	Member(MemberId),
	Department {
		id: DepartmentId,
		/// Only whoever has this role there or in a department below may take the work. None means everyone in it.
		role: Option<String>,
	},
}

impl From<DepartmentId> for Assignee {
	fn from(id: DepartmentId) -> Self {
		Self::Department { id, role: None }
	}
}

/// Who is responsible for a work item.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
#[schemars(rename = "Assignee", extend("x-complete" = true))]
enum SentAssignee {
	Agent {
		id: AgentId,
	},
	Member {
		id: MemberId,
	},
	Department {
		id: DepartmentId,
		/// The name of a role in this department or in one below it. A department is below another one if its `leader` is
		/// a member there. Only whoever has the role gets the work. Without it, this whole department does, and none
		/// below.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[schemars(length(min = 1, max = 100))]
		role: Option<String>,
	},
}

impl From<SentAssignee> for Assignee {
	fn from(sent: SentAssignee) -> Self {
		match sent {
			SentAssignee::Agent { id } => Self::Agent(id),
			SentAssignee::Member { id } => Self::Member(id),
			SentAssignee::Department { id, role } => Self::Department { id, role },
		}
	}
}

impl From<Assignee> for SentAssignee {
	fn from(assignee: Assignee) -> Self {
		match assignee {
			Assignee::Agent(id) => Self::Agent { id },
			Assignee::Member(id) => Self::Member { id },
			Assignee::Department { id, role } => Self::Department { id, role },
		}
	}
}

/// The value of a field that older versions do not send.
pub(crate) fn yes() -> bool {
	true
}

/// Who takes part in the conversation on a work item without holding it. A department stands for its agents.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum Participant {
	Agent(AgentId),
	Department(DepartmentId),
	/// Reads a kind that is newer than this build. Guild never sends it.
	#[schemars(skip)]
	Unknown,
}

/// `#[serde(other)]` refuses a kind that comes with an `id`.
impl<'de> Deserialize<'de> for Participant {
	fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
		#[derive(Deserialize)]
		struct Sent {
			r#type: String,
			id: Option<Value>,
		}
		let sent = Sent::deserialize(from)?;
		let id = || sent.id.ok_or_else(|| de::Error::missing_field("id"));
		match sent.r#type.as_str() {
			"agent" => serde_json::from_value(id()?).map(Self::Agent).map_err(de::Error::custom),
			"department" => serde_json::from_value(id()?).map(Self::Department).map_err(de::Error::custom),
			_ => Ok(Self::Unknown),
		}
	}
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

/// What is wrong with a name, a title or a label. Guild refuses a new one with such a problem. None if it is fine.
///
/// It is one line, and has at least one character that people can see.
pub fn name_problem(name: &str) -> Option<&'static str> {
	if name.contains(breaks_a_line) {
		return Some("must be one line without control characters");
	}
	name.chars().all(is_invisible).then_some("must have a character that people can see")
}

/// Whether a name must not have this character. A program that makes a name from a longer text can cut it there.
pub fn breaks_a_line(c: char) -> bool {
	c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// Blanks, and all that Unicode calls "default ignorable".
fn is_invisible(c: char) -> bool {
	c.is_whitespace()
		|| matches!(c,
			'\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}'
			| '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
			| '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
			| '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
			| '\u{e0000}'..='\u{e0fff}')
}

/// Something outside Guild, by reference. Guild never fetches it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ResourceRef {
	/// What the reference is, for example `git_repository`, `document` or `url`.
	#[schemars(regex(pattern = r"^[a-z][a-z0-9_.-]{0,63}$"))]
	pub kind: String,
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 200))]
	pub name: String,
	/// Must not contain credentials, and its scheme must not be `javascript`, `data`, `vbscript` or `blob`.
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
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 200))]
	pub name: String,
	/// Must not contain credentials, and its scheme must not be `javascript`, `data`, `vbscript` or `blob`.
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

/// Totals for the whole run so far, never increments. A repeated report changes nothing. Every sum in Guild stops
/// at the highest number that a field allows.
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
	/// How many runs in these totals are of an agent and have reported no spend, as in `UsageRow`. An ask that
	/// started an agent counts as a run. While it is above zero, `spend_micros` can be too low, and a `spend_micros`
	/// of 0 does not mean that the work was free. Everyone who can read the work item sees it.
	///
	/// Absent if Guild has not counted it here, which never means zero. That is so for a work item from before
	/// version 1.0.0-draft.10, and for a run, where `spend_source` says it.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub runs_of_unknown_cost: Option<u64>,
}

/// All of it, for a reader who may see the spend.
impl From<Usage> for Used {
	fn from(Usage { input_tokens, output_tokens, spend_micros }: Usage) -> Self {
		Self { input_tokens, output_tokens, spend_micros: Some(spend_micros), runs_of_unknown_cost: None }
	}
}

/// Each ceiling once, for the value that is stored and for a change of it.
macro_rules! ceilings {
	($($(#[$about:meta])* $name:ident: $number:ty,)*) => {
		/// Ceilings on coordination. The effective value is the lowest of the workspace, the department and
		/// every ancestor work item. A field that is absent adds no ceiling at that level, except on the
		/// workspace, where it takes the default.
		#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
		#[serde(default)]
		pub struct Limits {
			$($(#[$about])* #[serde(skip_serializing_if = "Option::is_none")] pub $name: Option<$number>,)*
		}

		/// Changes only the ceilings that are sent. Null takes one away at this level, and the workspace then has
		/// the default.
		#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
		#[serde(default)]
		pub struct UpdateLimits {
			$(
				$(#[$about])*
				#[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
				pub $name: Option<Option<$number>>,
			)*
		}

		impl Change<Limits> for UpdateLimits {
			fn on(self, old: &Limits) -> Limits {
				Limits { $($name: self.$name.unwrap_or(old.$name),)* }
			}
		}

		/// Sets the ceilings that are there and leaves the others.
		impl From<Limits> for UpdateLimits {
			fn from(new: Limits) -> Self {
				Self { $($name: new.$name.map(Some),)* }
			}
		}
	};
}

ceilings! {
	/// Levels below the root work item.
	#[schemars(range(min = 0, max = 10))]
	max_depth: u32,
	/// Direct children of one work item, open or closed.
	#[schemars(range(min = 0, max = 100))]
	max_children: u32,
	/// Every work item below one root, open or closed.
	#[schemars(range(min = 0, max = 500))]
	max_descendants: u32,
	/// Hand-offs across a root and all its descendants.
	#[schemars(range(min = 0, max = 100))]
	max_handoffs: u32,
	/// Messages that agents send across a root, all its descendants and every root that follows from it.
	/// Those from people do not count.
	#[schemars(range(min = 0, max = 2000))]
	max_messages: u32,
	/// Questions that agents ask across a root, all its descendants and every root that follows from it.
	/// Those from people do not count.
	#[schemars(range(min = 0, max = 500))]
	max_asks: u32,
	/// Root work items that follow from one first root, directly or through others.
	#[schemars(range(min = 0, max = 100))]
	max_follow_ups: u32,
	/// Times a reviewer may ask for changes on one work item.
	#[schemars(range(min = 0, max = 10))]
	max_revisions: u32,
	/// Failed, expired or released runs of one work item before a person decides.
	#[schemars(range(min = 1, max = 20))]
	max_attempts: u32,
	/// Times one work item may go back to the queue with no attempt counted. These are a release with
	/// `counts` false, a decline, an offer nobody took, a restart of an active run and a pause that
	/// no person ended, except a wait for children. A message with `restart` that ends a time pause
	/// counts unless a signed-in person sent it.
	#[schemars(range(min = 0, max = 100))]
	max_returns: u32,
	/// Seconds that work for agents alone may stay unclaimed, also while its agent is paused or switched off.
	/// After the same time, the originator is told of work that nobody was asked to do, and of work of a
	/// department that only people could take and nobody did.
	#[schemars(range(min = 60, max = 604_800))]
	max_unclaimed_seconds: u32,
	/// Runs, plus asks put to agents, started in any `period_seconds` window.
	max_runs_per_period: u32,
	/// Reported spend in any `period_seconds` window, in millionths of the workspace's `spend_unit`.
	max_spend_micros_per_period: u64,
	/// Reported spend across a root and all its descendants.
	max_spend_micros_per_root: u64,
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

/// Changes only the limits that are sent. Null puts one back to its default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct UpdateWorkspaceLimits {
	#[serde(flatten)]
	pub ceilings: UpdateLimits,
	/// The rolling window for the two period limits.
	#[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 60, max = 2_678_400))]
	pub period_seconds: Option<Option<u32>>,
}

impl Change<WorkspaceLimits> for UpdateWorkspaceLimits {
	fn on(self, old: &WorkspaceLimits) -> WorkspaceLimits {
		WorkspaceLimits {
			ceilings: self.ceilings.on(&old.ceilings),
			period_seconds: self.period_seconds.unwrap_or(old.period_seconds),
		}
	}
}

/// Sets the limits that are there and leaves the others.
impl From<WorkspaceLimits> for UpdateWorkspaceLimits {
	fn from(WorkspaceLimits { ceilings, period_seconds }: WorkspaceLimits) -> Self {
		Self { ceilings: ceilings.into(), period_seconds: period_seconds.map(Some) }
	}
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

/// For a list of things that a product can name by an `external_id` of its own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ExternalIdQuery {
	/// Only the one with this `external_id`. The list is empty if there is none.
	#[schemars(length(min = 1, max = 200))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub external_id: Option<String>,
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
	#[schemars(length(max = 512))]
	pub cursor: Option<String>,
}

/// Why an agent or a trigger is switched off, and so who can switch it on again. There can be more than one reason,
/// and then this is the one to take back first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OffReason {
	/// The owner of the agent did it, or the originator of the trigger. Only they can switch it on. An agent of the
	/// workspace has no such person, so every admin can.
	Owner,
	/// An admin did it, for an agent or a trigger that is not theirs. Every admin can switch it on, and nobody else.
	Admin,
	/// The agent belongs to the workspace, and the workspace went to a new owner. Only this owner can switch it
	/// on, because they pay for it from then on.
	NewOwner,
	/// The originator of the trigger left, or may no longer give work. They and every admin can switch it on once
	/// the originator is a member again who may.
	OriginatorGone,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SwitchedOff {
	pub reason: OffReason,
	/// Who caused it. Absent if Guild does not know.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub by: Option<Actor>,
	pub at: Timestamp,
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
