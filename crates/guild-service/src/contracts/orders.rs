use guild_contract::{
	ask::AskBody,
	common::{Assignee, Party},
	confirmation::body_digest,
	contracts::*,
	ids::MemberId,
	lifecycle::Status,
	runtime::AgentState,
	values::{ExpectedValue, ValueType, commit_id, requires_values},
	work::{CreateWorkItem, Submission},
};
use guild_contract_kit::kit::{Order, OrderNo, Outcome};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::{
	runs::{invalid, item},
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

struct Child<'a> {
	step: &'a StepOutline,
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
fn revision<'a>(result: &'a Submission, expected: &[ExpectedValue]) -> (Option<&'a str>, bool) {
	let values = result.output.as_ref().and_then(|v| v.get("values"));
	let mut ids =
		expected.iter().filter(|e| e.kind == ValueType::Commit).filter_map(|e| values?.get(&e.name)?.as_str());
	let commit = ids.next().or_else(|| values?.get("commit")?.as_str().filter(|s| commit_id(s)));
	if ids.any(|other| Some(other) != commit) { (None, true) } else { (commit, false) }
}

// A new result may name another branch or keep the branch it received.
fn describe(
	wanted: &mut CreateWorkItem,
	input: &mut Value,
	target: &ItemDoc,
	subject: &NodeSubject,
) -> Result<(), Fault> {
	input["subject"] = json!(subject);
	let Some(commit) = &subject.commit else { return Ok(()) };
	let source: Value = target
		.item
		.input
		.as_ref()
		.map(|v| serde_json::from_str(v.get()))
		.transpose()
		.map_err(Fault::internal)?
		.unwrap_or_default();
	let branch = target
		.item
		.result
		.as_ref()
		.and_then(|r| r.output.as_ref())
		.and_then(|v| v["values"]["branch"].as_str())
		.or_else(|| source["branch"].as_str())
		.or_else(|| source["needs"]["branch"].as_str());
	if let Some(branch) = branch {
		input["branch"] = json!(branch);
		wanted.goal.push_str(&format!("\n\nBranch {}", input["branch"]));
	}
	input["commit"] = json!(commit);
	wanted.goal.push_str(&format!("\n\nCommit {commit}"));
	if wanted.goal.chars().count() > 20_000 {
		return Err(invalid());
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
	command: Option<&str>,
) -> Result<(), Fault> {
	if let Assignee::Department { id, role } = assignee {
		cx.open_department(id, field).await?;
		if let Some(role) = role {
			cx.role_is_there(id, role, field).await?;
		}
		return Ok(());
	}
	cx.check_party(who, originator, assignee, field).await.map_err(|e| match e {
		Fault::Refused(r) if r.code == guild_contract::error::ErrorCode::Forbidden => {
			Fault::field(field, "the agent’s access settings prevent this assignment")
		}
		other => other,
	})?;
	let Assignee::Agent(id) = assignee else { return Ok(()) };
	let agent = cx.agent(id).await?.agent;
	if (agent.calls_by_itself && agent.key_ids.is_empty())
		|| !agent.enabled
		|| agent.state != AgentState::Active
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
	if let Some(name) = command
		&& (!agent.supports.iter().any(|s| s == "commands") || !agent.capabilities.contains(&format!("command:{name}")))
	{
		return Err(Fault::field(field, format!("choose an agent that offers the command {name}")));
	}
	Ok(())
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
			refs.push(json!({"order":q.0,"work_item_id":saved.item,"status":status}));
			if prior.item.step.as_ref().ok_or_else(invalid)?.kind == StepKind::Work {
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
		Ok(subject.commit.is_some().then_some((target, subject)))
	}

	async fn prepare<'a>(
		&mut self,
		cx: &mut Cx<'_>,
		who: &Who,
		root: &ItemDoc,
		outline: &'a Outline,
		order: &Order,
	) -> Result<Child<'a>, Fault> {
		let step = step_of(outline, order)?;
		let mut wanted = item(&step.name);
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
					&& target.item.result.as_ref().is_some_and(|r| revision(r, &target.item.expected_values).1)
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
			Order::Work { after, .. } => self.dependencies(cx, after, &mut wanted, &mut input).await?,
			Order::End { .. } => return Err(invalid()),
		};
		let subject = if let Some((target, subject)) = target {
			describe(&mut wanted, &mut input, &target, &subject)?;
			Some(subject)
		} else {
			None
		};
		let assignee = if let Some(command) = &step.run {
			if step.kind != StepKind::Check || !outline.commands.contains(command) {
				return Err(invalid());
			}
			let mut check = json!({"run":command});
			if let Some(commit) = subject.as_ref().and_then(|s| s.commit.as_ref()) {
				check["commit"] = json!(commit);
			}
			input["check"] = check;
			Assignee::Agent(self.approval.checks.get(command).ok_or_else(invalid)?.clone())
		} else {
			let name = step.role.as_ref().ok_or_else(invalid)?;
			self.approval.roles.get(name).ok_or_else(invalid)?.clone()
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
				expected("approved", ValueType::Boolean),
				ExpectedValue { required: false, ..expected("findings", ValueType::Text) },
			],
			StepKind::Decide if matches!(assignee, Assignee::Member(_)) => vec![],
			_ => return Err(invalid()),
		};
		if matches!(step.kind, StepKind::Review | StepKind::Check)
			&& subject.as_ref().is_some_and(|s| s.commit.is_some())
		{
			wanted.expected_values.push(expected("commit", ValueType::Commit));
		}
		wanted.input = Some(input);
		wanted.assignee = Some(assignee.clone());
		cx.check_parts(&mut wanted, &Clean::default()).await?;
		let field = match &step.run {
			Some(name) => format!("/checks/{name}"),
			None => format!("/roles/{}", step.role.as_ref().ok_or_else(invalid)?),
		};
		if !self.events.is_empty() {
			available(
				cx,
				who,
				&root.item.originator,
				&assignee,
				&field,
				requires_values(&wanted.expected_values),
				step.run.as_deref(),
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
				self.independent(cx, outline, role, &party, reviewed).await?;
			}
		}
		cx.check_people(who, &root.item.originator, &wanted, None).await.map_err(|e| match e {
			Fault::Refused(r) => Fault::field(field, r.detail),
			other => other,
		})?;
		Ok(Child { step, wanted, subject })
	}

	async fn issue(&mut self, cx: &mut Cx<'_>, root: &mut ItemDoc, child: Child<'_>) -> Result<(), Fault> {
		let Child { step, wanted, subject } = child;
		let mut created = cx.create(wanted, root.item.originator.clone(), Some(root), None, None).await?;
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
			let body = AskBody::Question { text: step.name.clone(), choices: step.options.clone(), closed: true };
			Some(cx.put_ask(&mut created, Party::Member(id), body, None).await?.id)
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
			return self.finish(cx, root, state, "contract", of.map(|q| q.0), None).await;
		}
		let limits = cx.limits(&root.item).await?;
		let tree = Query::default().is("root", root.item.id.as_str());
		let below = cx.tx.keys_of::<ItemDoc>(tree).await?.len().saturating_sub(1);
		let mut children = vec![];
		for (i, order) in turn.new.iter().enumerate() {
			let count = (self.steps.len() + i) as u64;
			if work::tree_limit(root, &limits, count, (below + i) as u64).is_some() {
				return self.finish(cx, root, ContractRunState::Failed, "work_limit", None, None).await;
			}
			let child = boxed(|| self.prepare(cx, who, root, outline, order)).await;
			match child {
				Ok(child) => children.push(child),
				Err(Fault::Refused(r)) if r.code.status() < 429 => {
					if self.events.is_empty() {
						return Err(Fault::Refused(r));
					}
					return self
						.finish(cx, root, ContractRunState::Failed, "order_refused", None, Some(&r.detail))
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
