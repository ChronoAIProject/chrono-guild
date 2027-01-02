use std::collections::BTreeSet;

use guild_contract::{
	ask::{Answer, AskState},
	common::{Actor, Assignee, Party},
	contracts::*,
	error::ErrorCode,
	ids::{AgentId, AskId, WorkItemId},
	lifecycle::Status,
	org::Lifecycle,
	runtime::AgentOwner,
	values::{commit_id, requires_values, wrong_values},
	work::{Hold, Run, RunState},
};
use guild_contract_kit::{
	kit::{Event, Order, OrderNo, What, Who},
	validate::{AnswerFacts, Identity, check_answer},
};
use serde_json::Value;

use super::{orders::step_of, runs::invalid, turn::value};
use crate::{
	boxed::boxed,
	cx::{Cx, Who as Caller},
	docs::*,
	fault::{Fault, refuse},
	review::named,
};

async fn members(cx: &mut Cx<'_>, assignment: &Assignee) -> Result<Vec<Party>, Fault> {
	Ok(match assignment {
		Assignee::Member(id) => vec![Party::Member(id.clone())],
		Assignee::Agent(id) => vec![Party::Agent(id.clone())],
		Assignee::Department { id, role } => {
			let department = cx.department(id).await?.department;
			if department.state != Lifecycle::Active {
				return Ok(vec![]);
			}
			match role {
				Some(role) => cx.who_has(id, role).await?,
				None => department.members,
			}
		}
	})
}

async fn owner(cx: &mut Cx<'_>, party: &Party) -> Result<AgentOwner, Fault> {
	Ok(match party {
		Party::Member(id) => AgentOwner::Member(id.clone()),
		Party::Agent(id) => {
			let agent = cx.agent(id).await?.agent;
			cx.effective_owner(agent.owner).await?
		}
	})
}

fn principal(party: &Party, owner: &AgentOwner, owners: bool) -> String {
	if !owners {
		return format!("actor/{}", party_id(party));
	}
	match owner {
		AgentOwner::Member(id) => format!("owner/{id}"),
		AgentOwner::Workspace => "owner/workspace".into(),
	}
}

fn bad(field: &str) -> Fault {
	Fault::field(format!("/result/output/values/{field}"), "does not match the contract step")
}

fn command(outline: &Outline, name: Option<&str>) -> u32 {
	outline.commands.iter().position(|n| Some(n.as_str()) == name).map_or(0, |i| i as u32 + 1)
}

fn judge_roles(outline: &Outline) -> impl Iterator<Item = &String> {
	let delegated = outline.reviewed.as_ref().is_some_and(|r| r.delegate_input.is_some());
	outline
		.steps
		.iter()
		.filter(move |step| delegated && super::in_phase(outline, step, "Judging"))
		.filter_map(|step| step.role.as_ref())
}

/// The same exclusions apply when offering an order, choosing a worker
/// for one of its parts, and recording who answered it.
#[derive(Default)]
pub(crate) struct Exclusions {
	peers: Vec<(Party, AgentOwner, bool)>,
	pub(crate) reviewers: BTreeSet<String>,
	pub(crate) checked: BTreeSet<String>,
}

impl Exclusions {
	pub(crate) async fn check_part(&self, cx: &mut Cx<'_>, party: &Party, field: &str) -> Result<(), Fault> {
		if !self.allows(cx, party).await? {
			return Err(super::independence_error(field.into(), "choose an independent worker for this part"));
		}
		Ok(())
	}

	pub(crate) fn excludes_role(&self, id: &str, owner: &AgentOwner) -> bool {
		self.reviewers.contains(id)
			|| self.peers.iter().any(|(by, held_by, by_owner)| party_id(by) == id || (*by_owner && held_by == owner))
	}

	pub(crate) fn compares_owners(&self) -> bool {
		self.peers.iter().any(|(_, _, by_owner)| *by_owner)
	}

	fn includes(&self, party: &Party, owner: &AgentOwner) -> bool {
		self.checked.contains(party_id(party)) || self.excludes_role(party_id(party), owner)
	}

	pub async fn allows(&self, cx: &mut Cx<'_>, party: &Party) -> Result<bool, Fault> {
		if self.peers.is_empty() {
			return Ok(!self.checked.contains(party_id(party)) && !self.reviewers.contains(party_id(party)));
		}
		Ok(!self.includes(party, &owner(cx, party).await?))
	}
}

impl ContractRunDoc {
	fn number(&mut self, key: String) -> Who {
		if let Some(i) = self.principals.iter().position(|k| *k == key) {
			return Who(i as u32 + 1);
		}
		self.principals.push(key);
		Who(self.principals.len() as u32)
	}

	// A department names a pool. Count its named assignments and actual workers.
	async fn exclusions(
		&self,
		cx: &mut Cx<'_>,
		outline: &Outline,
		role: &RoleOutline,
		subject: Option<&NodeSubject>,
		current: Option<&WorkItemStep>,
	) -> Result<Exclusions, Fault> {
		let mut rules = Exclusions::default();
		if current.is_some_and(|step| step.kind == StepKind::Work) {
			let fixed = super::fixed_reviewers(outline, &self.approval.roles, &self.approval.checks)?;
			rules.reviewers.extend(fixed.into_iter().map(|(id, _)| id.to_owned()));
		}
		let owners = role.apart == Some(Apart::Owners);
		let mut conflicts = std::collections::BTreeMap::new();
		for other in &outline.roles {
			let forward = role.never.contains(&other.name);
			let reverse = other.never.contains(&role.name);
			if !forward && !reverse {
				continue;
			}
			let by_owner = (forward && owners) || (reverse && other.apart == Some(Apart::Owners));
			conflicts.insert(&other.name, by_owner);
			let assignment = self.approval.roles.get(&other.name).ok_or_else(invalid)?;
			if let Some(party) = named(assignment) {
				let held_by = owner(cx, &party).await?;
				rules.peers.push((party, held_by, by_owner));
			}
		}
		let judging = judge_roles(outline).any(|name| name == &role.name);
		if judging {
			rules.reviewers.extend(self.approval.checks.values().map(ToString::to_string));
		}
		if conflicts.is_empty() && subject.is_none() && !judging {
			return Ok(rules);
		}
		let (orders, events) = super::turn::prefix(self).ok_or_else(invalid)?;
		let workers = cx.step_workers(&self.run.work_item_id).await?;
		let mut others = vec![];
		for (i, (order, saved)) in orders.iter().zip(&self.steps).enumerate() {
			if current.is_some_and(|step| step.number as usize == i + 1) {
				continue;
			}
			let step = step_of(outline, order)?;
			let other_review = step.kind == StepKind::Review && subject.is_some() && saved.subject.as_ref() == subject;
			let rule = if step.kind == StepKind::Check {
				judging.then_some(false)
			} else {
				step.role.as_ref().and_then(|name| conflicts.get(name)).copied()
			};
			if !other_review && rule.is_none() {
				continue;
			}
			let review_owners = other_review
				&& (owners
					|| outline
						.roles
						.iter()
						.any(|r| Some(&r.name) == step.role.as_ref() && r.apart == Some(Apart::Owners)));
			let by_owner = rule.unwrap_or(false) || review_owners;
			// Another order in this same batch cannot have a holder or parts yet.
			let group = workers.get(&saved.item);
			if let (Some(by), Some(owner)) = (&saved.by, &saved.owner) {
				rules.peers.push((by.clone(), owner.clone(), by_owner));
			} else if !events.iter().any(|e| e.order.0 as usize == i + 1)
				&& let Some(worker) = group.and_then(|g| g.holder.as_ref())
			{
				others.push((worker.clone(), by_owner));
			}
			if let Some(group) = group {
				if rule.is_some() && outline.reviewed.as_ref().is_some_and(|p| p.delegate_input.is_some()) {
					rules.reviewers.extend(group.participants());
					others.extend(group.reviewers().map(|worker| (worker.clone(), by_owner)));
				}
				others.extend(group.assigned_and_parts().map(|worker| (worker.clone(), by_owner)));
			}
		}
		for (worker, by_owner) in others {
			let held_by = owner(cx, &worker).await?;
			rules.peers.push((worker, held_by, by_owner));
		}
		Ok(rules)
	}

	async fn excluded(
		&mut self,
		cx: &mut Cx<'_>,
		outline: &Outline,
		role: &RoleOutline,
		subject: Option<&NodeSubject>,
		candidate: Option<(&Party, &AgentOwner)>,
		current: Option<&WorkItemStep>,
	) -> Result<Vec<Who>, Fault> {
		let rules = boxed(|| self.exclusions(cx, outline, role, subject, current)).await?;
		let mut excluded = vec![];
		for (by, held_by, by_owner) in &rules.peers {
			excluded.push(self.number(principal(by, held_by, *by_owner)));
		}
		// The two roles can use different rules for counting owners.
		if let Some((party, owner)) = candidate
			&& rules.includes(party, owner)
		{
			excluded.push(self.number(principal(party, owner, role.apart == Some(Apart::Owners))));
		}
		excluded.sort_unstable_by_key(|v| v.0);
		excluded.dedup();
		Ok(excluded)
	}

	pub(super) async fn independent(
		&mut self,
		cx: &mut Cx<'_>,
		outline: &Outline,
		role: &RoleOutline,
		party: &Party,
		subject: Option<&NodeSubject>,
		current: Option<&WorkItemStep>,
	) -> Result<(), Fault> {
		let owner = owner(cx, party).await?;
		let by = self.number(principal(party, &owner, role.apart == Some(Apart::Owners)));
		if self.excluded(cx, outline, role, subject, Some((party, &owner)), current).await?.contains(&by) {
			return Err(super::independence_error(
				format!("/roles/{}", role.name),
				"choose an independent worker for this step",
			));
		}
		Ok(())
	}

	pub(super) async fn checked_answer(
		&mut self,
		cx: &mut Cx<'_>,
		outline: &Outline,
		orders: &[Order],
		events: &[Event],
		item: &ItemDoc,
		run: Option<&Run>,
	) -> Result<(Event, AnswerFacts), Fault> {
		let n = item.item.step.as_ref().ok_or_else(invalid)?.number;
		let index = n.checked_sub(1).ok_or_else(invalid)? as usize;
		let order = orders.get(index).ok_or_else(invalid)?;
		let (what, facts) = self.answer(cx, outline, order, item, run).await?;
		let event = Event { order: OrderNo(n), issued: orders.len() as u32, what };
		if !check_answer(orders, events, &event, &facts) {
			return Err(refuse(ErrorCode::InvalidRequest, "The answer does not match the issued order."));
		}
		Ok((event, facts))
	}

	async fn answer(
		&mut self,
		cx: &mut Cx<'_>,
		outline: &Outline,
		order: &Order,
		item: &ItemDoc,
		run: Option<&Run>,
	) -> Result<(What, AnswerFacts), Fault> {
		let step = step_of(outline, order)?;
		let link = item.item.step.as_ref().ok_or_else(invalid)?;
		let i = link.number as usize - 1;
		let submitted = run.filter(|r| r.state == RunState::Submitted);
		let success = item.item.status == Status::Completed || submitted.is_some();
		let party = if step.kind == StepKind::Decide {
			match &cx.actor {
				Actor::Member(id) => Some(Party::Member(id.clone())),
				_ => None,
			}
		} else {
			run.filter(|r| matches!(r.state, RunState::Submitted | RunState::Failed)).map(|r| r.holder.clone())
		};
		if success
			&& step.kind != StepKind::Decide
			&& submitted.is_none_or(|r| {
				r.work_item_id != item.item.id || r.result != item.item.result || Some(r.fence) != item.item.fence
			}) {
			return Err(invalid());
		}
		let role = outline.roles.iter().find(|r| Some(&r.name) == step.role.as_ref());
		let saved = &self.steps[i];
		let actor_owner = match (&party, submitted, &saved.run_id) {
			// pending_step saved the owner when it checked this submission.
			(Some(p), Some(r), Some(id)) => {
				if &r.id != id || saved.by.as_ref() != Some(p) {
					return Err(invalid());
				}
				Some(saved.owner.clone().ok_or_else(invalid)?)
			}
			(Some(p), _, _) => Some(owner(cx, p).await?),
			(None, _, _) => None,
		};
		let identity = if let (Some(role), Some(actor), Some(owner)) = (role, &party, &actor_owner) {
			let assignment = self.approval.roles.get(&role.name).ok_or_else(invalid)?;
			super::binding(outline, step, assignment, &format!("/roles/{}", role.name))?;
			// contract_worker checked the holder at claim. The item, fence and
			// result above bind that claim to this submission, also on acceptance.
			let claimed = submitted.is_some()
				&& matches!(order, Order::Work { .. } | Order::Review { .. })
				&& matches!(assignment, Assignee::Department { .. });
			let member = claimed || members(cx, assignment).await?.contains(actor);
			Identity {
				member,
				human: role.person || step.kind == StepKind::Decide,
				person: matches!(actor, Party::Member(_)) && cx.call.is_some_and(|c| c.caller.person_present),
				by: self.number(principal(actor, owner, role.apart == Some(Apart::Owners))),
			}
		} else {
			Identity { member: false, human: false, person: false, by: Who(0) }
		};
		if success
			&& matches!(step.kind, StepKind::Work | StepKind::Decide)
			&& let Some(role) = role
			&& self
				.excluded(cx, outline, role, None, party.as_ref().zip(actor_owner.as_ref()), Some(link))
				.await?
				.contains(&identity.by)
		{
			return Err(refuse(ErrorCode::NotIndependent, "This step needs an independent worker."));
		}
		let saved = &mut self.steps[i];
		let answered = success || run.is_some_and(|r| r.state == RunState::Failed);
		saved.by = party.clone().filter(|_| answered);
		saved.owner = actor_owner.clone().filter(|_| answered);
		saved.run_id = run.map(|r| r.id.clone());
		let ask = saved.ask.clone();
		let target = saved.subject.clone();
		let output = item.item.result.as_ref().and_then(|r| r.output.as_ref());
		let values = output.and_then(|v| v.get("values")).unwrap_or(&Value::Null);
		let subject = match order {
			Order::Work { .. } => {
				if success && identity.human && !identity.person {
					return Err(refuse(ErrorCode::PersonRequired, "This step needs a signed-in person."));
				}
				if success && let Some(target) = &target {
					let q = OrderNo(target.of.parse().map_err(|_| invalid())?);
					if self.result(cx, q).await?.1 != *target {
						return Err(invalid());
					}
				}
				let facts = AnswerFacts::Work {
					member: identity.member,
					output_valid: wrong_values(&step.gives, output).is_empty(),
				};
				if !success {
					return Ok((What::Failed, facts));
				}
				let values = step
					.gives
					.iter()
					.map(|v| value(&v.kind, &v.choices, &values[&v.name]).ok_or_else(|| bad(&v.name)))
					.collect::<Result<_, _>>()?;
				return Ok((What::Worked { values }, facts));
			}
			Order::Check { of, .. } | Order::Review { of, .. } | Order::Decide { of, .. } => *of,
			Order::End { .. } => return Err(invalid()),
		};
		let (original, current) = self.result(cx, subject).await?;
		let same_result = target.as_ref() == Some(&current);
		let commit = values.get("commit");
		let matches_commit = current.commit.as_deref().is_none_or(|id| commit.and_then(Value::as_str) == Some(id));
		match order {
			Order::Check { of, .. } => {
				let name = step.run.as_ref().ok_or_else(invalid)?;
				let bound = self.approval.checks.get(name).ok_or_else(invalid)?.clone();
				let bound = self.number(format!("actor/{bound}")).0 as u64;
				let runner = match party {
					Some(Party::Agent(id)) => self.number(format!("actor/{id}")).0 as u64,
					_ => 0,
				};
				let ran = command(outline, values["command"].as_str());
				let exit = values["exit_code"].as_u64().and_then(|n| u32::try_from(n).ok());
				let facts = AnswerFacts::Check {
					command: command(outline, Some(name)),
					ran,
					bound,
					runner,
					// The runner reports all 32 bits. The kit uses a signed word and tests for zero.
					exit: exit.map_or(-1, u32::cast_signed),
					same_result: same_result && matches_commit,
				};
				if !success {
					return Ok((What::Failed, facts));
				}
				if bound != runner || item.item.checks_id.as_ref() != Some(&original.item.id) || !same_result {
					return Err(invalid());
				}
				if values["command"].as_str() != Some(name) {
					return Err(bad("command"));
				}
				if !matches_commit || commit.is_some_and(|v| !v.as_str().is_some_and(commit_id)) {
					return Err(bad("commit"));
				}
				let exit = exit.ok_or_else(|| bad("exit_code"))?;
				if !values["output_sha256"].as_str().is_some_and(|s| s.len() == 64 && commit_id(s)) {
					return Err(bad("output_sha256"));
				}
				if values.get("argv_sha256").is_some_and(|v| !v.as_str().is_some_and(|s| s.len() == 64 && commit_id(s)))
				{
					return Err(bad("argv_sha256"));
				}
				if values.get("output_bytes").is_some_and(|v| !v.is_u64()) {
					return Err(bad("output_bytes"));
				}
				if values["duration_ms"].as_u64().is_none() {
					return Err(bad("duration_ms"));
				}
				let timed_out = match values.get("timed_out") {
					None => false,
					Some(v) => v.as_bool().ok_or_else(|| bad("timed_out"))?,
				};
				let reported = super::orders::report(values).is_some_and(|text| !text.trim().is_empty());
				let passed = exit == 0 && !timed_out && (!step.report || reported);
				Ok((What::Checked { of: *of, passed }, facts))
			}
			Order::Review { of, .. } => {
				let excluded = self
					.excluded(
						cx,
						outline,
						role.ok_or_else(invalid)?,
						Some(&current),
						party.as_ref().zip(actor_owner.as_ref()),
						Some(link),
					)
					.await?;
				let matches_commit = matches_commit && (current.commit.is_some() || commit.is_none());
				let what = if success {
					if !same_result || item.item.checks_id.as_ref() != Some(&original.item.id) {
						return Err(invalid());
					}
					if !matches_commit {
						return Err(bad("commit"));
					}
					if excluded.contains(&identity.by) {
						return Err(refuse(ErrorCode::NotIndependent, "The reviewer must be independent."));
					}
					if values.get("findings").is_some_and(|v| !v.is_string()) {
						return Err(bad("findings"));
					}
					What::Reviewed {
						of: *of,
						approved: values["approved"].as_bool().ok_or_else(|| bad("approved"))?,
						by: identity.by,
					}
				} else {
					What::Failed
				};
				Ok((what, AnswerFacts::Review { identity, same_result: same_result && matches_commit, excluded }))
			}
			Order::Decide { .. } => {
				let what = if success {
					let ask = cx.ask(&ask.ok_or_else(invalid)?).await?.ask;
					if ask.state != AskState::Answered
						|| ask.answered_by != party
						|| ask.work_item_id.as_ref() != Some(&item.item.id)
					{
						return Err(invalid());
					}
					let Some(Answer::Question { text, .. }) = ask.answer else { return Err(invalid()) };
					let choice = step.options.iter().position(|v| *v == text).ok_or_else(invalid)? as u32 + 1;
					What::Decided { choice, by: identity.by }
				} else {
					What::Failed
				};
				let options = step.options.len() as u32;
				let facts = if step.release.is_some() {
					AnswerFacts::Decide { identity, same_result, options }
				} else {
					AnswerFacts::Escalate { identity, same_result, options }
				};
				Ok((what, facts))
			}
			_ => Err(invalid()),
		}
	}
}

impl Cx<'_> {
	pub(crate) async fn check_plan_note(&mut self, item: &StoredItem, ask: &AskId, text: &str) -> Result<(), Fault> {
		let wrong = || Fault::field("/answer/note", "only a request for another plan can carry feedback");
		let link = item.step.as_ref().filter(|s| s.kind == StepKind::Decide).ok_or_else(wrong)?;
		let doc: ContractRunDoc =
			self.tx.get(&within(&self.workspace_id(), &link.run_item_id)).await?.ok_or_else(invalid)?;
		let saved = doc.steps.get(link.number.checked_sub(1).ok_or_else(invalid)? as usize).ok_or_else(invalid)?;
		let version = doc.version(self).await?;
		let outline = &version.version.outline;
		if saved.ask.as_ref() != Some(ask)
			|| !outline
				.states
				.iter()
				.any(|s| s.number == saved.phase && outline.library_phase(s) == Some("PlanDecision"))
			|| outline.reviewed.as_ref().and_then(|p| p.replan_choice.as_deref()) != Some(text)
		{
			return Err(wrong());
		}
		Ok(())
	}

	/// Resolve the approval once for a whole page, even after a leader has
	/// named one worker. Only the step itself has this restriction.
	pub(crate) async fn approved_step_agents(&mut self, item: &StoredItem) -> Result<BTreeSet<AgentId>, Fault> {
		let step = item.step.as_ref().ok_or_else(invalid)?;
		let run: ContractRunDoc =
			self.tx.get(&within(&self.workspace_id(), &step.run_item_id)).await?.ok_or_else(invalid)?;
		if run.erased {
			return Ok(BTreeSet::new());
		}
		// A check has no role. Its command's fixed agent is set when the order is issued.
		let assignment = match step.kind {
			StepKind::Check => item.assignee.as_ref(),
			_ => step.role.as_ref().and_then(|name| run.approval.roles.get(name)),
		}
		.ok_or_else(invalid)?;
		let workers = match assignment {
			Assignee::Department { id, role: Some(role) } => self.who_has_for_page(id, role).await?,
			_ => members(self, assignment).await?,
		};
		Ok(workers
			.into_iter()
			.filter_map(|p| match p {
				Party::Agent(id) => Some(id),
				Party::Member(_) => None,
			})
			.collect())
	}

	// Validate and retain the submitting run across a spend decision. No
	// event is delivered until the person accepts this particular result.
	pub async fn pending_step(&mut self, item: &ItemDoc, submitted: Option<&Run>) -> Result<(), Fault> {
		let link = item.item.step.as_ref().ok_or_else(invalid)?;
		let mut doc: ContractRunDoc =
			self.tx.get(&within(&self.workspace_id(), &link.run_item_id)).await?.ok_or_else(invalid)?;
		let i = link.number.checked_sub(1).ok_or_else(invalid)? as usize;
		let saved = doc.steps.get_mut(i).filter(|s| s.item == item.item.id).ok_or_else(invalid)?;
		if let Some(run) = submitted {
			let version = doc.version(self).await?;
			let (orders, events) = super::turn::prefix(&doc).ok_or_else(invalid)?;
			doc.checked_answer(self, &version.version.outline, &orders, &events, item, Some(run)).await?;
		} else {
			saved.run_id = None;
			saved.by = None;
			saved.owner = None;
		}
		self.tx.put(&doc).await
	}

	// Only the step needs role membership and the ability to return its
	// values. Its parts inherit the exclusions and what the step checks.
	pub(crate) async fn step_exclusions(&mut self, item: &ItemDoc) -> Result<Exclusions, Fault> {
		let link = item.item.step.as_ref().ok_or_else(invalid)?;
		let mut exclusions = Exclusions::default();
		let doc: ContractRunDoc =
			self.tx.get(&within(&self.workspace_id(), &link.run_item_id)).await?.ok_or_else(invalid)?;
		// Erasure closed the run and removed its approvals and history.
		if doc.erased {
			return Ok(exclusions);
		}
		let version = doc.version(self).await?;
		let outline = &version.version.outline;
		if let Some(name) = &link.role {
			let i = link.number.checked_sub(1).ok_or_else(invalid)? as usize;
			let saved = doc.steps.get(i).filter(|s| s.item == item.item.id).ok_or_else(invalid)?;
			let role = outline.roles.iter().find(|r| &r.name == name).ok_or_else(invalid)?;
			let target = saved.subject.as_ref().filter(|_| link.kind == StepKind::Review);
			exclusions = boxed(|| doc.exclusions(self, outline, role, target, Some(link))).await?;
		} else if link.kind == StepKind::Check {
			for name in judge_roles(outline) {
				let Some(Assignee::Agent(id)) = doc.approval.roles.get(name) else { return Err(invalid()) };
				exclusions.reviewers.insert(id.to_string());
				let (orders, _) = super::turn::prefix(&doc).ok_or_else(invalid)?;
				let workers = self.step_workers(&link.run_item_id).await?;
				for (order, saved) in orders.iter().zip(&doc.steps) {
					if step_of(outline, order)?.role.as_ref() == Some(name)
						&& let Some(group) = workers.get(&saved.item)
					{
						exclusions.reviewers.extend(group.participants());
					}
				}
			}
		}
		exclusions.checked = self.who_did(item.item.checks_id.as_ref()).await?;
		Ok(exclusions)
	}

	pub(crate) async fn part_review_exclusions(&mut self, parent: Option<&WorkItemId>) -> Result<Exclusions, Fault> {
		let Some(step) = self.reviewers_and_step(&guild_contract::work::ReviewPolicy::None, parent).await?.1 else {
			return Ok(Exclusions::default());
		};
		let item = self.item(&step).await?;
		let link = item.item.step.as_ref().ok_or_else(invalid)?;
		let doc: ContractRunDoc =
			self.tx.get(&within(&self.workspace_id(), &link.run_item_id)).await?.ok_or_else(invalid)?;
		if !doc.erased && doc.version(self).await?.version.outline.reviewed.is_some_and(|r| r.delegate_input.is_some())
		{
			return boxed(|| self.step_exclusions(&item)).await;
		}
		Ok(Exclusions::default())
	}

	pub(crate) async fn offer_exclusions(
		&mut self,
		doc: &ItemDoc,
		above: Option<&WorkItemId>,
	) -> Result<Exclusions, Fault> {
		if doc.item.step.is_some() {
			return boxed(|| self.step_exclusions(doc)).await;
		}
		self.part_exclusions(above, doc.item.checks_id.as_ref()).await
	}

	pub(crate) async fn part_exclusions(
		&mut self,
		above: Option<&WorkItemId>,
		checked: Option<&WorkItemId>,
	) -> Result<Exclusions, Fault> {
		let mut rules = Exclusions::default();
		if let Some(step) = above {
			let step = self.item(step).await?;
			rules = boxed(|| self.step_exclusions(&step)).await?;
		}
		if let Some(target) = self.checked_part(checked).await? {
			let review = boxed(|| self.part_review_exclusions(target.item.parent_id.as_ref())).await?;
			rules.peers.extend(review.peers);
			rules.reviewers.extend(review.reviewers);
			rules.checked.extend(review.checked);
		}
		Ok(rules)
	}

	/// Whether the step above new work and the step whose part it checks must have different workers.
	/// Whoever does that work would belong to both.
	pub(crate) async fn checks_opposite_step(
		&mut self,
		parent: Option<&WorkItemId>,
		checked: Option<&WorkItemId>,
	) -> Result<bool, Fault> {
		let none = guild_contract::work::ReviewPolicy::None;
		let (Some(parent), Some(target)) = (parent, self.checked_part(checked).await?) else { return Ok(false) };
		let Some(above) = self.reviewers_and_step(&none, Some(parent)).await?.1 else { return Ok(false) };
		let Some(other) = self.reviewers_and_step(&none, target.item.parent_id.as_ref()).await?.1 else {
			return Ok(false);
		};
		let (above, other) = (self.item(&above).await?.item, self.item(&other).await?.item);
		let (a, b) = (above.step.as_ref().ok_or_else(invalid)?, other.step.as_ref().ok_or_else(invalid)?);
		if above.id == other.id || a.run_item_id != b.run_item_id {
			return Ok(false);
		}
		let doc: ContractRunDoc =
			self.tx.get(&within(&self.workspace_id(), &a.run_item_id)).await?.ok_or_else(invalid)?;
		if doc.erased {
			return Ok(false);
		}
		let version = doc.version(self).await?;
		let outline = &version.version.outline;
		if outline.reviewed.as_ref().is_none_or(|r| r.delegate_input.is_none()) {
			return Ok(false);
		}
		let judging = |step: &WorkItemStep| judge_roles(outline).any(|name| Some(name) == step.role.as_ref());
		let apart = |a: &WorkItemStep, b: &WorkItemStep| {
			(a.kind == StepKind::Check && judging(b))
				|| outline.roles.iter().any(|role| {
					Some(&role.name) == a.role.as_ref() && b.role.as_ref().is_some_and(|name| role.never.contains(name))
				})
		};
		let subject = |step: &WorkItemStep| {
			let saved = doc.steps.get((step.number as usize).checked_sub(1)?)?;
			saved.subject.as_ref().filter(|_| step.kind == StepKind::Review)
		};
		Ok(apart(a, b) || apart(b, a) || subject(a).is_some_and(|what| subject(b) == Some(what)))
	}

	pub async fn independent_offer(&mut self, doc: &ItemDoc, party: &Party) -> Result<bool, Fault> {
		let above = if doc.item.depth > 1 {
			self.reviewers_and_step(&doc.item.review, doc.item.parent_id.as_ref()).await?.1
		} else {
			None
		};
		let excluded = self.offer_exclusions(doc, above.as_ref()).await?;
		excluded.allows(self, party).await
	}

	// An agent left out of the offer has no read access on that account.
	// Only a claim by a member of the assigned pool can get this refusal.
	pub async fn excluded_from_offer(&mut self, doc: &ItemDoc, who: &Caller) -> Result<bool, Fault> {
		let Some(team @ Assignee::Department { id, .. }) = &doc.item.assignee else { return Ok(false) };
		let Some(party) = who.party() else { return Ok(false) };
		if doc.item.status != Status::Queued
			|| doc.route_ask.is_some()
			|| doc.item.holds.iter().any(|hold| *hold != Hold::Capacity)
			|| !members(self, team).await?.contains(&party)
		{
			return Ok(false);
		}
		// Capacity can also mean that the pool had no independent candidates.
		if doc.item.holds.contains(&Hold::Capacity) && self.is_full(id, &mut Default::default()).await? {
			return Ok(false);
		}
		if let Caller::Agent(agent, _) = who
			&& (agent.active_runs >= agent.max_concurrent_runs
				|| (requires_values(&doc.item.expected_values) && !agent.returns_values())
				|| !self.is_on(agent).await?
				|| !self.may_do(agent, doc).await?)
		{
			return Ok(false);
		}
		Ok(!self.independent_offer(doc, &party).await?)
	}

	// A department can choose someone after approval. Neither routing nor a
	// later change in membership can widen the role that was approved.
	pub async fn contract_worker(&mut self, item: &ItemDoc, party: &Party) -> Result<(), Fault> {
		let link = item.item.step.as_ref().ok_or_else(invalid)?;
		let root = self.item(&link.run_item_id).await?;
		if !self.app.contracts || root.wake_ms.is_some_and(|t| t <= self.now_ms()) {
			return Err(invalid());
		}
		let mut doc: ContractRunDoc =
			self.tx.get(&within(&self.workspace_id(), &link.run_item_id)).await?.ok_or_else(invalid)?;
		let version = doc.version(self).await?;
		let outline = &version.version.outline;
		let (orders, _) = super::turn::prefix(&doc).ok_or_else(invalid)?;
		let i = link.number.checked_sub(1).ok_or_else(invalid)? as usize;
		let step = step_of(outline, orders.get(i).ok_or_else(invalid)?)?;
		let saved = doc.steps.get(i).ok_or_else(invalid)?;
		if doc.run.ended_at.is_some() || saved.item != item.item.id {
			return Err(invalid());
		}
		if let Some(command) = &step.run {
			let Some(approved) = doc.approval.checks.get(command) else { return Err(invalid()) };
			if !matches!(party, Party::Agent(id) if id == approved) {
				return Err(invalid());
			}
			return super::orders::check_command(&self.agent(approved).await?.agent, step);
		}
		let role = outline.roles.iter().find(|r| Some(&r.name) == step.role.as_ref()).ok_or_else(invalid)?;
		let assignment = doc.approval.roles.get(&role.name).ok_or_else(invalid)?;
		super::binding(outline, step, assignment, &format!("/roles/{}", role.name))?;
		if !members(self, assignment).await?.contains(party) || (role.person && !matches!(party, Party::Member(_))) {
			return Err(invalid());
		}
		if role.person {
			self.need_person()?;
		}
		let subject = if step.kind == StepKind::Review { saved.subject.clone() } else { None };
		doc.independent(self, outline, role, party, subject.as_ref(), Some(link)).await
	}
}
