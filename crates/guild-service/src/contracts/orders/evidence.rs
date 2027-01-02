//! The facts behind one result. Verdicts and choices come from accepted events,
//! in answer order. The corresponding items supply display text only.

use std::collections::BTreeMap;

use guild_contract::{ask::Answer, common::Timestamp, ids::RunId, work::Run};
use guild_contract_kit::kit::{Event, What};

use super::{super::turn, *};

#[derive(Default)]
pub(super) struct Notes {
	pub author: Option<String>,
	pub run_id: Option<RunId>,
	pub when_clear: Option<&'static str>,
	pub findings: Vec<Finding>,
	pub earlier: Vec<String>,
	/// Its text, its key and where a worker finds it.
	pub plan: Option<(String, String, String)>,
	show_reviews: bool,
	decisions: Vec<String>,
}

pub(super) struct Finding {
	pub line: String,
	pub text: String,
	pub key: String,
	pub source: String,
	pub problem: Option<String>,
	pub reported: bool,
}

impl Finding {
	pub(super) fn green(&self) -> bool {
		self.problem.is_none()
	}
}

impl Notes {
	pub fn for_worker(&self, details: &mut String) {
		for decision in &self.decisions {
			details.push_str("\n\n");
			details.push_str(decision);
		}
		if let Some((text, key, source)) = &self.plan {
			details.push_str(&format!("\n\nAccepted plan ({key}):{}", goal::shorten(text, 2000, source)));
		}
		if !self.findings.is_empty() {
			details.push_str("\n\nWhat was found about it:");
		}
		for finding in &self.findings {
			details.push('\n');
			details.push_str(&finding.line);
			if finding.reported {
				details.push_str("\nReport:");
				details.push_str(&finding.text);
			} else if (!finding.green() || self.show_reviews) && !finding.text.is_empty() {
				details.push_str("\nFindings:");
				details.push_str(&goal::shorten(&finding.text, 500, &finding.source));
			}
		}
	}
}

fn finding(
	step: &StepOutline,
	what: &What,
	item: &StoredItem,
	by: Option<&str>,
	run_id: Option<&RunId>,
) -> Result<Finding, Fault> {
	let (verdict, problem) = match what {
		What::Checked { passed: true, .. } => ("passed", None),
		What::Checked { passed: false, .. } => ("did not pass", Some("did not pass")),
		What::Reviewed { approved: true, .. } => ("approved", None),
		What::Reviewed { approved: false, .. } => ("not approved", Some("requested changes")),
		What::Failed if item.status == Status::Canceled => ("canceled", Some("was canceled")),
		What::Failed if item.status == Status::Rejected => ("rejected", Some("was rejected")),
		What::Failed => ("could not run", Some("could not run")),
		_ => return Err(invalid()),
	};
	let by = by.map_or_else(|| "no worker reported".into(), |name| format!("by {name}"));
	let key = item.key.clone();
	let mut line = format!("- {} ({key}), {by}: {verdict}.", step.name);
	let mut extra = String::new();
	let mut reported = false;
	let text = if item.status == Status::Failed
		&& let Some(why) = &item.failure
	{
		if let Some(id) = run_id {
			line.push_str(&format!(" See the log for run {id}."));
		}
		goal::quote(&why.message)
	} else if let Some(result) = completed(item) {
		let values = result.output.as_ref().and_then(|o| o.get("values"));
		if step.kind == StepKind::Check
			&& let Some(values) = values
			&& let Some(exit) = values["exit_code"].as_u64()
		{
			extra.push(' ');
			extra.push_str(&exit_description(values["timed_out"] == true, exit));
		}
		let report = values.filter(|_| step.kind == StepKind::Check).and_then(report).filter(|s| !s.trim().is_empty());
		reported = report.is_some();
		if step.report && !reported {
			extra.push_str(" Reason: no report.");
		}
		let findings = values.and_then(|v| v["findings"].as_str()).filter(|s| !s.is_empty());
		goal::quote(report.or(findings).unwrap_or(&result.summary))
	} else {
		String::new()
	};
	line.push_str(&extra);
	let problem = problem.map(|why| format!("- {} ({key}) {why}.{extra}", step.name));
	Ok(Finding { line, text, key, source: goal::source(item), problem, reported })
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

fn vote_input<'a>(outline: &'a Outline, state: &StateOutline) -> Option<&'a str> {
	let declared = outline.reviewed.as_ref().map(|profile| profile.vote_input.as_str());
	match outline.library_phase(state)? {
		"Merging" => Some(declared.unwrap_or("ask_before_merge")),
		"Deciding" if state.next.iter().any(|edge| phase(outline, edge.to) == Some("Merging")) => declared,
		_ => None,
	}
}

fn phase(outline: &Outline, number: u32) -> Option<&str> {
	outline.library_phase(outline.states.iter().find(|s| s.number == number)?)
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

async fn names<'a>(cx: &mut Cx<'_>, parties: &'a [Party]) -> Result<BTreeMap<&'a str, String>, Fault> {
	let people = cx.people_and_agents(parties).await?;
	let mut names = BTreeMap::new();
	for party in parties {
		let name = match party {
			Party::Agent(id) => cx.agent(id).await?.agent.name,
			Party::Member(id) => people.get(id).map_or_else(|| id.to_string(), |m| m.display_name.clone()),
		};
		// Keep even a legacy display name on a single quoted line.
		names.insert(party_id(party), format!("{name:?}"));
	}
	Ok(names)
}

fn ancestors(orders: &[Order], target: usize) -> Result<BTreeMap<usize, BTreeSet<usize>>, Fault> {
	let mut rounds = BTreeMap::<usize, BTreeSet<usize>>::new();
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
	Ok(rounds)
}

fn returned_plans<'a>(outline: &Outline, orders: &[Order], events: &'a [Event]) -> BTreeMap<usize, &'a Event> {
	let mut returned = BTreeMap::new();
	let Some(choice) = outline.reviewed.as_ref().and_then(|r| r.replan_choice.as_deref()) else { return returned };
	for event in events {
		let What::Decided { choice: selected, .. } = event.what else { continue };
		let Some(index) = event.order.0.checked_sub(1).map(|n| n as usize) else { continue };
		let Some(order @ Order::Decide { of, .. }) = orders.get(index) else { continue };
		if let Ok(step) = step_of(outline, order)
			&& super::super::in_phase(outline, step, "PlanDecision")
			&& let Some(answer) = selected.checked_sub(1)
			&& step.options.get(answer as usize).is_some_and(|s| s == choice)
			&& let Some(plan) = of.0.checked_sub(1)
		{
			returned.insert(plan as usize, event);
		}
	}
	returned
}

// The stored goal already names some answers. Only the others need
// fields at claim, but all their keys must open the same results.
struct Sources<'a> {
	results: BTreeMap<usize, &'static str>,
	answers: Vec<&'a Event>,
	in_goal: Vec<usize>,
}

impl Sources<'_> {
	fn indices(&self) -> impl Iterator<Item = usize> {
		self.results
			.keys()
			.copied()
			.chain(self.answers.iter().map(|e| e.order.0 as usize - 1))
			.chain(self.in_goal.iter().copied())
	}
}

impl ContractRunDoc {
	fn answers_about<'a>(
		&self,
		orders: &[Order],
		events: impl Iterator<Item = &'a Event>,
		subject: &NodeSubject,
		kind: StepKind,
		stage: Option<&str>,
	) -> Result<Vec<&'a Event>, Fault> {
		let mut answers = vec![];
		for event in events {
			let i = event.order.0.checked_sub(1).ok_or_else(invalid)? as usize;
			if self.steps.get(i).ok_or_else(invalid)?.subject.as_ref() != Some(subject) {
				continue;
			}
			match orders.get(i).ok_or_else(invalid)? {
				Order::Check { .. } => {}
				Order::Review { .. }
					if matches!(kind, StepKind::Work | StepKind::Decide) || stage == Some("Judging") => {}
				Order::Decide { .. } if kind == StepKind::Work && matches!(event.what, What::Decided { .. }) => {}
				_ => continue,
			}
			answers.push(event);
		}
		if kind == StepKind::Work
			&& stage != Some("Merging")
			&& !answers.iter().any(|e| matches!(e.what, What::Decided { .. }))
		{
			answers.clear();
		}
		Ok(answers)
	}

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
		let state = outline.states.iter().find(|s| Some(s.number) == self.run.ordered_in);
		let stage = state.and_then(|s| outline.library_phase(s));
		let merging = stage == Some("Merging");
		let extended = outline.reviewed.as_ref().is_some_and(|r| r.delegate_input.is_some());
		let mut notes = Notes { show_reviews: extended && (merging || stage == Some("Judging")), ..Notes::default() };
		let returned = returned_plans(outline, &orders, &events);
		let mut answers = vec![];
		if matches!(stage, Some("Planning" | "Challenging")) && !returned.is_empty() {
			let earlier = ancestors(&orders, target)?;
			answers.extend(earlier.keys().filter_map(|plan| returned.get(plan).copied()));
		}
		if extended
			&& (question || stage == Some("Judging"))
			&& phase(outline, original.phase) != Some("Planning")
			&& let Some(&i) = ancestors(&orders, target)?
				.keys()
				.rev()
				.find(|&&i| phase(outline, self.steps[i].phase) == Some("Planning") && !returned.contains_key(&i))
		{
			let plan = cx.item(&self.steps[i].item).await?;
			if let Some(result) = completed(&plan.item) {
				notes.plan = Some((goal::quote(&result.summary), plan.item.key.clone(), goal::source(&plan.item)));
			}
		}
		answers.extend(self.answers_about(&orders, events.iter(), subject, next.kind, stage)?);
		let mut parties: Vec<_> =
			answers.iter().filter_map(|e| self.steps[e.order.0 as usize - 1].by.clone()).collect();
		if question && let Some(by) = &original.by {
			parties.push(by.clone());
		}
		if !question && answers.is_empty() {
			return Ok(notes);
		}
		let names = names(cx, &parties).await?;
		let name = |s: &OrderedStep| s.by.as_ref().and_then(|by| names.get(party_id(by))).cloned();
		notes.author = name(original);
		notes.run_id.clone_from(&original.run_id);
		let keys = answers
			.iter()
			.map(|e| &self.steps[e.order.0 as usize - 1])
			.filter(|s| s.ask.is_none())
			.map(|s| within(&self.workspace_id, &s.item));
		cx.tx.load::<ItemDoc>(keys.collect::<Vec<_>>()).await?;
		let mut safety = BTreeMap::new();
		for event in answers {
			let i = event.order.0 as usize - 1;
			let (saved, step, what) = (&self.steps[i], step_of(outline, &orders[i])?, &event.what);
			let by = name(saved);
			if let What::Decided { choice, .. } = what {
				let ask = cx.ask(saved.ask.as_ref().ok_or_else(invalid)?).await?.ask;
				let at = ask.answered_at.ok_or_else(invalid)?;
				let by = by.ok_or_else(invalid)?;
				let subject = saved.subject.as_ref().ok_or_else(invalid)?;
				let mut line = decision(step, *choice, &by, at, subject)?;
				if phase(outline, saved.phase) == Some("PlanDecision")
					&& let Order::Decide { of, .. } = &orders[i]
				{
					let plan = self.steps.get(of.0.checked_sub(1).ok_or_else(invalid)? as usize).ok_or_else(invalid)?;
					let key = &cx.item(&plan.item).await?.item.key;
					line.push_str(&format!(" This decision concerns plan {key}."));
					if let Some(Answer::Question { note: Some(feedback), .. }) = ask.answer {
						line.push_str(&format!("\n\nFeedback for plan {key}:{}", goal::quote(&feedback)));
					}
				}
				notes.decisions.push(line);
			} else {
				let item = cx.item(&saved.item).await?;
				match (phase(outline, saved.phase), what) {
					(Some("Weighing" | "RiskChecks"), What::Checked { passed: true, .. }) => {
						safety.insert(step.number, step.run.as_deref().ok_or_else(invalid)?);
					}
					(Some("Judging"), What::Reviewed { approved: true, .. }) if merging => {
						let judge = by.as_deref().ok_or_else(invalid)?;
						let commit = subject.commit.as_deref().ok_or_else(invalid)?;
						notes
							.decisions
							.push(format!("Approved by {judge}, the judge, for exactly this commit: {commit}."));
					}
					_ => {}
				}
				notes.findings.push(finding(step, what, &item.item, by.as_deref(), saved.run_id.as_ref())?);
			}
		}
		if matches!(stage, Some("Repairing" | "Judging")) {
			notes.findings.sort_by_key(Finding::green);
		}
		let vote = state.and_then(|s| vote_input(outline, s));
		if work
			&& merging
			&& notes.decisions.is_empty()
			&& subject.commit.is_some()
			&& self.run.steps.open == 0
			&& let Some(vote) = vote
			&& needs[vote] == false
			&& safety.len() == if extended { 2 } else { 1 }
			&& notes.findings.iter().all(Finding::green)
		{
			let check = safety.into_values().collect::<Vec<_>>().join(" and ");
			notes.decisions.push(format!(
				"No person has to approve: {check} passed for this commit, and the run was started with {vote} = no."
			));
		}
		if question {
			notes.when_clear = match stage {
				Some("PlanDecision") => Some("The plan is waiting for your answer."),
				_ if notes.findings.is_empty() => None,
				Some("Deciding") if next.release.is_some() && vote.is_some_and(|name| needs[name] == true) => {
					Some("Every check and review that ran passed, and this run asks before every merge.")
				}
				_ => Some("Every check and review of this result passed. This workflow asks a person here."),
			};
			if next.release.is_none() {
				notes.earlier = self.earlier_rounds(cx, &orders, &events, target).await?;
			}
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
		let mut rounds = ancestors(orders, target)?;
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

	fn sources<'a>(
		&self,
		outline: &Outline,
		orders: &[Order],
		events: &'a [Event],
		index: usize,
		holder: &Party,
	) -> Result<Sources<'a>, Fault> {
		let held = self.steps.get(index).ok_or_else(invalid)?;
		let stage = phase(outline, held.phase);
		let mut results = BTreeMap::new();
		let mut answers = vec![];
		let mut subject = held.subject.as_ref();
		let order = orders.get(index).ok_or_else(invalid)?;
		let target = match order {
			Order::Review { of, .. } => of.0 as usize - 1,
			Order::Work { .. } => index,
			_ => return Ok(Sources { results, answers, in_goal: vec![] }),
		};
		let earlier = ancestors(orders, target)?;
		let returned = returned_plans(outline, orders, events);
		match order {
			Order::Review { step, of, .. } => {
				results.insert(target, "Result under review");
				answers.extend(events.iter().filter(|event| {
					event.issued as usize > index
						&& matches!(&orders[event.order.0 as usize - 1], Order::Check { of: q, .. } if q == of)
				}));
				let reviews = events.iter().filter(|event| {
					matches!(event.what, What::Reviewed { of: q, .. } if earlier.contains_key(&(q.0 as usize - 1)) && !returned.contains_key(&(q.0 as usize - 1)))
						&& matches!(&orders[event.order.0 as usize - 1], Order::Review { step: old, .. } if old == step)
				});
				// Events are in answer order. A tie goes to the last review.
				answers.extend(
					reviews.max_by_key(|event| self.steps[event.order.0 as usize - 1].by.as_ref() == Some(holder)),
				);
			}
			Order::Work { after, .. } => {
				let mut dependencies = BTreeSet::new();
				for event in events.iter().filter(|e| after.contains(&e.order)) {
					let i = event.order.0 as usize - 1;
					let result = match &orders[i] {
						Order::Review { of, .. } | Order::Check { of, .. } => {
							answers.push(event);
							of.0 as usize - 1
						}
						Order::Decide { of, .. } => of.0 as usize - 1,
						Order::Work { .. } if matches!(event.what, What::Worked { .. }) => i,
						_ => continue,
					};
					dependencies.insert(result);
					if result != i || matches!(stage, Some("Merging" | "Repairing")) {
						results.insert(result, "Earlier result");
					}
				}
				// A text result has no commit to pin on the work order. Its checks,
				// reviews and decisions still identify it when all dependencies agree.
				if subject.is_none()
					&& let Some(&only) = dependencies.first().filter(|_| dependencies.len() == 1)
				{
					let number = (only + 1).to_string();
					subject = self.steps[..index].iter().filter_map(|s| s.subject.as_ref()).find(|s| s.of == number);
				}
			}
			_ => unreachable!(),
		}
		let mut in_goal = vec![];
		if !results.is_empty()
			&& let Some(&plan) = earlier.keys().rev().find(|&&i| {
				phase(outline, self.steps[i].phase) == Some("Planning")
					&& !returned.contains_key(&i)
					&& !events
						.iter()
						.any(|e| matches!(e.what, What::Reviewed { of, approved: false, .. } if of.0 as usize == i + 1))
			}) {
			if stage == Some("Judging") {
				in_goal.push(plan);
			} else {
				results.insert(plan, "Plan");
			}
		}
		results.retain(|&i, _| {
			events.iter().any(|e| e.order.0 as usize == i + 1 && matches!(e.what, What::Worked { .. }))
		});
		if let Some(subject) = subject {
			let prior = events.iter().filter(|e| e.issued as usize <= index);
			let kind = step_of(outline, order)?.kind;
			for answer in self.answers_about(orders, prior, subject, kind, stage)? {
				if !matches!(answer.what, What::Decided { .. }) && !answers.contains(&answer) {
					in_goal.push(answer.order.0 as usize - 1);
				}
			}
		}
		Ok(Sources { results, answers, in_goal })
	}
}

impl Cx<'_> {
	pub(crate) async fn in_briefing(&mut self, who: &Who, item: &StoredItem) -> Result<bool, Fault> {
		let (Who::Agent(agent, _), Some(link), Some(closed)) = (who, &item.step, item.closed_at) else {
			return Ok(false);
		};
		let Some(doc) = self.tx.get::<ContractRunDoc>(&within(&self.workspace_id(), &link.run_item_id)).await? else {
			return Ok(false);
		};
		if doc.erased || doc.run.ended_at.is_some() {
			return Ok(false);
		}
		let query = Query::default().is("active_holder", agent.id.as_str());
		// Orders in the same turn can answer after this agent received its briefing.
		let held = self
			.tx
			.sift(query, |run: RunDoc| {
				if closed > run.run.started_at {
					return None;
				}
				doc.steps.iter().position(|step| step.item == run.run.work_item_id)
			})
			.await?;
		if held.is_empty() {
			return Ok(false);
		}
		let version = doc.version(self).await?;
		let (orders, events) = turn::prefix(&doc).ok_or_else(invalid)?;
		let holder = Party::Agent(agent.id.clone());
		for index in held {
			let sources = doc.sources(&version.version.outline, &orders, &events, index, &holder)?;
			if sources.indices().any(|i| doc.steps[i].item == item.id) {
				return Ok(true);
			}
		}
		Ok(false)
	}

	// A department chooses the reviewer at claim. A check issued in the
	// same turn may also have answered since the review was ordered.
	pub(crate) async fn brief_step(&mut self, item: &mut StoredItem, run: &Run) -> Result<(), Fault> {
		let link = item.step.as_ref().ok_or_else(invalid)?;
		if !matches!(link.kind, StepKind::Review | StepKind::Work) {
			return Ok(());
		}
		let doc: ContractRunDoc =
			self.tx.get(&within(&self.workspace_id(), &link.run_item_id)).await?.ok_or_else(invalid)?;
		let (orders, events) = turn::prefix(&doc).ok_or_else(invalid)?;
		let index = link.number.checked_sub(1).ok_or_else(invalid)? as usize;
		let version = doc.version(self).await?;
		let outline = &version.version.outline;
		let sources = doc.sources(outline, &orders, &events, index, &run.holder)?;
		if sources.indices().next().is_none() {
			return Ok(());
		}
		let keys = sources.indices().map(|i| within(&doc.workspace_id, &doc.steps[i].item)).collect::<Vec<_>>();
		let Sources { results, answers, in_goal } = sources;
		self.tx.load::<ItemDoc>(keys).await?;
		let mut references = vec![];
		for i in in_goal {
			let prior = &self.item(&doc.steps[i].item).await?.item;
			references.push((prior.key.clone(), goal::source(prior)));
		}
		let parties: Vec<_> = answers.iter().filter_map(|e| doc.steps[e.order.0 as usize - 1].by.clone()).collect();
		let names = names(self, &parties).await?;
		let mut fields = vec![];
		for (i, label) in results {
			let prior = self.item(&doc.steps[i].item).await?;
			goal::result_fields(&prior.item, label, &mut fields);
		}
		let first_finding = fields.len();
		for event in answers {
			let i = event.order.0 as usize - 1;
			let saved = &doc.steps[i];
			let prior = self.item(&saved.item).await?;
			if prior.item.closed_at.is_none_or(|at| at > run.started_at) {
				continue;
			}
			let by = saved.by.as_ref().and_then(|p| names.get(party_id(p))).map(String::as_str);
			let step = step_of(outline, &orders[i])?;
			let mut found = finding(step, &event.what, &prior.item, by, saved.run_id.as_ref())?;
			if link.kind == StepKind::Review && step.kind == StepKind::Review {
				// A new plan replaces the earlier one. A repair changes the same work.
				let scope = if super::super::in_phase(outline, step, "Challenging") {
					"\nThis was found about an earlier plan. Yours is a new plan, so check all of it.\n"
				} else {
					"\nConfirm the difference from the earlier review without starting again.\n"
				};
				found.line.insert_str(0, scope);
				if let Some(commit) = saved.subject.as_ref().and_then(|s| s.commit.as_deref()) {
					found.line.push_str(&format!(" Previous commit {commit}."));
				}
			}
			let source = std::mem::take(&mut found.source);
			fields.push(goal::finding_field(found, source));
		}
		if matches!(phase(outline, doc.steps[index].phase), Some("Repairing" | "Judging")) {
			goal::negative_first(&mut fields[first_finding..]);
		}
		let own = goal::source(item);
		goal::supplement(&mut item.goal, &own, fields, references);
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use guild_contract_kit::kit::{Role, Step};

	#[test]
	fn a_vote_input_only_explains_a_decision_that_leads_to_a_merge() {
		let mut outline: Outline = serde_json::from_value(json!({
			"name":"Edit","roles":[],"needs":[],"commands":[],"steps":[],
			"states":[
				{"number":1,"name":"Deciding","steps":[1],"next":[{"to":2}]},
				{"number":2,"name":"Merge","phase":"Merging","steps":[2],"next":[]}
			],
			"limits":{"steps":56,"at_once":3,"days":1}
		}))
		.unwrap();
		assert_eq!(vote_input(&outline, &outline.states[0]), None);
		assert_eq!(vote_input(&outline, &outline.states[1]), Some("ask_before_merge"));
		outline.reviewed = Some(Reviewed {
			replans: 2,
			repairs: 3,
			vote_input: "vote".into(),
			plan_input: None,
			delegate_input: None,
			replan_choice: None,
		});
		assert_eq!(vote_input(&outline, &outline.states[0]), Some("vote"));
		assert_eq!(vote_input(&outline, &outline.states[1]), Some("vote"));
		outline.states[0].next.clear();
		assert_eq!(vote_input(&outline, &outline.states[0]), None);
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
