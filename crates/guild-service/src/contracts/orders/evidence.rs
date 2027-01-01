//! The facts behind one result. Verdicts and choices come from accepted events,
//! in answer order. The corresponding items supply display text only.

use guild_contract::common::Timestamp;
use guild_contract_kit::kit::{Event, What};

use super::{super::turn, *};

#[derive(Default)]
pub(super) struct Notes {
	pub author: Option<String>,
	pub findings: Vec<Finding>,
	pub earlier: Vec<String>,
	decisions: Vec<String>,
}

pub(super) struct Finding {
	pub line: String,
	pub text: String,
	pub key: String,
	pub green: bool,
}

impl Notes {
	pub fn for_worker(&self, details: &mut String) {
		for decision in &self.decisions {
			details.push_str("\n\n");
			details.push_str(decision);
		}
		if !self.findings.is_empty() {
			details.push_str("\n\nWhat was found about it:");
		}
		for finding in &self.findings {
			details.push('\n');
			details.push_str(&finding.line);
			if !finding.green && !finding.text.is_empty() {
				details.push_str("\nFindings:");
				details.push_str(&goal::shorten(&finding.text, 500, &finding.key));
			}
		}
	}
}

fn finding(step: &StepOutline, what: &What, item: &StoredItem, by: Option<&str>) -> Result<Finding, Fault> {
	let (verdict, green) = match what {
		What::Checked { passed, .. } => (if *passed { "passed" } else { "did not pass" }, *passed),
		What::Reviewed { approved, .. } => (if *approved { "approved" } else { "not approved" }, *approved),
		What::Failed if item.status == Status::Canceled => ("canceled", false),
		What::Failed if item.status == Status::Rejected => ("rejected", false),
		What::Failed => ("could not run", false),
		_ => return Err(invalid()),
	};
	let by = by.map_or_else(|| "no worker reported".into(), |name| format!("by {name}"));
	let key = item.key.clone();
	let mut line = format!("- {} ({key}), {by}: {verdict}.", step.name);
	let text = if item.status == Status::Failed
		&& let Some(why) = &item.failure
	{
		goal::quote(&why.message)
	} else if let Some(result) = completed(item) {
		let values = result.output.as_ref().and_then(|o| o.get("values"));
		if step.kind == StepKind::Check
			&& let Some(values) = values
		{
			if values["timed_out"] == true {
				line.push_str(" Timed out.");
			}
			if let Some(exit) = values["exit_code"].as_u64() {
				line.push_str(&format!(" Exit code {exit}."));
			}
		}
		let findings = values.and_then(|v| v["findings"].as_str()).filter(|s| !s.is_empty());
		goal::quote(findings.unwrap_or(&result.summary))
	} else {
		String::new()
	};
	Ok(Finding { line, text, key, green })
}

fn decision(step: &StepOutline, choice: u32, by: &str, at: Timestamp, subject: &NodeSubject) -> Result<String, Fault> {
	let choice = step.options.get(choice.checked_sub(1).ok_or_else(invalid)? as usize).ok_or_else(invalid)?;
	let question = &step.name;
	let stop = if question.ends_with(['.', '?', '!']) { "" } else { "." };
	let answer = choice.escape_debug();
	let mut line = format!("Decided in this run: {question}{stop} {answer}, by {by}, a person, on {}.", at.0);
	if let Some(commit) = &subject.commit {
		line.push_str(&format!(" It is about exactly this commit: {commit}."));
	}
	Ok(line)
}

fn vote_input(outline: &Outline) -> &str {
	outline.reviewed.as_ref().map_or("ask_before_merge", |profile| &profile.vote_input)
}

fn phase(outline: &Outline, number: u32) -> Option<&str> {
	outline.states.iter().find(|s| s.number == number)?.library_phase()
}

// A merge can depend on the work alone, even when a separate order
// checked or approved it. Look at all orders before skipping a result.
fn completed_without_a_verdict(orders: &[Order], events: &[Event]) -> BTreeSet<u32> {
	let mut skip: BTreeSet<_> =
		events.iter().filter(|e| matches!(e.what, What::Worked { .. })).map(|e| e.order.0).collect();
	for order in orders {
		if let Order::Check { of, .. } | Order::Review { of, .. } | Order::Decide { of, .. } = order {
			skip.remove(&of.0);
		}
	}
	skip
}

impl ContractRunDoc {
	pub(super) async fn evidence_for(
		&self,
		cx: &mut Cx<'_>,
		outline: &Outline,
		subject: &NodeSubject,
		next: &StepOutline,
		needs: &Value,
	) -> Result<Notes, Fault> {
		let (orders, events) = turn::prefix(self).ok_or_else(invalid)?;
		let target = subject.of.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).ok_or_else(invalid)?;
		let original = self.steps.get(target).ok_or_else(invalid)?;
		let question = next.kind == StepKind::Decide;
		let work = next.kind == StepKind::Work;
		let mut notes = Notes::default();
		let mut answers = vec![];
		let mut parties = vec![];
		if question && let Some(by) = &original.by {
			parties.push(by.clone());
		}
		for event in &events {
			let i = event.order.0.checked_sub(1).ok_or_else(invalid)? as usize;
			let saved = self.steps.get(i).ok_or_else(invalid)?;
			if saved.subject.as_ref() != Some(subject) {
				continue;
			}
			let step = step_of(outline, orders.get(i).ok_or_else(invalid)?)?;
			match step.kind {
				StepKind::Check => {}
				StepKind::Review if question || work => {}
				StepKind::Decide if work && matches!(event.what, What::Decided { .. }) => {}
				_ => continue,
			}
			parties.extend(saved.by.clone());
			answers.push((saved, step, &event.what));
		}
		// A repair already receives its dependencies in the briefing. Keep
		// ordinary work unchanged unless it carries out a decision.
		let merging = self.run.ordered_in.and_then(|p| phase(outline, p)) == Some("Merging");
		if work && !merging && !answers.iter().any(|(_, _, what)| matches!(what, What::Decided { .. })) {
			return Ok(notes);
		}
		if !question && answers.is_empty() {
			return Ok(notes);
		}
		let people = cx.people_and_agents(&parties).await?;
		let mut names = std::collections::BTreeMap::new();
		for party in &parties {
			let name = match party {
				Party::Agent(id) => cx.agent(id).await?.agent.name,
				Party::Member(id) => people.get(id).map_or_else(|| id.to_string(), |m| m.display_name.clone()),
			};
			// Keep even a legacy display name on a single quoted line.
			names.insert(party_id(party), format!("{name:?}"));
		}
		let name = |s: &OrderedStep| s.by.as_ref().and_then(|by| names.get(party_id(by))).cloned();
		notes.author = name(original);
		let keys =
			answers.iter().filter(|(s, _, _)| s.ask.is_none()).map(|(s, _, _)| within(&self.workspace_id, &s.item));
		cx.tx.load::<ItemDoc>(keys.collect::<Vec<_>>()).await?;
		let mut safety = None;
		for (saved, step, what) in answers {
			let by = name(saved);
			if let What::Decided { choice, .. } = what {
				let ask = cx.ask(saved.ask.as_ref().ok_or_else(invalid)?).await?.ask;
				let at = ask.answered_at.ok_or_else(invalid)?;
				let by = by.ok_or_else(invalid)?;
				notes.decisions.push(decision(step, *choice, &by, at, subject)?);
			} else {
				let item = cx.item(&saved.item).await?;
				if phase(outline, saved.phase) == Some("Weighing") && matches!(what, What::Checked { passed: true, .. })
				{
					safety = step.run.as_deref();
				}
				notes.findings.push(finding(step, what, &item.item, by.as_deref())?);
			}
		}
		let vote = vote_input(outline);
		if work
			&& notes.decisions.is_empty()
			&& subject.commit.is_some()
			&& self.run.steps.open == 0
			&& needs[vote] == false
			&& merging
			&& let Some(check) = safety
			&& notes.findings.iter().all(|f| f.green)
		{
			notes.decisions.push(format!(
				"No person has to approve: {check} passed for this commit, and the run was started with {vote} = no."
			));
		}
		if question && next.release.is_none() {
			notes.earlier = self.earlier_rounds(cx, &orders, &events, target).await?;
		}
		Ok(notes)
	}

	// Follow the dependencies across a merge as well as a repair. Each
	// earlier work result and the orders used with it form one round.
	async fn earlier_rounds(
		&self,
		cx: &mut Cx<'_>,
		orders: &[Order],
		events: &[Event],
		target: usize,
	) -> Result<Vec<String>, Fault> {
		let mut rounds = std::collections::BTreeMap::<usize, BTreeSet<usize>>::new();
		let mut pending = BTreeSet::from([target]);
		while let Some(i) = pending.pop_last() {
			let Some(Order::Work { after, .. }) = orders.get(i) else { continue };
			for q in after {
				let j = q.0.checked_sub(1).ok_or_else(invalid)? as usize;
				let work = match orders[..i].get(j).ok_or_else(invalid)? {
					Order::Work { .. } => j,
					Order::Check { of, .. } | Order::Review { of, .. } | Order::Decide { of, .. } => {
						of.0.checked_sub(1).filter(|&n| (n as usize) < j).ok_or_else(invalid)? as usize
					}
					Order::End { .. } => return Err(invalid()),
				};
				pending.insert(work);
				rounds.entry(work).or_default().extend([work, j]);
			}
		}
		let skip = completed_without_a_verdict(orders, events);
		rounds.retain(|&i, _| !skip.contains(&(i as u32 + 1)));
		let items = rounds.values().flatten().map(|&i| within(&self.workspace_id, &self.steps[i].item));
		cx.tx.load::<ItemDoc>(items.collect::<Vec<_>>()).await?;
		let mut earlier = vec![];
		for round in rounds.into_values().rev() {
			let mut keys = vec![];
			for i in round {
				keys.push(cx.item(&self.steps[i].item).await?.item.key.clone());
			}
			earlier.push(keys.join(", "));
		}
		Ok(earlier)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use guild_contract_kit::kit::{Role, Step};

	#[test]
	fn merge_uses_the_outlines_vote_input() {
		let mut outline: Outline = serde_json::from_value(json!({
			"name":"Edit","roles":[],"needs":[],"commands":[],"states":[],"steps":[],
			"limits":{"steps":56,"at_once":3,"days":1}
		}))
		.unwrap();
		assert_eq!(vote_input(&outline), "ask_before_merge");
		outline.reviewed = Some(Reviewed {
			replans: 2,
			repairs: 3,
			vote_input: "vote".into(),
			plan_input: None,
			delegate_input: None,
			replan_choice: None,
		});
		assert_eq!(vote_input(&outline), "vote");
	}

	#[test]
	fn a_failed_build_stays_in_the_rounds_even_without_checks() {
		let work = |n| Order::Work { step: Step(n), role: Role(1), after: vec![] };
		let orders = [work(1), work(2), work(3), Order::Decide { step: Step(4), role: Role(2), of: OrderNo(3) }];
		let events = [
			Event { order: OrderNo(1), issued: 1, what: What::Worked { values: vec![] } },
			Event { order: OrderNo(2), issued: 2, what: What::Failed },
			Event { order: OrderNo(3), issued: 3, what: What::Worked { values: vec![] } },
		];
		assert_eq!(completed_without_a_verdict(&orders, &events), BTreeSet::from([1]));
	}
}
