//! An answer or request that a person confirms outside Guild.

use crate::{Client, Error, Reply};
use guild_contract::{
	ask::{Answer, AnswerAsk, Ask},
	common::Revision,
	confirmation::{
		ConfirmedAnswer, ConfirmedBy, ConfirmedRequest, DetailsType, RequestConfirmation, RequestOperation,
		RequestType, body_digest,
	},
	ids::{AskId, DepartmentId, RuntimeId, TriggerId, WorkspaceId},
	org::{CreateDepartment, Department, UpdateDepartment, UpdateWorkspace, Workspace},
	runtime::{
		Agent, Connection, CreateAgent, CreateRuntime, IssuedSecret, PutConnection, RotateSecret, RuntimeAndSecret,
	},
	trigger::{CreateTrigger, CreatedTrigger, Trigger, UpdateTrigger},
};
use serde::{Deserialize, Serialize};

/// One answer, with the exact bytes that Guild will get.
///
/// The person confirms these bytes and no others. So make it before you ask them, store it until they confirmed, and
/// then send it with [`Client::send_confirmed`](crate::Client::send_confirmed).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerToConfirm {
	pub workspace_id: WorkspaceId,
	pub ask_id: AskId,
	/// The revision of the ask that the person sees.
	pub ask_revision: Revision,
	/// The body of `answerAsk`, as JSON.
	pub body: String,
}

impl AnswerToConfirm {
	/// `ask` is the one that you show to the person. Read it again just before that.
	pub fn new(workspace: &WorkspaceId, ask: &Ask, answer: Answer) -> Self {
		let body = AnswerAsk { answer, usage: None };
		Self {
			workspace_id: workspace.clone(),
			ask_id: ask.id.clone(),
			ask_revision: ask.revision,
			body: serde_json::to_string(&body).expect("every answer can be written as JSON"),
		}
	}

	/// What NyxID signs once the person confirmed. It is the only entry in the `authorization_details` of the token.
	/// `confirmation_id` leads to the confirmation in your product, and has 1 to 128 visible ASCII characters.
	pub fn confirmed(&self, by: ConfirmedBy, confirmation_id: impl Into<String>) -> ConfirmedAnswer {
		ConfirmedAnswer {
			kind: DetailsType::GuildAnswer,
			workspace_id: self.workspace_id.clone(),
			ask_id: self.ask_id.clone(),
			ask_revision: self.ask_revision,
			body_sha256: body_digest(self.body.as_bytes()),
			confirmed_by: by,
			confirmation_id: confirmation_id.into(),
		}
	}
}

/// Save this before showing it to the person. Send the saved bytes with [`Client::send_approved`].
/// The result type is the same as for the ordinary call.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct RequestToConfirm<T> {
	pub operation: RequestOperation,
	pub path: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub revision: Option<Revision>,
	pub body: String,
	#[serde(skip)]
	response: std::marker::PhantomData<T>,
}

impl<T> RequestToConfirm<T> {
	fn new(operation: RequestOperation, path: String, revision: Option<Revision>, body: &impl Serialize) -> Self {
		Self {
			operation,
			path,
			revision,
			body: serde_json::to_string(body).expect("a set-up request can be written as JSON"),
			response: std::marker::PhantomData,
		}
	}

	/// The one entry that NyxID signs after showing the whole request on a page.
	pub fn confirmed(&self, confirmation_id: impl Into<String>) -> ConfirmedRequest {
		ConfirmedRequest {
			kind: RequestType::GuildRequest,
			operation: self.operation,
			path: self.path.clone(),
			revision: self.revision,
			body_sha256: body_digest(self.body.as_bytes()),
			confirmed_by: RequestConfirmation::Page,
			confirmation_id: confirmation_id.into(),
		}
	}
}

impl RequestToConfirm<RuntimeAndSecret> {
	pub fn create_runtime(body: &CreateRuntime) -> Self {
		Self::new(RequestOperation::CreateRuntime, "/v1/runtimes".into(), None, body)
	}
}

impl RequestToConfirm<IssuedSecret> {
	pub fn rotate_runtime_secret(runtime: &RuntimeId, body: &RotateSecret) -> Self {
		Self::new(RequestOperation::RotateRuntimeSecret, format!("/v1/runtimes/{runtime}/rotate-secret"), None, body)
	}
}

impl RequestToConfirm<Connection> {
	pub fn put_connection(workspace: &WorkspaceId, runtime: &RuntimeId, body: &PutConnection) -> Self {
		Self::new(RequestOperation::PutConnection, format!("/v1/workspaces/{workspace}/runtimes/{runtime}"), None, body)
	}
}

impl RequestToConfirm<Department> {
	pub fn create_department(workspace: &WorkspaceId, body: &CreateDepartment) -> Self {
		Self::new(RequestOperation::CreateDepartment, format!("/v1/workspaces/{workspace}/departments"), None, body)
	}

	pub fn update_department(
		workspace: &WorkspaceId,
		department: &DepartmentId,
		revision: Revision,
		body: &UpdateDepartment,
	) -> Self {
		Self::new(
			RequestOperation::UpdateDepartment,
			format!("/v1/workspaces/{workspace}/departments/{department}"),
			Some(revision),
			body,
		)
	}
}

impl RequestToConfirm<Workspace> {
	pub fn update_workspace(workspace: &WorkspaceId, revision: Revision, body: &UpdateWorkspace) -> Self {
		Self::new(RequestOperation::UpdateWorkspace, format!("/v1/workspaces/{workspace}"), Some(revision), body)
	}
}

impl RequestToConfirm<CreatedTrigger> {
	pub fn create_trigger(workspace: &WorkspaceId, body: &CreateTrigger) -> Self {
		Self::new(RequestOperation::CreateTrigger, format!("/v1/workspaces/{workspace}/triggers"), None, body)
	}
}

impl RequestToConfirm<Trigger> {
	pub fn update_trigger(
		workspace: &WorkspaceId,
		trigger: &TriggerId,
		revision: Revision,
		body: &UpdateTrigger,
	) -> Self {
		Self::new(
			RequestOperation::UpdateTrigger,
			format!("/v1/workspaces/{workspace}/triggers/{trigger}"),
			Some(revision),
			body,
		)
	}
}

impl RequestToConfirm<Agent> {
	pub fn create_agent(workspace: &WorkspaceId, body: &CreateAgent) -> Self {
		Self::new(RequestOperation::CreateAgent, format!("/v1/workspaces/{workspace}/agents"), None, body)
	}
}

impl Client {
	/// Send the approved bytes with the approval's token and confirmation id, also on a repeat.
	pub async fn send_approved<T: serde::de::DeserializeOwned>(
		&self,
		request: &RequestToConfirm<T>,
		confirmation_id: &str,
	) -> Reply<T> {
		let ids = request.operation.arguments(&request.path).map_err(|e| Error::Request(e.to_string()))?;
		let mut call = self.call(request.operation.id(), &ids);
		if let Some(revision) = request.revision {
			call = call.revision(revision);
		}
		call.bytes(request.body.as_bytes().to_vec()).key(confirmation_id).json().await
	}
}

#[cfg(test)]
mod tests {
	use guild_contract::common::Party;
	use serde_json::json;

	use super::*;

	#[test]
	fn the_request_on_the_page_is_the_one_in_the_spec() {
		let id = WorkspaceId::try_from("wsp_01jgfj0000e8g9q8q8q8q8q8q8".to_owned()).unwrap();
		let team = DepartmentId::try_from("dep_01jgfj0000e8g9q8q8q8q8q8q8".to_owned()).unwrap();
		let change = UpdateDepartment { name: Some("Support".into()), ..Default::default() };
		let request = RequestToConfirm::update_department(&id, &team, Revision(7), &change);
		let stored = serde_json::to_string(&request).unwrap();
		let read: RequestToConfirm<Department> = serde_json::from_str(&stored).unwrap();
		let page = include_str!("../../../spec/security.md");
		assert!(page.lines().any(|line| line == read.body));
		let (_, example) = page.rsplit_once("\"authorization_details\": ").unwrap();
		let shown: Vec<serde_json::Value> =
			serde_json::Deserializer::from_str(example).into_iter().next().unwrap().unwrap();
		assert_eq!(shown, [json!(read.confirmed("setup-7f3a"))]);
	}

	#[test]
	fn the_stored_answer_is_the_one_in_the_spec() {
		let ask = json!({
			"id": "ask_01jgfj0000e8g9q8q8q8q8q8q8",
			"revision": 1,
			"work_item_id": "wrk_01jgfj0000e8g9q8q8q8q8q8q8",
			"from": { "type": "agent", "id": "agt_01jgfj0000e8g9q8q8q8q8q8q8" },
			"to": { "type": "member", "id": "mem_01jgfj0000e8g9q8q8q8q8q8q8" },
			"body": { "kind": "question", "text": "Which one?", "choices": [] },
			"state": "open",
			"created_at": "2026-12-27T12:00:00Z",
		});
		let ask: Ask = serde_json::from_value(ask).unwrap();
		assert!(matches!(ask.to, Party::Member(_)));
		let workspace = serde_json::from_value(json!("wsp_01jgfj0000e8g9q8q8q8q8q8q8")).unwrap();
		let answer =
			AnswerToConfirm::new(&workspace, &ask, Answer::Question { text: "Use the blue one.".into(), note: None });
		let stored = serde_json::to_string(&answer).unwrap();
		let answer: AnswerToConfirm = serde_json::from_str(&stored).unwrap();

		let page = include_str!("../../../spec/security.md");
		assert!(page.contains(&answer.body), "the spec has another body than {}", answer.body);
		let list = page.split_once("\"authorization_details\": ").unwrap().1;
		let shown: Vec<ConfirmedAnswer> = serde_json::Deserializer::from_str(list).into_iter().next().unwrap().unwrap();
		assert_eq!(shown, [answer.confirmed(ConfirmedBy::PrivateChat, "msg-7f3a")]);
	}
}
