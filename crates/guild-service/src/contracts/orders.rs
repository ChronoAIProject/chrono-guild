use guild_contract::{
	ask::AskBody,
	common::{Assignee, Party},
	confirmation::body_digest,
	contracts::*,
	ids::MemberId,
	lifecycle::Status,
	runtime::{Agent, AgentState},
	values::{ExpectedValue, ValueType, commit_id, requires_values},
	work::{CreateWorkItem, Submission},
};
use guild_contract_kit::kit::{Order, OrderNo, Outcome};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::{
	runs::{end, invalid, item},
	turn::Checked,
};
use crate::{
	boxed::boxed,
	cx::{Cx, Who},
	docs::*,
	fault::Fault,
	store::Query,
	texts::Clean,
	work,
};

mod evidence;
pub(super) mod goal;

pub(super) fn step_of<'a>(outline: &'a Outline, order: &Order) -> Result<&'a StepOutline, Fault> {
	let step = match order {
		Order::Work { step, .. }
		| Order::Review { step, .. }
		| Order::Decide { step, .. }
		| Order::Check { step, .. } => step,
		Order::End { .. } => return Err(invalid()),
	};
	outline.steps.get(step.0.checked_sub(1).ok_or_else(invalid)? as usize).ok_or_else(invalid)
}

fn expected(name: &str, kind: ValueType) -> ExpectedValue {
	ExpectedValue { name: name.into(), kind, choices: vec![], required: true, description: String::new() }
}

fn last_plan<'a>(outline: &'a Outline, step: &StepOutline, rounds: guild_contract_kit::kit::Rounds) -> Option<&'a str> {
	if rounds.used == rounds.limit && super::in_phase(outline, step, "PlanDecision") {
		return outline.reviewed.as_ref()?.replan_choice.as_deref();
	}
	None
}

struct Child<'a> {
	step: &'a StepOutline,
	choices: Vec<String>,
	wanted: CreateWorkItem,
	subject: Option<NodeSubject>,
}

fn subject(q: OrderNo, result: &Submission, expected: &[ExpectedValue]) -> Result<NodeSubject, Fault> {
	let digest = body_digest(&serde_json::to_vec(result).map_err(Fault::internal)?);
	let (commit, _) = revision(result, expected);
	Ok(NodeSubject { of: q.0.to_string(), digest: Some(digest), commit: commit.map(str::to_owned) })
}

// Older outlines could declare more than one commit. The digest still
// identifies the result, even if there is no single revision to check.
pub(super) fn revision<'a>(result: &'a Submission, expected: &[ExpectedValue]) -> (Option<&'a str>, bool) {
	let values = result.output.as_ref().and_then(|v| v.get("values"));
	let mut ids =
		expected.iter().filter(|e| e.kind == ValueType::Commit).filter_map(|e| values?.get(&e.name)?.as_str());
	let commit = ids.next().or_else(|| values?.get("commit")?.as_str().filter(|s| commit_id(s)));
	if ids.any(|other| Some(other) != commit) { (None, true) } else { (commit, false) }
}

// A spend decision can leave a submission on a canceled or rejected item.
fn completed(item: &StoredItem) -> Option<&Submission> {
	item.result.as_ref().filter(|_| item.status == Status::Completed)
}

// A new result may name another branch or keep the branch it received.
fn describe(
	details: &mut String,
	input: &mut Value,
	target: &ItemDoc,
	subject: &NodeSubject,
	kind: StepKind,
) -> Result<(), Fault> {
	input["subject"] = json!(subject);
	let item = &target.item;
	let name = &item.step.as_ref().ok_or_else(invalid)?.name;
	let values = completed(item).and_then(|r| r.output.as_ref()).and_then(|v| v.get("values"));
	if matches!(kind, StepKind::Check | StepKind::Review) {
		details.push_str(&format!("\n\nAbout the result of order {}, {name}.", subject.of));
		if let Some(failure) = &item.failure {
			details.push_str(&format!("\n\n{name} failed:{}", goal::quote(&failure.message)));
		} else if item.status == Status::Rejected {
			details.push_str(&format!("\n\n{name} was rejected."));
		} else if item.status == Status::Canceled {
			details.push_str(&format!("\n\n{name} was canceled."));
		}
	}
	if let Some(commit) = &subject.commit {
		let source: Value = item
			.input
			.as_ref()
			.map(|v| serde_json::from_str(v.get()))
			.transpose()
			.map_err(Fault::internal)?
			.unwrap_or_default();
		let returned = values.and_then(|v| v["branch"].as_str());
		let branch = returned.or_else(|| source["branch"].as_str()).or_else(|| source["needs"]["branch"].as_str());
		input["commit"] = json!(commit);
		if let Some(branch) = branch {
			input["branch"] = json!(branch);
			let from_needs = input["branch"] == input["needs"]["branch"];
			// Leave room for the commit and the command. A worker can also
			// name a branch that differs from the one in the run inputs.
			let fits = work::small("input", Some(input)).is_ok();
			if !fits {
				input.as_object_mut().ok_or_else(invalid)?.remove("branch");
			}
			if kind != StepKind::Decide {
				let (separator, label) = goal::branch_label(branch);
				if fits && label.chars().count() <= 8_000 {
					details.push_str(&format!("\n\nBranch{separator}{label}"));
				} else if from_needs {
					details.push_str("\n\nBranch (see input.needs.branch)");
				} else if fits {
					details.push_str("\n\nBranch (see input.branch)");
				} else {
					details.push_str(&format!("\n\nBranch (see the result of order {}, {name})", subject.of));
				}
			}
		}
	}
	if matches!(kind, StepKind::Check | StepKind::Review)
		&& let Some(values) = values
	{
		for field in &item.expected_values {
			if field.kind == ValueType::Url
				&& let Some(link) = values[&field.name].as_str()
			{
				details.push_str(&format!("\n\n{}: {link}", field.name));
			}
		}
	}
	Ok(())
}

// The starter can differ from the person who approved the version.
pub(super) async fn available(
	cx: &mut Cx<'_>,
	who: &Who,
	originator: &MemberId,
	assignee: &Assignee,
	field: &str,
	values: bool,
	check: Option<&StepOutline>,
) -> Result<(), Fault> {
	if let Some(agent) = eligible(cx, who, originator, assignee, field, values, check).await?
		&& (!agent.enabled || agent.state != AgentState::Active)
	{
		return Err(Fault::field(field, "choose an active agent that can take work here"));
	}
	Ok(())
}

// Approval and start require an active agent. During a run the queue
// holds work for an eligible agent that is paused or switched off.
async fn eligible(
	cx: &mut Cx<'_>,
	who: &Who,
	originator: &MemberId,
	assignee: &Assignee,
	field: &str,
	values: bool,
	check: Option<&StepOutline>,
) -> Result<Option<Agent>, Fault> {
	if let Assignee::Department { id, role } = assignee {
		cx.open_department(id, field).await?;
		if let Some(role) = role {
			cx.role_is_there(id, role, field).await?;
		}
		return Ok(None);
	}
	cx.check_party(who, originator, assignee, field).await.map_err(|e| match e {
		Fault::Refused(r) if r.code == guild_contract::error::ErrorCode::Forbidden => {
			Fault::field(field, "the agent’s access settings prevent this assignment")
		}
		other => other,
	})?;
	let Assignee::Agent(id) = assignee else { return Ok(None) };
	let agent = cx.agent(id).await?.agent;
	if (agent.calls_by_itself && agent.key_ids.is_empty())
		|| !matches!(agent.state, AgentState::Active | AgentState::Paused)
		|| cx.working_connection(&agent).await?.is_none()
	{
		return Err(Fault::field(field, "choose an active agent that can take work here"));
	}
	if values && !agent.returns_values() {
		return Err(Fault::field(
			field,
			"this agent returns text only. Choose one that can return the required values",
		));
	}
	if let Some(step) = check {
		check_command(&agent, step)?;
	}
	Ok(Some(agent))
}

pub(super) fn check_command(agent: &Agent, step: &StepOutline) -> Result<(), Fault> {
	let name = step.run.as_deref().ok_or_else(invalid)?;
	let supports = |part: &str| agent.supports.iter().any(|s| s == part);
	let field = format!("/checks/{name}");
	if !supports("commands") || !agent.capabilities.contains(&format!("command:{name}")) {
		return Err(Fault::field(field, format!("choose an agent that offers the command {name}")));
	}
	if step.report && !supports(CHECK_REPORTS) {
		return Err(Fault::field(field, format!("choose an agent that can report what {name} checked")));
	}
	Ok(())
}

pub(super) fn report(values: &Value) -> Option<&str> {
	values["report"].as_str().filter(|s| s.len() <= MAX_CHECK_REPORT_BYTES)
}

pub(super) fn exit_description(timed_out: bool, code: u64) -> String {
	let timeout = if timed_out { "Timed out. " } else { "" };
	format!("{timeout}Exit code {code}.")
}

impl ContractRunDoc {
	pub(super) async fn result(&self, cx: &mut Cx<'_>, q: OrderNo) -> Result<(ItemDoc, NodeSubject), Fault> {
		let saved = self.steps.get(q.0.checked_sub(1).ok_or_else(invalid)? as usize).ok_or_else(invalid)?;
		let doc = cx.item(&saved.item).await?;
		let subject = if doc.item.status == Status::Completed {
			subject(q, doc.item.result.as_ref().ok_or_else(invalid)?, &doc.item.expected_values)?
		} else if doc.item.status.is_terminal() {
			// An escalation can name a failure, including a canceled order.
			let item = &doc.item;
			let record = (&item.id, &saved.run_id, item.status, item.closed_at, &item.failure);
			let digest = body_digest(&serde_json::to_vec(&record).map_err(Fault::internal)?);
			NodeSubject { of: q.0.to_string(), digest: Some(digest), commit: None }
		} else {
			return Err(invalid());
		};
		Ok((doc, subject))
	}

	// Several dependencies can refer to the same work. Never pick one
	// among unrelated results as the target of the whole order.
	async fn dependencies(
		&self,
		cx: &mut Cx<'_>,
		after: &[OrderNo],
		details: &mut String,
		wanted: &mut CreateWorkItem,
		input: &mut Value,
	) -> Result<Option<(ItemDoc, NodeSubject)>, Fault> {
		let mut refs = vec![];
		let mut results = BTreeSet::new();
		let mut pinned = vec![];
		for q in after {
			let saved = self.steps.get(q.0.checked_sub(1).ok_or_else(invalid)? as usize).ok_or_else(invalid)?;
			let prior = cx.item(&saved.item).await?;
			let status = prior.item.status;
			let step = prior.item.step.as_ref().ok_or_else(invalid)?;
			let state = word(status);
			details.push_str(if refs.is_empty() { "\n\n" } else { "\n" });
			details.push_str(&format!("Builds on order {}, {}: {state}.", q.0, step.name));
			refs.push(json!({"order":q.0,"work_item_id":saved.item,"status":state}));
			if step.kind == StepKind::Work {
				if status == Status::Completed {
					results.insert(q.0);
				}
			} else if let Some(subject) = &saved.subject {
				results.insert(subject.of.parse().map_err(|_| invalid())?);
				pinned.push(subject);
			}
			// An answered failure is an input, never a blocker waiting for a person.
			if status == Status::Completed && !wanted.blocked_by.contains(&saved.item) {
				wanted.blocked_by.push(saved.item.clone());
			}
		}
		if !refs.is_empty() {
			input["after"] = json!(refs);
		}
		let Some(&number) = results.first().filter(|_| results.len() == 1) else { return Ok(None) };
		let (target, subject) = self.result(cx, OrderNo(number)).await?;
		if pinned.iter().any(|s| **s != subject) {
			return Err(invalid());
		}
		Ok(Some((target, subject)))
	}

	async fn prepare<'a>(
		&mut self,
		cx: &mut Cx<'_>,
		who: &Who,
		root: &ItemDoc,
		outline: &'a Outline,
		turn: &Checked,
		index: usize,
	) -> Result<Child<'a>, Fault> {
		let order = &turn.new[index];
		let step = step_of(outline, order)?;
		let mut details = String::new();
		let mut priority = String::new();
		let mut wanted = item(&step.name);
		if outline.reviewed.is_some() && matches!(step.kind, StepKind::Check | StepKind::Review) {
			wanted.limits.max_attempts = Some(2);
		}
		wanted.parent_id = Some(root.item.id.clone());
		wanted.project_id = root.item.project_id.clone();
		wanted.priority = root.item.priority;
		let mut input: Value = root
			.item
			.input
			.as_ref()
			.map(|v| serde_json::from_str(v.get()))
			.transpose()
			.map_err(Fault::internal)?
			.ok_or_else(invalid)?;
		let target = match order {
			Order::Review { of, .. } | Order::Decide { of, .. } | Order::Check { of, .. } => {
				let (target, subject) = self.result(cx, *of).await?;
				if let Some(name) = &step.run
					&& completed(&target.item).is_some_and(|r| revision(r, &target.item.expected_values).1)
				{
					return Err(Fault::field(
						format!("/checks/{name}"),
						"the result names different commits, so the command has no single commit to check",
					));
				}
				if step.kind != StepKind::Decide {
					wanted.checks_id = Some(target.item.id.clone());
				}
				if target.item.status == Status::Completed {
					wanted.blocked_by.push(target.item.id.clone());
				}
				Some((target, subject))
			}
			Order::Work { after, .. } => self.dependencies(cx, after, &mut details, &mut wanted, &mut input).await?,
			Order::End { .. } => return Err(invalid()),
		};
		let assignee = if let Some(command) = &step.run {
			if step.kind != StepKind::Check || !outline.commands.contains(command) {
				return Err(invalid());
			}
			let mut check = json!({"run":command});
			if let Some(commit) = target.as_ref().and_then(|(_, s)| s.commit.as_ref()) {
				check["commit"] = json!(commit);
			}
			input["check"] = check;
			Assignee::Agent(self.approval.checks.get(command).ok_or_else(invalid)?.clone())
		} else {
			let name = step.role.as_ref().ok_or_else(invalid)?;
			self.approval.roles.get(name).ok_or_else(invalid)?.clone()
		};
		let subject = if let Some((target, subject)) = target {
			// A work order can build on a text decision too. Only commit-bearing
			// dependencies have a pinned subject in the stored work order.
			let pinned = step.kind != StepKind::Work || subject.commit.is_some();
			let notes = if step.kind == StepKind::Check {
				evidence::Notes::default()
			} else {
				boxed(|| self.evidence_for(cx, outline, &subject, step, &input["needs"])).await?
			};
			if pinned {
				describe(&mut details, &mut input, &target, &subject, step.kind)?;
			}
			if step.kind == StepKind::Decide {
				wanted.goal = goal::question(
					outline,
					step,
					&target.item,
					&subject,
					notes,
					turn.rounds,
					(&root.item.key, &input),
				)?;
			} else {
				if let Some(commit) = &subject.commit {
					priority.push_str(&format!("\n\nCommit {commit}"));
				}
				notes.for_worker(&mut priority);
			}
			pinned.then_some(subject)
		} else {
			None
		};
		wanted.expected_values = match step.kind {
			StepKind::Work => step.gives.clone(),
			StepKind::Check => vec![
				expected("command", ValueType::Text),
				expected("exit_code", ValueType::Number),
				expected("duration_ms", ValueType::Number),
				expected("output_sha256", ValueType::Text),
			],
			StepKind::Review => vec![
				ExpectedValue {
					description: "True if the work can go on as it is. False if something has to change first.".into(),
					..expected("approved", ValueType::Boolean)
				},
				ExpectedValue {
					required: false,
					description: "What has to change, one point after the other, so that the next worker can act on it without asking.".into(),
					..expected("findings", ValueType::Text)
				},
			],
			StepKind::Decide if matches!(assignee, Assignee::Member(_)) => vec![],
			_ => return Err(invalid()),
		};
		if step.report {
			wanted.expected_values.push(ExpectedValue {
				required: false,
				description: "Up to 2,048 bytes of UTF-8. A blank or missing report fails the check.".into(),
				..expected("report", ValueType::Text)
			});
		}
		if matches!(step.kind, StepKind::Review | StepKind::Check)
			&& subject.as_ref().is_some_and(|s| s.commit.is_some())
		{
			wanted.expected_values.push(expected("commit", ValueType::Commit));
		}
		if step.kind != StepKind::Decide {
			wanted.goal = goal::compose(outline, step, &turn.new, index, &input["needs"], &priority, &details);
		}
		wanted.input = Some(input);
		wanted.assignee = Some(assignee.clone());
		cx.check_parts(&mut wanted, &Clean::default()).await?;
		let field = match &step.run {
			Some(name) => format!("/checks/{name}"),
			None => format!("/roles/{}", step.role.as_ref().ok_or_else(invalid)?),
		};
		super::binding(outline, step, &assignee, &field)?;
		if !self.events.is_empty() {
			eligible(
				cx,
				who,
				&root.item.originator,
				&assignee,
				&field,
				requires_values(&wanted.expected_values),
				(step.kind == StepKind::Check).then_some(step),
			)
			.await?;
		}
		if let Some(role) = outline.roles.iter().find(|r| Some(&r.name) == step.role.as_ref()) {
			let party = match &assignee {
				Assignee::Member(id) => Some(Party::Member(id.clone())),
				Assignee::Agent(id) => Some(Party::Agent(id.clone())),
				Assignee::Department { .. } => None,
			};
			if let Some(party) = party {
				let reviewed = subject.as_ref().filter(|_| step.kind == StepKind::Review);
				boxed(|| self.independent(cx, outline, role, &party, reviewed, None)).await?;
			}
		}
		cx.check_people(who, &root.item.originator, &wanted, None).await.map_err(|e| match e {
			Fault::Refused(r) => Fault::field(field, r.detail),
			other => other,
		})?;
		let mut choices = step.options.clone();
		if let Some(choice) = last_plan(outline, step, turn.rounds) {
			choices.retain(|v| v != choice);
		}
		Ok(Child { step, wanted, subject, choices })
	}

	async fn issue(&mut self, cx: &mut Cx<'_>, root: &mut ItemDoc, child: Child<'_>) -> Result<(), Fault> {
		let Child { step, wanted, subject, choices } = child;
		let mut created = boxed(|| cx.create(wanted, root.item.originator.clone(), Some(root), None, None)).await?;
		root.note_child();
		self.run.steps.ordered += 1;
		self.run.steps.open += 1;
		created.item.step = Some(WorkItemStep {
			run_item_id: root.item.id.clone(),
			number: self.run.steps.ordered,
			step: Some(step.number),
			version: Some(self.run.version),
			kind: step.kind,
			name: step.name.clone(),
			role: step.role.clone(),
		});
		let ask = if step.kind == StepKind::Decide {
			let Some(Assignee::Member(id)) = created.item.assignee.clone() else { return Err(invalid()) };
			let body = AskBody::Question { text: created.item.goal.clone(), choices, closed: true };
			Some(boxed(|| cx.put_ask(&mut created, Party::Member(id), body, None)).await?.id)
		} else {
			None
		};
		self.steps.push(OrderedStep {
			item: created.item.id.clone(),
			phase: self.run.ordered_in.ok_or_else(invalid)?,
			subject,
			ask,
			by: None,
			owner: None,
			run_id: None,
		});
		cx.tx.put(&created).await
	}

	pub(super) async fn apply(
		&mut self,
		cx: &mut Cx<'_>,
		who: &Who,
		root: &mut ItemDoc,
		outline: &Outline,
		turn: Checked,
		fuel: u64,
	) -> Result<(), Fault> {
		self.record(cx, &turn, fuel).await?;
		if let [Order::End { outcome, of }] = turn.new.as_slice() {
			self.run.steps.ordered += 1;
			let state = match outcome {
				Outcome::Done => {
					let (item, _) = self.result(cx, of.ok_or_else(invalid)?).await?;
					root.item.result = item.item.result.clone();
					ContractRunState::Done
				}
				Outcome::Stopped => ContractRunState::Stopped,
			};
			return boxed(|| self.finish(cx, root, state, end(ContractEndReason::Contract, None), of.map(|q| q.0)))
				.await;
		}
		let mut limits = cx.limits(&root.item).await?;
		limits.max_children = Some(outline.limits.steps);
		let tree = Query::default().is("root", root.item.id.as_str());
		let below = cx.tx.keys_of::<ItemDoc>(tree).await?.len().saturating_sub(1);
		let mut children = vec![];
		for i in 0..turn.new.len() {
			let count = (self.steps.len() + i) as u64;
			if let Some(limit) = work::tree_limit(root, &limits, count, (below + i) as u64) {
				let ended = ContractEnd { limit: Some(limit), ..end(ContractEndReason::WorkLimit, None) };
				return boxed(|| self.finish(cx, root, ContractRunState::Failed, ended, None)).await;
			}
			let child = boxed(|| self.prepare(cx, who, root, outline, &turn, i)).await;
			match child {
				Ok(child) => children.push(child),
				Err(Fault::Refused(r)) if r.code.status() < 429 => {
					if self.events.is_empty() {
						return Err(Fault::Refused(r));
					}
					return self
						.finish(
							cx,
							root,
							ContractRunState::Failed,
							end(ContractEndReason::OrderRefused, Some(&r.detail)),
							None,
						)
						.await;
				}
				Err(fault) => return Err(fault),
			}
		}
		for child in children {
			boxed(|| self.issue(cx, root, child)).await?;
		}
		self.save(cx, root).await
	}
}
