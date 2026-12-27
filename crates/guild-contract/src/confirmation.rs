//! An answer that a person confirmed outside Guild, such as in a private chat with a product.
//!
//! NyxID signs what they confirmed into a token, as one entry of `authorization_details` (RFC 9396). The token is
//! good for this one answer and for nothing else.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::{
	common::Revision,
	ids::{AskId, WorkspaceId},
};

const LONGEST_ID: usize = 128;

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

/// How a person confirmed an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmedBy {
	/// By a message of their own in a private chat that NyxID ties to them. They wrote the answer there, or they
	/// confirmed one that they were shown.
	PrivateChat,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// How a person confirmed an answer, and where to find that.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Confirmation {
	pub by: ConfirmedBy,
	/// The product that asked for the confirmation finds it by this.
	pub id: String,
}

/// The `authorization_details` say something that this version does not know, so the token does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the `authorization_details` are not one entry of the type `guild_answer` with exactly its fields")]
pub struct UnknownDetails;

impl ConfirmedAnswer {
	/// None if the token has no details, like every ordinary one.
	pub fn read(details: Vec<Map<String, Value>>) -> Result<Option<Self>, UnknownDetails> {
		let mut details = details.into_iter();
		let Some(first) = details.next() else { return Ok(None) };
		let only: Self = serde_json::from_value(Value::Object(first)).map_err(|_| UnknownDetails)?;
		let id = &only.confirmation_id;
		let readable = (1..=LONGEST_ID).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_graphic());
		if details.next().is_some() || !readable || only.confirmed_by == ConfirmedBy::Unknown {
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
