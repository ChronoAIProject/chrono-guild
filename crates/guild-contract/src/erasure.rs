use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{common::*, ids::*};

/// Asks Guild to remove who a person was from one workspace.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateErasure {
	pub workspace_id: WorkspaceId,
	/// Their NyxID subject id or their member id. Only the member id still works after the erasure.
	#[schemars(length(min = 1, max = 128))]
	pub member: String,
	/// Also removes the text that the person and their agents wrote. That text belongs to the owner of the
	/// workspace, so it stays without this.
	#[serde(default)]
	pub erase_text: bool,
	/// Erases the whole workspace with all its work. It is needed when nobody else is active in the
	/// workspace, and refused when someone is.
	#[serde(default)]
	pub erase_workspace: bool,
}

/// Asks which workspaces still hold a record of a person.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindPersonRecords {
	/// The person's NyxID subject id.
	#[schemars(length(min = 1, max = 128))]
	pub subject: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
	/// `next_cursor` from the page before.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cursor: Option<String>,
}

/// A workspace that knows who the person is. It needs an erasure of its own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PersonRecord {
	pub workspace_id: WorkspaceId,
	pub member_id: MemberId,
	/// False for someone who was removed. Someone who is active has to be removed before the erasure, or goes
	/// with the whole workspace.
	pub active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErasureState {
	/// Nobody can enter as this person any more. Guild still goes through the older records.
	Running,
	Done,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// One erasure. It holds no name and no text, so it can be kept to repeat the erasure on a restored
/// backup.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Erasure {
	pub id: ErasureId,
	pub workspace_id: WorkspaceId,
	pub member_id: MemberId,
	pub erase_text: bool,
	pub erase_workspace: bool,
	pub state: ErasureState,
	pub created_at: Timestamp,
	pub completed_at: Option<Timestamp>,
}
