//! What was asked and answered on a work item before. Each question starts a program of its own, and that one knows
//! nothing of the ones before it.

use std::time::Duration;

use guild_client::{
	Client,
	contract::{ask::*, common::*, error::ErrorCode, ids::*, operation::EventOrder},
};
use serde_json::{Value, json};

use crate::{guild::Guild, prompt::tidy, settings::Failure};

/// Characters that all of them can take together, and one text of them.
const MOST: usize = 40_000;
const LONGEST: usize = 8_000;
const LEFT_OUT: &str = "There are too many, so the oldest ones are left out.";

/// Adds the answered questions to what a program is told, the oldest first, and a note if some are missing. `client`
/// acts as the agent, so Guild gives only what this agent may read.
pub async fn add(
	told: &mut Value,
	guild: &Guild,
	client: impl Fn(Client) -> Client,
	workspace: &WorkspaceId,
	item: &WorkItemId,
	agent: &AgentId,
) -> Result<(), Failure> {
	let read = async |order| {
		let (work_item_id, state) = (Some(item.clone()), Some(AskState::Answered));
		let query = &AskQuery { work_item_id, state, order, limit: Some(200), ..Default::default() };
		let list = |c: Client| {
			let c = client(c);
			async move { c.list_asks(workspace, query).await }
		};
		guild.settle(Duration::from_secs(60), list).await
	};
	let page = match read(Some(EventOrder::Newest)).await {
		// A Guild before 1.0.0 always begins with the oldest.
		Err(error) if is_refused(&error) => {
			let mut page = read(None).await?;
			page.items.reverse();
			page
		}
		page => page?,
	};
	let (mut found, mut room) = (vec![], MOST);
	let mut complete = page.next_cursor.is_none();
	for ask in page.items {
		let by_you = ask.answered_by == Some(Party::Agent(agent.clone()));
		let mut one = json!({
			"from": ask.from, "question": ask.body, "answered_by": ask.answered_by, "by_you": by_you,
			"answer": ask.answer, "answered_at": ask.answered_at,
		});
		tidy(&mut one);
		shorten(&mut one);
		let Some(left) = room.checked_sub(one.to_string().chars().count()) else {
			complete = false;
			break;
		};
		room = left;
		found.push(one);
	}
	found.reverse();
	if !found.is_empty() {
		told["earlier_questions"] = found.into();
	}
	if !complete {
		told["earlier_questions_note"] = LEFT_OUT.into();
	}
	Ok(())
}

fn is_refused(error: &Failure) -> bool {
	error.downcast_ref::<guild_client::Error>().and_then(|error| error.code()) == Some(ErrorCode::InvalidRequest)
}

fn shorten(value: &mut Value) {
	match value {
		Value::String(text) => {
			if let Some((at, _)) = text.char_indices().nth(LONGEST) {
				text.truncate(at);
				text.push('…');
			}
		}
		Value::Array(items) => items.iter_mut().for_each(shorten),
		Value::Object(fields) => fields.values_mut().for_each(shorten),
		_ => {}
	}
}
