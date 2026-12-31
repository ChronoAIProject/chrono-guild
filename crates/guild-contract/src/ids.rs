use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("expected an id of the form {prefix}_<26 lowercase Crockford base32 characters>")]
pub struct InvalidId {
	prefix: &'static str,
}

fn is_ulid(text: &str) -> bool {
	text.len() == 26
		&& text.as_bytes()[0] <= b'7'
		&& text
			.bytes()
			.all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'h' | b'j' | b'k' | b'm' | b'n' | b'p'..=b't' | b'v'..=b'z'))
}

/// Lets code that makes ids stay generic over their kind.
pub trait Id: TryFrom<String, Error = InvalidId> {
	const PREFIX: &'static str;
}

macro_rules! ids {
	($($name:ident $prefix:literal $doc:literal;)*) => {$(
		#[doc = $doc]
		#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
		#[serde(try_from = "String", into = "String")]
		pub struct $name(String);

		impl Id for $name {
			const PREFIX: &'static str = $prefix;
		}

		impl $name {
			pub fn as_str(&self) -> &str {
				&self.0
			}
		}

		impl TryFrom<String> for $name {
			type Error = InvalidId;

			fn try_from(text: String) -> Result<Self, InvalidId> {
				let valid = text
					.strip_prefix($prefix)
					.and_then(|rest| rest.strip_prefix('_'))
					.is_some_and(is_ulid);
				if valid { Ok(Self(text)) } else { Err(InvalidId { prefix: $prefix }) }
			}
		}

		impl From<$name> for String {
			fn from(id: $name) -> String {
				id.0
			}
		}

		impl std::fmt::Display for $name {
			fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
				f.write_str(&self.0)
			}
		}

		impl JsonSchema for $name {
			fn schema_name() -> Cow<'static, str> {
				stringify!($name).into()
			}

			fn json_schema(_: &mut SchemaGenerator) -> Schema {
				json_schema!({
					"type": "string",
					"description": $doc,
					"pattern": concat!("^", $prefix, "_[0-7][0-9a-hjkmnp-tv-z]{25}$"),
				})
			}
		}
	)*};
}

ids! {
	WorkspaceId "wsp" "Identifies a workspace.";
	DepartmentId "dep" "Identifies a department.";
	MemberId "mem" "Identifies a person's membership of one workspace.";
	ProjectId "prj" "Identifies a project.";
	RuntimeId "rtm" "Identifies a runtime: a product or machine that runs agents.";
	AgentId "agt" "Identifies an agent registered in one workspace.";
	ContractId "ctr" "Identifies a contract in a workspace.";
	WorkItemId "wrk" "Identifies a work item.";
	RunId "run" "Identifies one claim of a work item and the attempt that follows.";
	AskId "ask" "Identifies something put to one agent or person that needs one answer.";
	CommentId "cmt" "Identifies a comment.";
	ArtifactId "art" "Identifies an artifact reference.";
	GuidanceId "gdn" "Identifies one piece of guidance sent to a run.";
	TriggerId "trg" "Identifies a trigger.";
	EventId "evt" "Identifies an event. It never changes across redelivery.";
	DeliveryId "dlv" "Identifies one push batch. It never changes across retries.";
	InboxEntryId "inb" "Identifies an entry in one member's inbox.";
	StreamId "str" "Identifies one opened runtime event stream.";
	AuditId "aud" "Identifies an audit record.";
	InvitationId "inv" "Identifies an invitation link to one workspace.";
	ErasureId "ers" "Identifies one erasure of a person or a workspace.";
}
