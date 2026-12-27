//! An answer that a person confirms outside Guild, for example with a message in a private chat.

use guild_contract::{
	ask::{Answer, AnswerAsk, Ask},
	common::Revision,
	confirmation::{ConfirmedAnswer, ConfirmedBy, DetailsType, body_digest},
	ids::{AskId, WorkspaceId},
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

#[cfg(test)]
mod tests {
	use guild_contract::common::Party;
	use serde_json::json;

	use super::*;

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
		let answer = AnswerToConfirm::new(&workspace, &ask, Answer::Question { text: "Use the blue one.".into() });
		let stored = serde_json::to_string(&answer).unwrap();
		let answer: AnswerToConfirm = serde_json::from_str(&stored).unwrap();

		let page = include_str!("../../../spec/security.md");
		assert!(page.contains(&answer.body), "the spec has another body than {}", answer.body);
		let list = page.split_once("\"authorization_details\": ").unwrap().1;
		let shown: Vec<ConfirmedAnswer> = serde_json::Deserializer::from_str(list).into_iter().next().unwrap().unwrap();
		assert_eq!(shown, [answer.confirmed(ConfirmedBy::PrivateChat, "msg-7f3a")]);
	}
}
