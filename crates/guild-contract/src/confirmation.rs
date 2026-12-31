//! One answer or request that a person confirmed outside Guild.
//!
//! NyxID signs what they confirmed into a token, as one entry of `authorization_details` (RFC 9396). The token is
//! good for the approved call only.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::{
	common::{HIGHEST, Revision},
	ids::{AskId, DepartmentId, RuntimeId, TriggerId, WorkspaceId},
};

const LONGEST_ID: usize = 128;

/// The operations for which a person may approve one exact request on a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(inline)]
pub enum RequestOperation {
	CreateRuntime,
	RotateRuntimeSecret,
	PutConnection,
	CreateDepartment,
	UpdateDepartment,
	UpdateWorkspace,
	CreateTrigger,
	UpdateTrigger,
	CreateAgent,
}

impl RequestOperation {
	pub fn named(id: &str) -> Option<Self> {
		[
			Self::CreateRuntime,
			Self::RotateRuntimeSecret,
			Self::PutConnection,
			Self::CreateDepartment,
			Self::UpdateDepartment,
			Self::UpdateWorkspace,
			Self::CreateTrigger,
			Self::UpdateTrigger,
			Self::CreateAgent,
		]
		.into_iter()
		.find(|operation| operation.id() == id)
	}

	pub fn id(self) -> &'static str {
		match self {
			Self::CreateRuntime => "createRuntime",
			Self::RotateRuntimeSecret => "rotateRuntimeSecret",
			Self::PutConnection => "putConnection",
			Self::CreateDepartment => "createDepartment",
			Self::UpdateDepartment => "updateDepartment",
			Self::UpdateWorkspace => "updateWorkspace",
			Self::CreateTrigger => "createTrigger",
			Self::UpdateTrigger => "updateTrigger",
			Self::CreateAgent => "createAgent",
		}
	}

	/// Checks the whole path, including the kind of every id. Returns the ids in path order.
	pub fn arguments(self, path: &str) -> Result<Vec<&str>, UnknownDetails> {
		let parts: Vec<_> = path.split('/').collect();
		let workspace = |id: &str| WorkspaceId::try_from(id.to_owned()).is_ok();
		let runtime = |id: &str| RuntimeId::try_from(id.to_owned()).is_ok();
		match (self, parts.as_slice()) {
			(Self::CreateRuntime, ["", "v1", "runtimes"]) => Ok(vec![]),
			(Self::RotateRuntimeSecret, ["", "v1", "runtimes", id, "rotate-secret"]) if runtime(id) => Ok(vec![id]),
			(Self::PutConnection, ["", "v1", "workspaces", w, "runtimes", r]) if workspace(w) && runtime(r) => {
				Ok(vec![w, r])
			}
			(Self::UpdateWorkspace, ["", "v1", "workspaces", w])
			| (Self::CreateAgent, ["", "v1", "workspaces", w, "agents"])
			| (Self::CreateTrigger, ["", "v1", "workspaces", w, "triggers"])
			| (Self::CreateDepartment, ["", "v1", "workspaces", w, "departments"])
				if workspace(w) =>
			{
				Ok(vec![w])
			}
			(Self::UpdateTrigger, ["", "v1", "workspaces", w, "triggers", t])
				if workspace(w) && TriggerId::try_from((*t).to_owned()).is_ok() =>
			{
				Ok(vec![w, t])
			}
			(Self::UpdateDepartment, ["", "v1", "workspaces", w, "departments", d])
				if workspace(w) && DepartmentId::try_from((*d).to_owned()).is_ok() =>
			{
				Ok(vec![w, d])
			}
			_ => Err(UnknownDetails),
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(inline)]
pub enum RequestType {
	#[serde(rename = "guild_request")]
	GuildRequest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(inline)]
pub enum RequestConfirmation {
	#[serde(rename = "page")]
	Page,
}

/// One exact request approved on a page. The only entry in the token's `authorization_details`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend(
    "if" = {"properties":{"operation":{"enum":["updateDepartment","updateTrigger","updateWorkspace"]}}},
    "then" = {"required":["revision"]},
    "else" = {"not":{"required":["revision"]}}
))]
pub struct ConfirmedRequest {
	#[serde(rename = "type")]
	pub kind: RequestType,
	pub operation: RequestOperation,
	/// Exact path starting with /v1/, including all ids and without a query.
	#[schemars(regex(pattern = "^/v1/[a-z0-9_/-]+$"))]
	pub path: String,
	/// Required for updateDepartment, updateTrigger and updateWorkspace. Absent for every other operation.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(with = "Revision")]
	pub revision: Option<Revision>,
	/// SHA-256 of the exact bytes of the request body.
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub body_sha256: String,
	pub confirmed_by: RequestConfirmation,
	/// The Idempotency-Key for this request. Each request on the page has its own key. A repeat keeps it.
	#[schemars(regex(pattern = "^[!-~]{1,128}$"))]
	pub confirmation_id: String,
}

impl ConfirmedRequest {
	pub fn read(mut details: Vec<Map<String, Value>>) -> Result<Self, UnknownDetails> {
		let only = details.pop().ok_or(UnknownDetails)?;
		if !details.is_empty() || only.get("revision") == Some(&Value::Null) {
			return Err(UnknownDetails);
		}
		let request: Self = serde_json::from_value(Value::Object(only)).map_err(|_| UnknownDetails)?;
		let needs_revision = matches!(
			request.operation,
			RequestOperation::UpdateDepartment | RequestOperation::UpdateTrigger | RequestOperation::UpdateWorkspace
		);
		let hash = &request.body_sha256;
		if needs_revision != request.revision.is_some()
			|| request.revision.is_some_and(|r| !(1..=HIGHEST).contains(&r.0))
			|| !readable_id(&request.confirmation_id)
			|| hash.len() != 64
			|| !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
		{
			return Err(UnknownDetails);
		}
		request.operation.arguments(&request.path)?;
		Ok(request)
	}
}

fn readable_id(id: &str) -> bool {
	(1..=LONGEST_ID).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The one answer that a person confirmed. It is the only entry in the `authorization_details` of the token.
///
/// Guild refuses a token with a field here that it does not know, because the field could be a further condition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmedAnswer {
	#[serde(rename = "type")]
	pub kind: DetailsType,
	pub workspace_id: WorkspaceId,
	pub ask_id: AskId,
	/// The `revision` of the ask when the person saw it.
	pub ask_revision: Revision,
	/// SHA-256 of the exact bytes of the request body, as 64 hexadecimal digits in lower case.
	#[schemars(regex(pattern = "^[0-9a-f]{64}$"))]
	pub body_sha256: String,
	#[schemars(extend("const" = "private_chat"))]
	pub confirmed_by: ConfirmedBy,
	/// Leads to the confirmation at the product that asked for it. Guild shows it in the audit list and does not
	/// read anything from it. It has 1 to 128 visible ASCII characters.
	#[schemars(regex(pattern = "^[!-~]{1,128}$"))]
	pub confirmation_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(inline)]
pub enum DetailsType {
	#[serde(rename = "guild_answer")]
	GuildAnswer,
}

/// How a person confirmed an answer or a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmedBy {
	/// By a message of their own in a private chat that NyxID ties to them. They wrote the answer there, or they
	/// confirmed one that they were shown.
	PrivateChat,
	/// A person approved one exact request on a page.
	Page,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// How a person confirmed an answer or a request, and where to find that.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Confirmation {
	pub by: ConfirmedBy,
	/// The product that asked for the confirmation finds it by this.
	pub id: String,
}

/// The `authorization_details` say something that this version does not know, so the token does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the `authorization_details` are not one known entry with exactly its fields")]
pub struct UnknownDetails;

impl ConfirmedAnswer {
	/// None if the token has no details, like every ordinary one.
	pub fn read(details: Vec<Map<String, Value>>) -> Result<Option<Self>, UnknownDetails> {
		let mut details = details.into_iter();
		let Some(first) = details.next() else { return Ok(None) };
		let only: Self = serde_json::from_value(Value::Object(first)).map_err(|_| UnknownDetails)?;
		let id = &only.confirmation_id;
		let readable = readable_id(id);
		if details.next().is_some() || !readable || only.confirmed_by != ConfirmedBy::PrivateChat {
			return Err(UnknownDetails);
		}
		Ok(Some(only))
	}

	/// Whether the person confirmed exactly this body.
	pub fn is_for(&self, body: &[u8]) -> bool {
		self.body_sha256 == body_digest(body)
	}

	pub fn confirmation(&self) -> Confirmation {
		Confirmation { by: self.confirmed_by, id: self.confirmation_id.clone() }
	}
}

/// What belongs in `body_sha256` for this body.
pub fn body_digest(body: &[u8]) -> String {
	Sha256::digest(body).iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	/// The body and the entry that `spec/security.md` shows.
	const BODY: &str = r#"{"answer":{"kind":"question","text":"Use the blue one."}}"#;

	fn entry() -> Value {
		json!({
			"type": "guild_answer",
			"workspace_id": "wsp_01jgfj0000e8g9q8q8q8q8q8q8",
			"ask_id": "ask_01jgfj0000e8g9q8q8q8q8q8q8",
			"ask_revision": 1,
			"body_sha256": body_digest(BODY.as_bytes()),
			"confirmed_by": "private_chat",
			"confirmation_id": "msg-7f3a",
		})
	}

	fn read(details: &[Value]) -> Result<Option<ConfirmedAnswer>, UnknownDetails> {
		ConfirmedAnswer::read(details.iter().map(|one| one.as_object().unwrap().clone()).collect())
	}

	#[test]
	fn the_example_in_the_spec_is_right() {
		let page = include_str!("../../../spec/security.md");
		assert!(page.contains(BODY), "the body is not in spec/security.md");
		let digest = body_digest(BODY.as_bytes());
		assert!(page.contains(&digest), "`body_sha256` of the body in spec/security.md is {digest}");
		let start = page.find("\"authorization_details\": [").expect("the entry is not in spec/security.md");
		let list = &page[start + "\"authorization_details\": ".len()..];
		let shown: Vec<Value> = serde_json::Deserializer::from_str(list).into_iter().next().unwrap().unwrap();
		assert_eq!(shown, [entry()]);
	}

	#[test]
	fn a_token_without_details_is_an_ordinary_one() {
		assert_eq!(read(&[]), Ok(None));
	}

	#[test]
	fn only_the_exact_bytes_are_confirmed() {
		let one = read(&[entry()]).unwrap().unwrap();
		assert!(one.is_for(BODY.as_bytes()));
		assert!(!one.is_for(BODY.replace("blue", "red").as_bytes()));
		assert!(!one.is_for(format!("{BODY}\n").as_bytes()));
		assert_eq!(one.confirmation(), Confirmation { by: ConfirmedBy::PrivateChat, id: "msg-7f3a".into() });
		assert_eq!(serde_json::to_value(&one).unwrap(), entry());
	}

	#[test]
	fn whatever_is_not_known_does_not_count() {
		let with = |field: &str, value: Value| {
			let mut changed = entry();
			changed[field] = value;
			changed
		};
		for wrong in [
			with("type", json!("guild_review")),
			with("confirmed_by", json!("a_later_way")),
			with("confirmed_by", json!("page")),
			with("not_after", json!("2026-01-01T00:00:00Z")),
			with("ask_revision", json!("1")),
			with("workspace_id", json!("ask_01jgfj0000e8g9q8q8q8q8q8q8")),
			with("confirmation_id", json!("")),
			with("confirmation_id", json!("a b")),
			with("confirmation_id", json!("a".repeat(LONGEST_ID + 1))),
			json!({ "type": "guild_answer" }),
			json!({}),
		] {
			assert_eq!(read(std::slice::from_ref(&wrong)), Err(UnknownDetails), "{wrong}");
			assert_eq!(read(&[entry(), wrong]), Err(UnknownDetails));
		}
		assert_eq!(read(&[entry(), entry()]), Err(UnknownDetails));
		assert!(read(&[with("confirmation_id", json!("a".repeat(LONGEST_ID)))]).is_ok());
	}
}
