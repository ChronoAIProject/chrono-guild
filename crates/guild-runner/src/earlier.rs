//! What was asked and answered on a work item before. Each question starts a program of its own, and that one knows
//! nothing of the ones before it.

use std::time::Duration;

use guild_client::{
	Client,
	contract::{
		ask::*,
		common::*,
		ids::*,
		operation::EventOrder,
		work::{ReviewPolicy, Run, RunState, WorkItem},
	},
};
use serde_json::{Value, json};

use crate::{
	guild::{Guild, is_refused},
	prompt::tidy,
	settings::Failure,
};

/// Characters that all of them can take together, and one text of them.
const MOST: usize = 40_000;
const LONGEST: usize = 8_000;
const LEFT_OUT: &str = "There are too many, so the oldest ones are left out.";

/// Adds the answered questions to what a program is told, the oldest first, and a note if some are missing. `client`
/// acts as the agent, so Guild gives only what this agent may read. Returns the original asks if none were left out.
pub async fn add(
	told: &mut Value,
	guild: &Guild,
	client: impl Fn(Client) -> Client,
	workspace: &WorkspaceId,
	item: &WorkItemId,
	agent: &AgentId,
) -> Result<Option<Vec<Ask>>, Failure> {
	let patience = Duration::from_secs(60);
	let list = |c: Client, order, cursor| {
		let c = client(c);
		let (work_item_id, state) = (Some(item.clone()), Some(AskState::Answered));
		let query = AskQuery { work_item_id, state, order, limit: Some(200), cursor, ..Default::default() };
		async move { c.list_asks(workspace, &query).await }
	};
	let (asks, mut complete) = match guild.settle(patience, |c| list(c, Some(EventOrder::Newest), None)).await {
		// A Guild before 1.0.0 always begins with the oldest.
		Err(error) if is_refused(&error) => {
			let mut all = guild.every(patience, |c, cursor| list(c, None, cursor)).await?;
			all.reverse();
			(all, true)
		}
		page => page.map(|page| (page.items, page.next_cursor.is_none()))?,
	};
	let (mut found, mut room) = (vec![], MOST);
	for ask in &asks {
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
	Ok(complete.then_some(asks))
}

pub fn accepted(
	item: &WorkItem,
	asks: Option<&[Ask]>,
	runs: Option<&[Run]>,
	agent: &AgentId,
) -> Result<Value, &'static str> {
	let asks = asks.ok_or("Some earlier questions are missing, so I cannot tell how the result was accepted.")?;
	let runs = runs.ok_or("You cannot read the runs of this work item, so I cannot tell which run was accepted.")?;
	let missing = "I cannot find the submitted run for this result.";
	let submitted = runs.iter().filter(|run| run.state == RunState::Submitted);
	let latest = || submitted.clone().max_by_key(|run| run.fence).ok_or(missing);
	let show = |run: &Run| json!({ "id": run.id, "holder": run.holder, "ended_at": run.ended_at });
	let unclear = "The answers do not show how this result was accepted.";
	for ask in asks {
		let mut found = match (&ask.body, ask.answer.as_ref().ok_or(unclear)?) {
			(AskBody::Review { run_id, round }, Answer::Review { verdict: Verdict::Approve, .. }) => {
				let run = submitted.clone().find(|run| run.id == *run_id).ok_or(missing)?;
				let mut review = json!({ "how": "review", "round": round, "run": show(run) });
				if let Some(from) = &ask.escalated_from {
					review["instead_of"] = json!(from);
					if let Some(why) = ask.pass_reason {
						review["why_instead"] = json!(why);
					}
				}
				review
			}
			(AskBody::Decision { reason, .. }, Answer::Decision { choice: Choice::Accept, .. }) => {
				json!({ "how": "person_after_stop", "stop_reason": reason, "run": show(latest()?) })
			}
			(AskBody::Question { .. }, Answer::Question { .. })
			| (AskBody::Routing { .. }, Answer::Routing { .. })
			| (AskBody::Review { .. }, Answer::Review { verdict: Verdict::RequestChanges, .. })
			| (
				AskBody::Decision { .. },
				Answer::Decision { choice: Choice::Continue | Choice::Reassign | Choice::Cancel, .. },
			) => continue,
			_ => return Err(unclear),
		};
		let by = ask.answered_by.as_ref().ok_or(unclear)?;
		found["by"] = json!(by);
		found["by_you"] = json!(matches!(by, Party::Agent(id) if id == agent));
		found["at"] = json!(ask.answered_at.ok_or(unclear)?);
		return Ok(found);
	}
	if item.review != ReviewPolicy::None {
		return Err(unclear);
	}
	Ok(json!({ "how": "no_review", "run": show(latest()?) }))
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

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn what_accepted_a_completed_result() {
		let mut item = crate::tools::tests::work_item();
		item.status = guild_client::contract::lifecycle::Status::Completed;
		let agent: AgentId = "agt_01k6z0000000000000000000aa".to_owned().try_into().unwrap();
		let named = Party::Agent(agent.clone());
		let worker = Party::Agent("agt_01k6z0000000000000000000bb".to_owned().try_into().unwrap());
		let person = Party::Member(item.originator.clone());
		let time = item.updated_at;
		let first: Run = serde_json::from_value(json!({
			"id": "run_01k6z0000000000000000000aa", "work_item_id": item.id, "fence": 1,
			"holder": worker, "state": "submitted", "accepts_guidance": false, "usage": {},
			"started_at": time, "ended_at": time,
		}))
		.unwrap();
		let second = Run {
			id: "run_01k6z0000000000000000000bb".to_owned().try_into().unwrap(),
			fence: Fence(2),
			..first.clone()
		};
		let paused = Run {
			id: "run_01k6z0000000000000000000cc".to_owned().try_into().unwrap(),
			fence: Fence(3),
			state: RunState::Paused,
			..first.clone()
		};
		let moved: Ask = serde_json::from_value(json!({
			"id": "ask_01k6z0000000000000000000aa", "revision": 3, "from": { "type": "system" }, "to": person,
			"body": { "kind": "review", "round": 1, "run_id": first.id }, "state": "answered",
			"answer": { "kind": "review", "verdict": "approve" }, "answered_by": person,
			"escalated_from": named, "pass_reason": "cannot_judge", "answered_at": time, "created_at": time,
		}))
		.unwrap();
		let unknown = Ask { answer: Some(Answer::Unknown), ..moved.clone() };
		let direct = Ask {
			to: named.clone(),
			answered_by: Some(named.clone()),
			escalated_from: None,
			pass_reason: None,
			..moved.clone()
		};
		let missing = Ask { body: AskBody::Review { run_id: paused.id.clone(), round: 1 }, ..direct.clone() };
		let none = ReviewPolicy::None;
		let review = ReviewPolicy::Reviewer { reviewer: named.clone() };
		let automatic = json!({ "how": "no_review", "run": { "id": second.id, "holder": worker, "ended_at": time } });
		let run = json!({ "id": first.id, "holder": worker, "ended_at": time });
		let mine = json!({ "how": "review", "by": named, "by_you": true, "at": time, "round": 1, "run": run });
		let approved = json!({
			"how": "review", "by": person, "by_you": false, "at": time, "round": 1,
			"instead_of": named, "why_instead": "cannot_judge", "run": run,
		});
		let runs = [second, paused, first];
		for (case, policy, answers, expected) in [
			("no review", &none, Some(vec![]), Some(automatic)),
			("own approval", &review, Some(vec![direct]), Some(mine)),
			("moved", &review, Some(vec![moved]), Some(approved)),
			("run not submitted", &review, Some(vec![missing]), None),
			("missing approval", &review, Some(vec![]), None),
			("unknown answer", &none, Some(vec![unknown]), None),
			("missing questions", &none, None, None),
		] {
			item.review = policy.clone();
			let got = accepted(&item, answers.as_deref(), Some(&runs), &agent);
			assert_eq!(got.ok(), expected, "{case}");
		}
	}
}
