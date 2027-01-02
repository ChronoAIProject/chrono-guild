use super::{
	orders::{exit_description, step_of},
	runs::invalid,
	turn,
};
use crate::{
	cx::{Cx, Reply, Who},
	docs::*,
	fault::{Fault, not_found},
};
use base64::{Engine, prelude::BASE64_STANDARD as BASE64};
use guild_contract::{
	common::{Actor, Assignee, Party, Timestamp},
	contracts::*,
	lifecycle::Status,
	work::{Hold, MAX_JSON_BYTES, Run, Submission, WaitFor},
};
use guild_contract_kit::{
	kit::{Order, Outcome, What},
	wire,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn node_kind(step: StepKind) -> Option<NodeKind> {
	Some(match step {
		StepKind::Work => NodeKind::Work,
		StepKind::Review => NodeKind::Review,
		StepKind::Check => NodeKind::Check,
		StepKind::Decide => NodeKind::Decide,
		StepKind::Unknown => return None,
	})
}

// Earlier builders omitted step numbers. Fill only unambiguous matches.
pub(super) fn examples(version: &mut ContractVersion) {
	let outline = &version.outline;
	for example in &mut version.examples {
		let graph = &mut example.graph;
		graph.example = Some(example.example);
		graph.contract.id.clone_from(&version.contract_id);
		graph.contract.version = version.number;
		for node in &mut graph.nodes {
			node.version = Some(version.number);
			if node.step.is_some() || matches!(node.kind, NodeKind::Start | NodeKind::End) {
				continue;
			}
			let phase = outline.states.iter().find(|s| Some(s.number) == node.ordered_in);
			let mut steps = outline.steps.iter().filter(|s| {
				node_kind(s.kind) == Some(node.kind)
					&& node.name == s.name
					&& node.role == s.role
					&& phase.is_none_or(|p| p.steps.contains(&s.number))
			});
			if let Some(step) = steps.next()
				&& steps.next().is_none()
			{
				node.step = Some(step.number);
			}
		}
	}
}

fn node(number: u32, kind: NodeKind, name: &str, wave: u32, version: u32) -> GraphNode {
	GraphNode {
		number,
		step: None,
		version: Some(version),
		kind,
		name: name.into(),
		wave,
		id: number.to_string(),
		state: NodeState::Done,
		ordered_in: None,
		outcome: None,
		role: None,
		who: None,
		waits_for: None,
		work_item_id: None,
		key: None,
		ask_id: None,
		options: vec![],
		subject: None,
		evidence: None,
		replaced_by: None,
		started_at: None,
		ended_at: None,
	}
}

fn wait(item: &StoredItem, decision: bool, stopped: bool) -> Option<WaitReason> {
	if item.status.is_terminal() {
		return None;
	}
	if stopped {
		return Some(WaitReason::Stopped);
	}
	if decision {
		return Some(WaitReason::Decision);
	}
	if let Some(wait) = &item.waiting_for {
		return Some(match wait {
			WaitFor::Time { .. } => WaitReason::NotBefore,
			WaitFor::Children { .. } => WaitReason::Blocked,
			WaitFor::Decision { .. } => WaitReason::Decision,
			WaitFor::Asks { .. } | WaitFor::Authorization { .. } => WaitReason::Person,
			WaitFor::Unknown => WaitReason::Place,
		});
	}
	match item.holds.first() {
		Some(Hold::Blocked) => Some(WaitReason::Blocked),
		Some(Hold::Capacity) => Some(WaitReason::Capacity),
		Some(Hold::Limit) => Some(WaitReason::Limit),
		Some(Hold::NotBefore) => Some(WaitReason::NotBefore),
		Some(Hold::Stopped) => Some(WaitReason::Stopped),
		Some(Hold::Unrouted) => Some(WaitReason::Unrouted),
		_ if item.status == Status::Queued => Some(if matches!(item.assignee, Some(Assignee::Member(_))) {
			WaitReason::Person
		} else {
			WaitReason::Place
		}),
		_ => None,
	}
}

fn live(node: &mut GraphNode, saved: &OrderedStep, item: &StoredItem, run: Option<&Run>, stopped: bool) {
	node.work_item_id = Some(item.id.clone());
	node.key = Some(item.key.clone());
	node.ordered_in = Some(saved.phase);
	node.who = run.map(|r| r.holder.clone()).or_else(|| saved.by.clone()).or_else(|| match &item.assignee {
		Some(Assignee::Member(id)) => Some(Party::Member(id.clone())),
		Some(Assignee::Agent(id)) => Some(Party::Agent(id.clone())),
		_ => None,
	});
	node.started_at = run.map(|r| r.started_at).or(item.first_agent_started_at);
	node.ended_at = item.closed_at;
	node.ask_id = saved.ask.clone().or_else(|| match &item.waiting_for {
		Some(WaitFor::Decision { ask_id }) => Some(ask_id.clone()),
		Some(WaitFor::Asks { ask_ids }) => ask_ids.first().cloned(),
		_ => None,
	});
	node.subject = saved.subject.clone();
	node.waits_for = wait(item, saved.ask.is_some(), stopped);
	node.state = match item.status {
		Status::Queued if saved.ask.is_some() => NodeState::Waiting,
		Status::Queued => NodeState::Queued,
		Status::Working => NodeState::Working,
		Status::Waiting => NodeState::Waiting,
		Status::InReview => NodeState::InReview,
		Status::Completed => NodeState::Done,
		Status::Failed => {
			node.outcome = Some(NodeOutcome::Failed);
			NodeState::Failed
		}
		Status::Canceled | Status::Rejected => {
			node.outcome = Some(NodeOutcome::Canceled);
			NodeState::Canceled
		}
		Status::Backlog | Status::Unknown => NodeState::Pending,
	};
}

fn evidence(
	what: &What,
	saved: &OrderedStep,
	item: &StoredItem,
	step: &StepOutline,
	answered_at: Option<Timestamp>,
) -> Option<(NodeOutcome, Evidence)> {
	let run_id = saved.run_id.clone();
	let by = saved.by.clone();
	let result = item.result.as_ref();
	let values = result.and_then(|r| r.output.as_ref()).and_then(|v| v.get("values")).unwrap_or(&Value::Null);
	Some(match what {
		What::Worked { .. } => {
			let values = values
				.as_object()
				.map(|fields| fields.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
				.unwrap_or_default();
			(NodeOutcome::Done, Evidence::Work { values, run_id, by })
		}
		What::Checked { passed, .. } => {
			let timed_out = values["timed_out"] == true;
			let exit = values["exit_code"].as_u64()?;
			let report = super::orders::report(values);
			let reason = (step.report && !passed && report.is_none_or(|s| s.trim().is_empty())).then(|| {
				if timed_out || exit != 0 {
					format!("{} Reason: no report.", exit_description(timed_out, exit))
				} else {
					"no report".into()
				}
			});
			let check = Evidence::Check {
				command: step.run.clone()?,
				argv_sha256: values["argv_sha256"].as_str().map(str::to_owned),
				output_bytes: values["output_bytes"].as_u64(),
				timed_out,
				exit_code: exit.try_into().ok()?,
				duration_ms: values["duration_ms"].as_u64()?,
				output_sha256: values["output_sha256"].as_str()?.to_owned(),
				commit: values["commit"].as_str().map(str::to_owned),
				report: report.map(str::to_owned),
				reason,
				passed: *passed,
				run_id,
				by,
			};
			(if *passed { NodeOutcome::Passed } else { NodeOutcome::Failed }, check)
		}
		What::Reviewed { approved, .. } => {
			let findings = values["findings"].as_str().filter(|text| !text.trim().is_empty());
			let text = findings.unwrap_or(&result?.summary);
			let mut chars = text.chars();
			let findings = chars.by_ref().take(500).collect();
			let cut = chars.next().is_some();
			(
				if *approved { NodeOutcome::Approved } else { NodeOutcome::Changes },
				Evidence::Review { approved: *approved, findings, cut, by, run_id },
			)
		}
		What::Decided { choice, .. } => (
			NodeOutcome::Chosen,
			Evidence::Decide {
				choice: step.options.get(choice.checked_sub(1)? as usize)?.clone(),
				by,
				at: answered_at?,
			},
		),
		What::Failed => return None,
	})
}

fn edges(order: &Order, causes: &[u32]) -> BTreeMap<u32, EdgeKind> {
	let mut kinds: BTreeMap<_, _> = causes.iter().map(|q| (*q, EdgeKind::Order)).collect();
	match order {
		Order::Work { after, .. } => kinds.extend(after.iter().map(|q| (q.0, EdgeKind::After))),
		Order::Check { of, .. }
		| Order::Review { of, .. }
		| Order::Decide { of, .. }
		| Order::End { of: Some(of), .. } => {
			kinds.insert(of.0, EdgeKind::Result);
		}
		Order::End { of: None, .. } => {}
	}
	kinds
}

// Work is superseded in answer order. Evidence is superseded in
// issue order, as soon as the same step targets a newer result.
fn replace(nodes: &mut [GraphNode], events: &[guild_contract_kit::kit::Event]) {
	let mut work = BTreeMap::new();
	let mut answered = BTreeMap::new();
	for (index, event) in events.iter().enumerate() {
		answered.insert(event.order.0.to_string(), index);
		if matches!(event.what, What::Worked { .. }) {
			let Some(i) = nodes.iter().position(|node| node.number == event.order.0) else { continue };
			let Some(role) = nodes[i].role.clone() else { continue };
			if let Some(old) = work.insert(role, i) {
				nodes[old].state = NodeState::Stale;
				nodes[old].replaced_by = Some(nodes[i].id.clone());
			}
		}
	}
	for i in 0..nodes.len() {
		let (before, later) = nodes.split_at_mut(i);
		let current = &later[0];
		if !matches!(current.kind, NodeKind::Check | NodeKind::Review | NodeKind::Decide) {
			continue;
		}
		let Some(now) = current.subject.as_ref().and_then(|s| answered.get(&s.of)) else { continue };
		for old in before {
			if old.step == current.step
				&& old.replaced_by.is_none()
				&& old.subject.as_ref().and_then(|s| answered.get(&s.of)).is_some_and(|then| then < now)
			{
				old.state = NodeState::Stale;
				old.replaced_by = Some(current.id.clone());
			}
		}
	}
}

async fn visible_items(
	cx: &mut Cx<'_>,
	who: &Who,
	doc: &ContractRunDoc,
	include: impl Fn(u32) -> bool,
) -> Result<BTreeMap<u32, ItemDoc>, Fault> {
	let steps = doc.steps.iter().enumerate().map(|(i, s)| (i as u32 + 1, &s.item));
	let ids = steps.clone().filter(|(n, _)| include(*n)).map(|(_, id)| id.clone()).collect();
	let visible = cx.visible_among(who, ids).await?;
	cx.tx.load::<ItemDoc>(visible.iter().map(|id| within(&doc.workspace_id, id))).await?;
	let mut items = BTreeMap::new();
	for (number, id) in steps {
		if visible.contains(id) {
			items.insert(number, cx.item(id).await?);
		}
	}
	Ok(items)
}

fn open_point(
	what: Option<&What>,
	saved: &OrderedStep,
	item: &StoredItem,
	step: &StepOutline,
	source: StoppedOrder,
) -> Result<Option<OpenPoint>, Fault> {
	let point = |reason| OpenPoint { reason, findings: None, cut: None, report: None, source };
	let open = match what {
		Some(What::Failed) | None => {
			point(item.failure.as_ref().map_or_else(|| word(item.status), |f| f.message.clone()))
		}
		Some(What::Decided { choice, .. }) => {
			let answer = step.options.get(choice.checked_sub(1).ok_or_else(invalid)? as usize).ok_or_else(invalid)?;
			if step.release.as_ref() == Some(answer) {
				return Ok(None);
			}
			point(answer.clone())
		}
		Some(what @ (What::Reviewed { approved: false, .. } | What::Checked { passed: false, .. })) => {
			match evidence(what, saved, item, step, None).ok_or_else(invalid)?.1 {
				Evidence::Review { findings, cut, .. } => {
					OpenPoint { findings: Some(findings), cut: Some(cut), ..point("changes requested".into()) }
				}
				Evidence::Check { reason, report, timed_out, exit_code, .. } => {
					let reason = reason.unwrap_or_else(|| exit_description(timed_out, exit_code.into()));
					OpenPoint { report, ..point(reason) }
				}
				_ => return Err(invalid()),
			}
		}
		_ => return Ok(None),
	};
	Ok(Some(open))
}

fn push_if_fits<T: serde::Serialize>(
	entries: &mut Vec<T>,
	entry: T,
	budget: &mut usize,
	omitted: &mut u32,
) -> Result<(), Fault> {
	let size = serde_json::to_vec(&entry).map_err(Fault::internal)?.len() + 1;
	if size > *budget {
		*omitted += 1;
	} else {
		*budget -= size;
		entries.push(entry);
	}
	Ok(())
}

pub(crate) async fn stopped_result(cx: &mut Cx<'_>, who: &Who, root: &StoredItem) -> Result<Option<Submission>, Fault> {
	let doc: ContractRunDoc = cx.tx.get(&within(&root.workspace_id, &root.id)).await?.ok_or_else(invalid)?;
	if doc.erased || doc.run.state != ContractRunState::Stopped {
		return Ok(None);
	}
	let version = doc.version(cx).await?;
	let outline = &version.version.outline;
	if !doc.delegated(outline)? {
		return Ok(None);
	}
	let items = visible_items(cx, who, &doc, |_| true).await?;
	let (orders, events) = turn::prefix(&doc).ok_or_else(invalid)?;
	let mut points = vec![];
	let mut merges = vec![];
	// Scan newest first, so an answered repeat replaces the previous
	// finding and completed merges keep their own entries.
	let mut seen = BTreeSet::new();
	let mut released = BTreeSet::new();
	// Leave room for the two arrays, partial flag and omitted count.
	let mut budget = MAX_JSON_BYTES - 128;
	let mut omitted = 0;
	let prefix = format!("/v1/workspaces/{}", root.workspace_id);
	for (&n, item) in items.iter().rev() {
		let i = n as usize - 1;
		let saved = &doc.steps[i];
		let step = step_of(outline, orders.get(i).ok_or_else(invalid)?)?;
		let item = &*item.item;
		let what = events.iter().find(|e| e.order.0 == n).map(|e| &e.what);
		let merged = matches!(what, Some(What::Worked { .. })) && super::in_phase(outline, step, "Merging");
		if merged && let Some(subject) = &saved.subject {
			released.insert(&subject.of);
		}
		if !merged && (!seen.insert(step.number) || saved.subject.as_ref().is_some_and(|s| released.contains(&s.of))) {
			continue;
		}
		let commit = if merged {
			item.result.as_ref().and_then(|r| super::orders::revision(r, &step.gives).0)
		} else {
			saved
				.subject
				.as_ref()
				.filter(|s| s.of.parse().is_ok_and(|q: u32| items.contains_key(&q)))
				.and_then(|s| s.commit.as_deref())
		};
		let source = StoppedOrder {
			step: step.name.clone(),
			order: n,
			key: item.key.clone(),
			work_item_id: item.id.clone(),
			item: format!("{prefix}/work-items/{}", item.id),
			run_id: saved.run_id.clone(),
			log: saved.run_id.as_ref().map(|run| format!("{prefix}/runs/{run}/log")),
			commit: commit.map(str::to_owned),
		};
		if merged {
			push_if_fits(&mut merges, source, &mut budget, &mut omitted)?;
		} else if let Some(point) = open_point(what, saved, item, step, source)? {
			push_if_fits(&mut points, point, &mut budget, &mut omitted)?;
		}
	}
	points.reverse();
	merges.reverse();
	let output = StoppedResult {
		open_points: points,
		merges,
		partial: items.len() != doc.steps.len(),
		omitted: (omitted > 0).then_some(omitted),
	};
	Ok(Some(Submission {
		summary: "The run stopped. See the open points and earlier merges.".into(),
		output: Some(json!(output)),
	}))
}

pub(super) async fn history_evidence(
	cx: &mut Cx<'_>,
	who: &Who,
	doc: &ContractRunDoc,
	page: &mut [ChainEntry],
) -> Result<(), Fault> {
	let mut answers = BTreeMap::new();
	for entry in page {
		if entry.kind == ChainKind::Event
			&& !entry.erased
			&& let Some(number) = entry.body.as_ref().and_then(|b| b.get("order")).and_then(Value::as_u64)
		{
			answers.insert(u32::try_from(number).map_err(|_| invalid())?, entry);
		}
	}
	let items = visible_items(cx, who, doc, |n| answers.contains_key(&n)).await?;
	if items.is_empty() {
		return Ok(());
	}
	let version = doc.recorded_version(cx).await?.ok_or_else(invalid)?;
	if version.text_erased() {
		return Ok(());
	}
	let (orders, events) = turn::prefix(doc).ok_or_else(invalid)?;
	for event in events {
		let n = event.order.0;
		let Some(item) = items.get(&n) else { continue };
		let i = n as usize - 1;
		let step = step_of(&version.version.outline, orders.get(i).ok_or_else(invalid)?)?;
		if let Some((_, proof)) = evidence(&event.what, &doc.steps[i], &item.item, step, None) {
			answers.get_mut(&n).ok_or_else(invalid)?.evidence = Some(proof);
		}
	}
	Ok(())
}

pub async fn get(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let root = cx.readable_item(&who).await?;
	let workspace = cx.workspace_id();
	let doc: ContractRunDoc = cx.tx.get(&within(&workspace, &root.item.id)).await?.ok_or_else(not_found)?;
	let run = &doc.run;
	let mut start = node(0, NodeKind::Start, "Start", 0, run.version);
	start.started_at = Some(run.started_at);
	start.ended_at = start.started_at;
	start.work_item_id = Some(run.work_item_id.clone());
	start.key = Some(root.item.key.clone());
	start.who = match &run.started_by {
		Actor::Member(id) => Some(Party::Member(id.clone())),
		Actor::Agent(id) => Some(Party::Agent(id.clone())),
		_ => None,
	};
	let mut graph = ContractGraph {
		contract: GraphContract {
			id: Some(run.contract_id.clone()),
			version: run.version,
			hash: run.hash.clone(),
			name: root.item.goal.clone(),
		},
		run: Some(GraphRun { work_item_id: run.work_item_id.clone(), head: run.head.number, state: run.state }),
		example: None,
		partial: true,
		nodes: vec![start],
		edges: vec![],
	};
	if doc.erased {
		return Reply::json(200, &graph);
	}
	let version = doc.recorded_version(cx).await?.ok_or_else(invalid)?;
	let outline = &version.version.outline;
	graph.contract.name.clone_from(&outline.name);
	if version.text_erased() {
		return Reply::json(200, &graph);
	}
	let items = visible_items(cx, &who, &doc, |_| true).await?;
	graph.partial = items.len() != doc.steps.len();
	let mut runs = vec![];
	let mut asks = vec![];
	for (&number, item) in &items {
		let step = &doc.steps[number as usize - 1];
		if let Some(id) = step.run_id.as_ref().or(item.item.run_id.as_ref()) {
			runs.push(within(&workspace, id));
		}
		if let Some(ask) = &step.ask {
			asks.push(within(&workspace, ask));
		}
	}
	cx.tx.load::<RunDoc>(runs).await?;
	cx.tx.load::<AskDoc>(asks).await?;
	let (_, events) = turn::prefix(&doc).ok_or_else(invalid)?;
	let mut causes = vec![0];
	let mut number = 0;
	let mut wave = 0;
	for (i, batch) in doc.batches.iter().enumerate() {
		if i > 0 {
			causes.push(events.get(i - 1).ok_or_else(invalid)?.order.0);
		}
		let bytes = BASE64.decode(batch).map_err(|_| invalid())?;
		let orders = wire::decode_orders(&bytes).ok_or_else(invalid)?;
		if orders.is_empty() {
			continue;
		}
		wave += 1;
		for order in orders {
			number += 1;
			if number > run.steps.ordered {
				break;
			}
			let mut current = if let Order::End { outcome, of } = &order {
				let done = *outcome == Outcome::Done;
				let mut end = node(number, NodeKind::End, if done { "Done" } else { "Stopped" }, wave, run.version);
				end.outcome = Some(if done { NodeOutcome::Done } else { NodeOutcome::Canceled });
				end.ordered_in = run.ordered_in;
				end.ended_at = run.ended_at;
				if let Some(q) = of
					&& items.contains_key(&q.0)
				{
					end.subject = Some(doc.result(cx, *q).await?.1);
				}
				end
			} else {
				let Some(item) = items.get(&number) else { continue };
				let saved = doc.steps.get(number as usize - 1).ok_or_else(invalid)?;
				let step = step_of(outline, &order)?;
				let kind = node_kind(step.kind).ok_or_else(invalid)?;
				let mut current = node(number, kind, &step.name, wave, run.version);
				current.step = Some(step.number);
				current.role.clone_from(&step.role);
				current.options.clone_from(&step.options);
				let held = match saved.run_id.as_ref().or(item.item.run_id.as_ref()) {
					Some(id) => Some(cx.run(id).await?.run),
					None => None,
				};
				live(&mut current, saved, &item.item, held.as_deref(), cx.is_stopped());
				// Work closes in workspace order, which may be ahead of the answer clock.
				let answered_at = match &saved.ask {
					Some(id) => {
						let ask = cx.ask(id).await?.ask;
						if let guild_contract::ask::AskBody::Question { choices, .. } = ask.body {
							current.options = choices;
						}
						ask.answered_at
					}
					_ => None,
				};
				if let Some(answer) = events.iter().find(|e| e.order.0 == number)
					&& let Some((outcome, proof)) = evidence(&answer.what, saved, &item.item, step, answered_at)
				{
					current.outcome = Some(outcome);
					current.evidence = Some(proof);
				}
				current
			};
			if current.subject.as_ref().is_some_and(|s| !graph.nodes.iter().any(|node| node.id == s.of)) {
				current.subject = None;
			}
			for (from, kind) in edges(&order, &causes) {
				if graph.nodes.iter().any(|node| node.number == from) {
					graph.edges.push(GraphEdge { from: from.to_string(), to: current.id.clone(), kind });
				}
			}
			graph.nodes.push(current);
		}
		causes.clear();
	}
	replace(&mut graph.nodes, &events);
	Reply::json(200, &graph)
}
