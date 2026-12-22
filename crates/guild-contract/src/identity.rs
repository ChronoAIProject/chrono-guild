use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::common::*;

/// Tells Guild that something it may have cached from NyxID is no longer true. Guild clears what it
/// holds and asks NyxID again. It never takes a role or status from the event, so a repeated or late
/// event is harmless.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct IdentityEvent {
	/// Never changes across retries.
	#[schemars(length(min = 1, max = 128))]
	pub event_id: String,
	pub occurred_at: Timestamp,
	#[serde(flatten)]
	pub change: IdentityChange,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event_type", content = "data")]
pub enum IdentityChange {
	/// A sign-out, or a session that was revoked.
	#[serde(rename = "session.revoked")]
	SessionRevoked { user_id: Subject, session_id: String },
	/// Every session or token of the user was revoked.
	#[serde(rename = "user.tokens_revoked")]
	TokensRevoked { user_id: Subject },
	/// The user was disabled or deleted.
	#[serde(rename = "user.disabled")]
	UserDisabled { user_id: Subject },
	/// The user took back what they allowed an OAuth client to do.
	#[serde(rename = "oauth_consent.revoked")]
	ConsentRevoked { user_id: Subject, client_id: String },
	#[serde(rename = "agent_key.revoked")]
	AgentKeyRevoked { user_id: Subject, key_id: String },
	#[serde(rename = "agent_key.rotated")]
	AgentKeyRotated { user_id: Subject, key_id: String },
	#[serde(rename = "organization_member.removed")]
	MemberRemoved { organization_id: Subject, user_id: Subject },
	#[serde(rename = "organization_member.role_changed")]
	MemberRoleChanged { organization_id: Subject, user_id: Subject },
	#[serde(rename = "organization.deleted")]
	OrganizationDeleted { organization_id: Subject },
	/// A signing key was added or withdrawn.
	#[serde(rename = "signing_keys.changed")]
	SigningKeysChanged {},
}

impl IdentityChange {
	/// Every `event_type` that this version knows.
	pub const KINDS: [&str; 10] = [
		"session.revoked",
		"user.tokens_revoked",
		"user.disabled",
		"oauth_consent.revoked",
		"agent_key.revoked",
		"agent_key.rotated",
		"organization_member.removed",
		"organization_member.role_changed",
		"organization.deleted",
		"signing_keys.changed",
	];
}

#[cfg(test)]
#[test]
fn the_list_of_kinds_is_complete() {
	let error = serde_json::from_str::<IdentityChange>(r#"{"event_type":"none","data":{}}"#).unwrap_err();
	let listed = IdentityChange::KINDS.map(|kind| format!("`{kind}`")).join(", ");
	assert!(error.to_string().contains(&format!("expected one of {listed} at")), "{error}");
}

/// A NyxID subject id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Subject(#[schemars(length(min = 1, max = 128))] pub String);

/// What to forget from NyxID, on every replica.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
pub enum ClearIdentity {
	User(Subject),
	Organization(Subject),
	Everything,
}
