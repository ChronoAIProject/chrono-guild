//! Script the answers, never the orders. Replay through the production engine
//! with fresh memory and pass back the exact state from the previous result.
use std::collections::{BTreeMap, VecDeque};

use guild_contract::{contracts::*, values::ValueType};
use program_engine::{Engine, Export, Limits, Module};
use serde_json::{Value, json};

use crate::{Result, outline, problem, source::PROGRAM};

fn bad() -> Problem {
	problem(PROGRAM, 1, 1, "example received an invalid turn, reference or order for this outline")
}

fn inputs(o: &Outline) -> (BTreeMap<String, Value>, Vec<u64>) {
	let mut values = BTreeMap::new();
	let mut words = vec![o.needs.len() as u64];
	for n in &o.needs {
		let (value, encoded): (_, &[u64]) = match n.kind {
			NeedType::Text => (json!("Example"), &[0]),
			NeedType::Url => (json!("https://example.org"), &[0]),
			NeedType::Commit => (json!("a".repeat(40)), &[0]),
			NeedType::Number => (json!(1), &[1, 1]),
			NeedType::YesNo => (json!(true), &[2, 1]),
			NeedType::Choice => (json!(n.choices[0]), &[3, 1]),
			NeedType::Unknown => unreachable!(),
		};
		values.insert(n.name.clone(), value);
		words.extend(encoded);
	}
	(values, words)
}

struct Words<'a>(&'a [u64]);

impl<'a> Words<'a> {
	fn take(&mut self, n: usize) -> Result<&'a [u64]> {
		let (part, rest) = self.0.split_at_checked(n).ok_or_else(bad)?;
		self.0 = rest;
		Ok(part)
	}

	fn number(&mut self) -> Result<u32> {
		self.take(1)?[0].try_into().map_err(|_| bad())
	}
}

fn node(number: u32, kind: NodeKind, name: &str, wave: u32) -> GraphNode {
	GraphNode {
		number,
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

fn answer(step: &StepOutline, what: &mut GraphNode, of: u32, change: &mut bool) -> Vec<u64> {
	let (words, outcome) = match step.kind {
		StepKind::Work => {
			let mut words = vec![1, step.gives.len() as u64];
			for v in &step.gives {
				let encoded: &[u64] = match v.kind {
					ValueType::Text => &[0],
					ValueType::Number => &[1, 1],
					ValueType::Boolean => &[2, 1],
					ValueType::Choice => &[3, 1],
					ValueType::Unknown => unreachable!(),
				};
				words.extend(encoded);
			}
			(words, NodeOutcome::Done)
		}
		StepKind::Check => (vec![2, of.into(), 1], NodeOutcome::Passed),
		StepKind::Review => {
			let approved = !std::mem::take(change);
			(
				vec![3, of.into(), approved.into(), what.number.into()],
				if approved { NodeOutcome::Approved } else { NodeOutcome::Changes },
			)
		}
		StepKind::Decide => (vec![4, 1, what.number.into()], NodeOutcome::Chosen),
		StepKind::Unknown => unreachable!(),
	};
	what.outcome = Some(outcome);
	words
}

struct Script<'a> {
	outline: &'a Outline,
	graph: ContractGraph,
	pending: VecDeque<(u32, Vec<u64>)>,
	answered: Vec<bool>,
	change: bool,
	wave: u32,
}

impl Script<'_> {
	fn edge(&mut self, from: u32, to: u32, kind: EdgeKind) -> Result<()> {
		if self.answered.get(from as usize) != Some(&true) || (from == 0 && kind != EdgeKind::Order) {
			return Err(bad());
		}
		self.graph.edges.push(GraphEdge { from: from.to_string(), to: to.to_string(), kind });
		Ok(())
	}

	fn order(&mut self, words: &mut Words<'_>, cause: u32, phase: &StateOutline) -> Result<bool> {
		let number = self.graph.nodes.len() as u32;
		self.edge(cause, number, EdgeKind::Order)?;
		let tag = words.number()?;
		if tag == 5 {
			let done = match words.number()? {
				1 => true,
				0 => false,
				_ => return Err(bad()),
			};
			let of = words.number()?;
			if !self.pending.is_empty() {
				return Err(bad());
			}
			let mut end = node(number, NodeKind::End, if done { "Done" } else { "Stopped" }, self.wave);
			end.ordered_in = Some(phase.number);
			if of != 0 {
				self.edge(of, number, EdgeKind::Result)?;
				end.subject = Some(NodeSubject { of: of.to_string(), digest: None, commit: None });
			}
			end.outcome = Some(if done { NodeOutcome::Done } else { NodeOutcome::Canceled });
			self.graph.nodes.push(end);
			return Ok(true);
		}
		let index = words.number()?.checked_sub(1).ok_or_else(bad)?;
		let s = self.outline.steps.get(index as usize).ok_or_else(bad)?;
		let kind = match (tag, s.kind) {
			(1, StepKind::Work) => NodeKind::Work,
			(2, StepKind::Check) => NodeKind::Check,
			(3, StepKind::Review) => NodeKind::Review,
			(4, StepKind::Decide) => NodeKind::Decide,
			_ => return Err(bad()),
		};
		if !phase.steps.contains(&s.number) {
			return Err(bad());
		}
		let mut step = node(number, kind, &s.name, self.wave);
		step.ordered_in = Some(phase.number);
		step.role = s.role.clone();
		step.options = s.options.clone();
		if tag != 2 && words.number()? != outline::role(self.outline, s.role.as_ref().ok_or_else(bad)?) {
			return Err(bad());
		}
		let mut of = 0;
		match kind {
			NodeKind::Work => {
				for _ in 0..words.number()? {
					self.edge(words.number()?, number, EdgeKind::After)?;
				}
			}
			NodeKind::Check | NodeKind::Review => {
				of = words.number()?;
				self.edge(of, number, EdgeKind::Result)?;
				if self.graph.nodes[of as usize].kind != NodeKind::Work {
					return Err(bad());
				}
				step.subject = Some(NodeSubject { of: of.to_string(), digest: None, commit: None });
			}
			_ => (),
		}
		self.pending.push_back((number, answer(s, &mut step, of, &mut self.change)));
		self.answered.push(false);
		self.graph.nodes.push(step);
		Ok(false)
	}

	fn run(mut self, engine: &Engine, module: &Module) -> Result<Option<Example>> {
		let (needs, initial) = inputs(self.outline);
		let mut input = initial.clone();
		let mut cause = 0;
		let mut previous: Option<&StateOutline> = None;
		loop {
			let export = if cause == 0 { Export::Start } else { Export::Next };
			let bytes: Vec<_> = input.iter().flat_map(|v| v.to_le_bytes()).collect();
			let result = engine
				.call(module, export, &bytes, Limits::CONTRACT)
				.map_err(|e| problem(PROGRAM, 1, 1, format!("example call failed: {e}")))?;
			let output: Vec<_> = result.value.as_chunks::<8>().0.iter().copied().map(u64::from_le_bytes).collect();
			let mut turn = Words(&output);
			let n = turn.number()?;
			let state = turn.take(n as usize)?;
			let [_, _, id, ..] = state else {
				return Err(bad());
			};
			let phase = self.outline.states.get(id.checked_sub(1).ok_or_else(bad)? as usize).ok_or_else(bad)?;
			if let Some(old) = previous
				&& old.number != phase.number
				&& !old.next.iter().any(|f| f.to == phase.number)
			{
				return Err(problem(PROGRAM, 1, 1, "example changed state outside the outline"));
			}
			previous = Some(phase);
			let count = turn.number()?;
			if count > self.outline.limits.steps - (self.graph.nodes.len() as u32 - 1) {
				return Err(problem(PROGRAM, 1, 1, "example exceeds the step limit"));
			}
			let mut ended = false;
			self.wave += 1;
			for _ in 0..count {
				ended = self.order(&mut turn, cause, phase)?;
				if ended && count != 1 {
					return Err(bad());
				}
			}
			if !turn.0.is_empty() || self.pending.len() > self.outline.limits.at_once as usize {
				return Err(bad());
			}
			if ended {
				return Ok((!self.change).then(|| Example {
					example: self.graph.example.unwrap(),
					needs,
					graph: self.graph,
				}));
			}
			let (order, what) = self.pending.pop_front().ok_or_else(bad)?;
			self.answered[order as usize] = true;
			cause = order;
			input.clone_from(&initial);
			input.extend(state);
			input.extend([order as u64, (self.graph.nodes.len() - 1) as u64]);
			input.extend(what);
		}
	}
}

pub fn examples(o: &Outline, hash: &str, engine: &Engine, module: &Module) -> Result<Vec<Example>> {
	let mut results = vec![];
	for example in [ExampleKind::AllGood, ExampleKind::ChangesOnce] {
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
			answered: vec![true],
			change: example == ExampleKind::ChangesOnce,
			wave: 0,
		};
		if let Some(result) = script.run(engine, module)? {
			results.push(result);
		}
	}
	Ok(results)
}
