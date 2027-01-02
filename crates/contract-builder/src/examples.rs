//! Script the answers, never the orders. Replay through the production engine
//! with fresh memory and pass back the exact state from the previous result.
use std::collections::{BTreeMap, VecDeque};

use guild_contract::{contracts::*, values::ValueType};
use guild_contract_kit::state::decode_state;
use guild_contract_kit::validate::{AnswerFacts, Identity, Limits as TurnLimits, StepRule, check_answer, check_turn};
use guild_contract_kit::{
	kit::*,
	wire::{decode_turn, encode_next, encode_start},
};
use program_engine::{Engine, Export, Limits, Module};
use serde_json::{Value, json};

use crate::{BuildError, BuildResult, Result, engine_error, excerpt, outline, problem, source::PROGRAM};

pub(super) const CALL_LIMITS: Limits = Limits { fuel: guild_contract_kit::FUEL_PER_CALL, ..Limits::CONTRACT };

fn bad() -> Problem {
	problem(PROGRAM, 1, 1, "example received an invalid turn, reference or order for this outline")
}

fn inputs(o: &Outline, flag: bool) -> (BTreeMap<String, Value>, Needs) {
	let mut values = BTreeMap::new();
	let mut encoded = vec![];
	for n in &o.needs {
		let (value, item) = match n.kind {
			NeedType::Text => (json!("Example"), Val::Hidden),
			NeedType::Url => (json!("https://example.org"), Val::Hidden),
			NeedType::Commit => (json!("a".repeat(40)), Val::Hidden),
			NeedType::Number => (json!(1), Val::Number(1)),
			NeedType::YesNo => (json!(flag), Val::Flag(flag)),
			NeedType::Choice => (json!(n.choices[0]), Val::Choice(1)),
			NeedType::Unknown => unreachable!(),
		};
		values.insert(n.name.clone(), value);
		encoded.push(item);
	}
	(values, Needs { values: encoded })
}

pub(super) fn rules(o: &Outline) -> Vec<StepRule> {
	o.steps
		.iter()
		.map(|s| {
			let role = || Role(outline::role(o, s.role.as_ref().unwrap()));
			match s.kind {
				StepKind::Work => StepRule::Work(role()),
				StepKind::Check => StepRule::Check,
				StepKind::Review => StepRule::Review(role()),
				StepKind::Decide if s.release.is_none() => StepRule::Escalate(role()),
				StepKind::Decide => StepRule::Decide(role()),
				StepKind::Unknown => unreachable!(),
			}
		})
		.collect()
}

fn node(number: u32, kind: NodeKind, name: &str, wave: u32) -> GraphNode {
	GraphNode {
		number,
		step: None,
		version: None,
		kind,
		name: name.into(),
		wave,
		id: number.to_string(),
		state: NodeState::Planned,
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

fn answer(step: &StepOutline, node: &mut GraphNode, of: OrderNo, change: bool) -> What {
	let by = Who(node.number);
	let (what, outcome) = match step.kind {
		StepKind::Work => {
			let values = step
				.gives
				.iter()
				.map(|v| match v.kind {
					ValueType::Text | ValueType::Url | ValueType::Commit => Val::Hidden,
					ValueType::Number => Val::Number(1),
					ValueType::Boolean => Val::Flag(true),
					ValueType::Choice => Val::Choice(1),
					ValueType::Unknown(_) => unreachable!(),
				})
				.collect();
			(What::Worked { values }, NodeOutcome::Done)
		}
		StepKind::Check => (What::Checked { of, passed: true }, NodeOutcome::Passed),
		StepKind::Review => {
			let approved = !change;
			(What::Reviewed { of, approved, by }, if approved { NodeOutcome::Approved } else { NodeOutcome::Changes })
		}
		StepKind::Decide => (What::Decided { choice: outline::release(step).max(1), by }, NodeOutcome::Chosen),
		StepKind::Unknown => unreachable!(),
	};
	node.outcome = Some(outcome);
	what
}

// Give each order a distinct actor and owner. One runner per command and
// the order number as the immutable result suffice for both example runs.
pub(super) fn evidence(outline: &Outline, orders: &[Order], event: &Event) -> AnswerFacts {
	let number = event.order.0;
	let step = |id: Step| &outline.steps[id.0 as usize - 1];
	let role = |id: Role| &outline.roles[id.0 as usize - 1];
	let identity = |r| Identity { by: Who(number), member: true, human: role(r).person, person: true };
	match orders[number as usize - 1] {
		Order::Work { step: id, .. } => {
			let gives = &step(id).gives;
			let output_valid = matches!(&event.what, What::Worked { values } if values.len() == gives.len()
			&& values.iter().zip(gives).all(|(value, field)| match value {
				Val::Absent => !field.required,
				Val::Hidden => matches!(field.kind, ValueType::Text | ValueType::Url | ValueType::Commit),
				Val::Number(n) => field.kind == ValueType::Number && n.unsigned_abs() <= guild_contract_kit::wire::MAX_NUMBER as u64,
				Val::Flag(_) => field.kind == ValueType::Boolean,
				Val::Choice(c) => field.kind == ValueType::Choice && *c > 0 && *c as usize <= field.choices.len(),
			}));
			AnswerFacts::Work { member: true, output_valid }
		}
		Order::Check { step: id, .. } => {
			let command = outline.commands.iter().position(|c| Some(c) == step(id).run.as_ref()).unwrap() as u32 + 1;
			let runner = u64::from(u32::MAX) + u64::from(command);
			AnswerFacts::Check { command, ran: command, bound: runner, runner, exit: 0, same_result: true }
		}
		Order::Review { role: r, .. } => {
			let excluded = orders
				.iter()
				.enumerate()
				.filter_map(|(i, o)| {
					let other = match *o {
						Order::Work { role, .. } | Order::Review { role, .. } | Order::Decide { role, .. } => role,
						_ => return None,
					};
					role(r).never.contains(&role(other).name).then_some(Who(i as u32 + 1))
				})
				.collect();
			AnswerFacts::Review { identity: identity(r), same_result: true, excluded }
		}
		Order::Decide { role: r, step: id, .. } => {
			let options = step(id).options.len() as u32;
			if step(id).release.is_none() {
				AnswerFacts::Escalate { identity: identity(r), same_result: true, options }
			} else {
				AnswerFacts::Decide { identity: identity(r), same_result: true, options }
			}
		}
		Order::End { .. } => unreachable!(),
	}
}

struct Script<'a> {
	outline: &'a Outline,
	graph: ContractGraph,
	pending: VecDeque<(u32, What)>,
	change: bool,
	wave: u32,
}

impl Script<'_> {
	fn edges(&mut self, to: u32, order: &Order, causes: &[u32]) {
		// A result or work dependency takes precedence over the answer that triggered the wave.
		let mut incoming: BTreeMap<_, _> = causes.iter().map(|&q| (q, EdgeKind::Order)).collect();
		match order {
			Order::Work { after, .. } => incoming.extend(after.iter().map(|q| (q.0, EdgeKind::After))),
			Order::Review { of, .. }
			| Order::Check { of, .. }
			| Order::Decide { of, .. }
			| Order::End { of: Some(of), .. } => {
				incoming.insert(of.0, EdgeKind::Result);
			}
			Order::End { of: None, .. } => {}
		}
		for (from, kind) in incoming {
			self.graph.edges.push(GraphEdge { from: from.to_string(), to: to.to_string(), kind });
		}
	}

	fn order(&mut self, order: &Order, causes: &[u32], phase: &StateOutline) -> Result<bool> {
		let number = self.graph.nodes.len() as u32;
		self.edges(number, order, causes);
		let (id, kind, subject) = match order {
			Order::End { outcome, of } => {
				let done = *outcome == Outcome::Done;
				let mut end = node(number, NodeKind::End, &phase.name, self.wave);
				end.ordered_in = Some(phase.number);
				if let Some(OrderNo(of)) = *of {
					end.subject = Some(NodeSubject { of: of.to_string(), digest: None, commit: None });
				}
				end.outcome = Some(if done { NodeOutcome::Done } else { NodeOutcome::Canceled });
				self.graph.nodes.push(end);
				return Ok(true);
			}
			Order::Work { step, .. } => (step, NodeKind::Work, None),
			Order::Review { step, of, .. } => (step, NodeKind::Review, Some(*of)),
			Order::Check { step, of } => (step, NodeKind::Check, Some(*of)),
			Order::Decide { step, of, .. } => (step, NodeKind::Decide, Some(*of)),
		};
		let index = id.0.checked_sub(1).ok_or_else(bad)?;
		let s = self.outline.steps.get(index as usize).ok_or_else(bad)?;
		let mut step = node(number, kind, &s.name, self.wave);
		step.step = Some(s.number);
		step.ordered_in = Some(phase.number);
		step.role = s.role.clone();
		step.options = s.options.clone();
		if let Some(OrderNo(of)) = subject {
			step.subject = Some(NodeSubject { of: of.to_string(), digest: None, commit: None });
		}
		let change = s.kind == StepKind::Review
			&& (self.outline.reviewed.is_none()
				|| self.outline.library_phase(phase) == Some("Reviewing") && phase.steps.get(1) == Some(&s.number))
			&& std::mem::take(&mut self.change);
		self.pending.push_back((number, answer(s, &mut step, subject.unwrap_or(OrderNo(0)), change)));
		self.graph.nodes.push(step);
		Ok(false)
	}

	fn run(mut self, engine: &Engine, module: &Module, flag: bool) -> BuildResult<Option<Example>> {
		let (needs, initial) = inputs(self.outline, flag);
		let mut input = encode_start(&initial).ok_or_else(bad)?;
		let mut causes = vec![0];
		let steps = rules(self.outline);
		let mut issued = vec![];
		let mut answers = vec![];
		let mut previous: Option<&StateOutline> = None;
		loop {
			let export = if answers.is_empty() { Export::Start } else { Export::Next };
			let result = engine.call(module, export, &input, CALL_LIMITS).map_err(|e| {
				if e != program_engine::Error::Steps {
					return engine_error("example call failed", e);
				}
				// A trap has no step count. Replay only to measure the cost for
				// the author. The failed call can never supply a turn.
				let cost = match engine.call(module, export, &input, Limits::CONTRACT) {
					Ok(run) => format!("used {} fuel units, limit {} per call", run.steps, CALL_LIMITS.fuel),
					Err(e @ program_engine::Error::HostMemory) => return engine_error("example replay failed", e),
					Err(_) => format!("exceeded the limit of {} fuel units per call", CALL_LIMITS.fuel),
				};
				let example = match self.graph.example {
					Some(ExampleKind::ChangesOnce) => "changes_once",
					_ => "all_good",
				};
				problem(PROGRAM, 1, 1, format!("example {example} {export:?} {cost}")).into()
			})?;
			let Turn { state, orders } = decode_turn(&result.value).ok_or_else(bad)?;
			let (id, _, _) = decode_state(&state).ok_or_else(bad)?;
			let phase = self.outline.states.get(id.checked_sub(1).ok_or_else(bad)? as usize).ok_or_else(bad)?;
			if let Some(old) = previous
				&& old.number != phase.number
				&& !old.next.iter().any(|f| f.to == phase.number)
			{
				let from = excerpt(&old.name);
				let to = excerpt(&phase.name);
				let message = format!("example changed state from {from} to {to} outside the outline");
				return Err(problem(PROGRAM, 1, 1, message).into());
			}
			previous = Some(phase);
			let count = orders.len() as u32;
			if count > self.outline.limits.steps - (self.graph.nodes.len() as u32 - 1) {
				return Err(problem(PROGRAM, 1, 1, "example exceeds the step limit").into());
			}
			let limits = TurnLimits { steps: self.outline.limits.steps, at_once: self.outline.limits.at_once };
			// This also keeps a decision alone until it is answered.
			if !check_turn(&steps, &phase.steps, limits, &issued, &answers, &orders) {
				return Err(bad().into());
			}
			let mut ended = false;
			if !orders.is_empty() {
				self.wave += 1;
				for order in &orders {
					ended = self.order(order, &causes, phase)?;
				}
				causes.clear();
			}
			issued.extend(orders);
			if ended {
				#[cfg(test)]
				crate::tests::check_graph(&self.graph, &issued, &answers);
				return Ok((!self.change).then(|| Example {
					example: self.graph.example.unwrap(),
					needs,
					graph: self.graph,
				}));
			}
			let (order, what) = self.pending.pop_front().ok_or_else(bad)?;
			causes.push(order);
			let event = Event { order: OrderNo(order), issued: (self.graph.nodes.len() - 1) as u32, what };
			let facts = evidence(self.outline, &issued, &event);
			if !check_answer(&issued, &answers, &event, &facts) {
				return Err(
					problem(PROGRAM, 1, 1, "the example answer does not fit the history or the assigned role").into()
				);
			}
			input = encode_next(&initial, &state, &event).ok_or_else(bad)?;
			answers.push(event);
		}
	}
}

pub fn examples(o: &Outline, hash: &str, engine: &Engine, module: &Module) -> BuildResult<Vec<Example>> {
	let mut results = vec![];
	let flags: Vec<_> = o.needs.iter().filter(|n| n.kind == NeedType::YesNo).map(|n| n.name.as_str()).collect();
	for (example, flag) in
		[(ExampleKind::AllGood, true), (ExampleKind::ChangesOnce, true), (ExampleKind::AllGood, false)]
	{
		if !flag && flags.is_empty() {
			continue;
		}
		let graph = ContractGraph {
			contract: GraphContract { id: None, version: 1, hash: hash.into(), name: o.name.clone() },
			run: None,
			example: Some(example),
			partial: false,
			nodes: vec![node(0, NodeKind::Start, "Start", 0)],
			edges: vec![],
		};
		let script = Script {
			outline: o,
			graph,
			pending: VecDeque::new(),
			change: example == ExampleKind::ChangesOnce,
			wave: 0,
		};
		let result = script.run(engine, module, flag).map_err(|mut error| {
			if !flag && let BuildError::Refused(p) = &mut error {
				p.text = format!("{}, with {} false", p.text, flags.join(", ")).chars().take(2000).collect();
			}
			error
		})?;
		if flag && let Some(result) = result {
			results.push(result);
		}
	}
	Ok(results)
}
