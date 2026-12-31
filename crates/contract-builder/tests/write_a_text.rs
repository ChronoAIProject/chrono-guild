use std::fs;

use contract_builder::build;
use guild_contract::contracts::{ContractVersion, ExampleKind, NodeOutcome, Outline, VersionState};
use guild_contract_kit::{
	kit::*,
	state::{Payload, decode_state},
	trace::is_pending,
	validate::{AnswerFacts, Identity, Limits as TurnLimits, StepRule, check_answer, check_turn},
	wire::{decode_turn, encode_next, encode_start},
};
use program_engine::{Engine, Export, Limits, Module};

const SOURCE: &str = include_str!("../../../contracts/built-in/write-a-text/contract.rs");
const OUTLINE: &str = include_str!("../../../contracts/built-in/write-a-text/outline.json");
const VERSION: &str = include_str!("../../../contracts/built-in/write-a-text/version.json");

#[test]
fn examples_show_the_reviewed_draft_at_approval_and_at_the_end() {
	let version: ContractVersion = serde_json::from_str(VERSION).unwrap();
	assert!(version.proven && version.promises.len() == 10);
	assert!(version.build.as_ref().unwrap().logic_sha256.as_ref().is_some_and(|hash| hash.len() == 64));
	assert_eq!(version.outline, serde_json::from_str::<Outline>(OUTLINE).unwrap());
	assert_eq!(version.examples.len(), 2);
	for (example, (kind, draft)) in
		version.examples.iter().zip([(ExampleKind::AllGood, 1), (ExampleKind::ChangesOnce, 3)])
	{
		assert_eq!(example.example, kind);
		let nodes = &example.graph.nodes;
		assert_eq!(nodes.len(), draft + 4);
		let steps: &[u32] = if draft == 1 { &[1, 2, 4] } else { &[1, 2, 3, 2, 4] };
		for (i, node) in nodes.iter().enumerate() {
			assert_eq!((node.number, node.wave), (i as u32, i as u32));
			assert_eq!(node.version, None);
			let step = i.checked_sub(1).and_then(|j| steps.get(j)).copied();
			assert_eq!(node.step, step);
			if let Some(step) = step {
				let state = &version.outline.states[node.ordered_in.unwrap() as usize - 1];
				assert!(state.steps.contains(&step));
			}
		}
		assert_eq!(nodes[0].name, "Start");
		assert_eq!(nodes[1].name, "Write a draft");
		if draft == 3 {
			assert_eq!(nodes[2].name, "Read the draft");
			assert_eq!(nodes[2].outcome, Some(NodeOutcome::Changes));
			assert_eq!(nodes[2].subject.as_ref().unwrap().of, "1");
			assert_eq!(nodes[3].name, "Revise the draft");
		}
		let last = &nodes[draft + 1..];
		assert_eq!(last[0].outcome, Some(NodeOutcome::Approved));
		assert_eq!(last[1].outcome, Some(NodeOutcome::Chosen));
		assert_eq!(last[1].options, ["Approve", "Stop"]);
		assert_eq!(last[2].outcome, Some(NodeOutcome::Done));
		for (node, label) in last.iter().zip(["Read the draft", "Approve the text", "Done"]) {
			assert_eq!(node.name, label);
			assert_eq!(node.subject.as_ref().unwrap().of, nodes[draft].id);
		}
	}
}

// Keep the executable and its transition relation in sync. Each change
// must reach the named theorem and fail at its exact postcondition.
#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn mutations_break_each_promise() {
	let mut checked = 0;
	for id in SOURCE.lines().filter_map(|line| line.strip_prefix("// promise ")) {
		let mut outline = OUTLINE.to_string();
		let mut rust = SOURCE.to_string();
		match id {
			"outline" => rust = rust.replace("Step(5)", "Step(6)"),
			"start_order" => {
				rust = rust
					.replace("issue(Phase::Building", "issue(Phase::Repairing")
					.replace("t.state.phase is Building", "t.state.phase is Repairing");
			}
			"fresh_gate" => {
				// Skip the review of a revision.
				rust = rust
					.replacen("Phase::Building | Phase::Repairing", "Phase::Building", 1)
					.replace("old is Building || old is Repairing", "old is Building");
			}
			"repairs" => {
				rust = rust.replace("after.push(x.b.first);", "").replace("seq![of, x.b.first]", "seq![of]");
			}
			"on_red" => rust = rust.replace("choice: 1", "choice: 0"),
			"independent_reviews" => {
				outline = outline.replace(r#""never":["writer","approver"]"#, r#""never":["approver"]"#)
			}
			"person_said_yes" => {
				// Let the writer vote, leaving the escalation with a person.
				outline =
					outline.replacen(r#""kind":"decide", "role":"approver""#, r#""kind":"decide", "role":"writer""#, 1);
				rust = rust.replace("Step(4), role: Role(3)", "Step(4), role: Role(1)");
			}
			"right_result" => rust = rust.replacen("of: Some(q)", "of: None", 2),
			"frontier" => rust = rust.replace("Outcome::Stopped, of: None", "Outcome::Stopped, of: Some(e.order)"),
			"progress" => {
				// Ask another question at the same rank after approval.
				rust = rust.replace("Phase::Done, z", "Phase::Asking, z").replace("p is Done", "p is Asking").replacen(
					"Order::End { outcome: Outcome::Done, of: Some(q) }",
					"Order::Decide { step: Step(5), role: Role(3), of: q }",
					2,
				);
			}
			_ => panic!("missing mutation for {id}"),
		}
		assert!(outline != OUTLINE || rust != SOURCE, "{id}");
		let expected = rust.lines().position(|line| line.contains(&format!("ensures claim_{id}("))).unwrap() + 1;
		let dir = tempfile::tempdir().unwrap();
		fs::write(dir.path().join("outline.json"), outline).unwrap();
		fs::write(dir.path().join("contract.rs"), rust).unwrap();
		let artifact = build(dir.path()).unwrap();
		let v = artifact.version;
		assert_eq!(v.state, VersionState::Refused, "{id}");
		assert!(!v.proven && artifact.module.is_none() && v.build.is_none());
		let p = &v.problems[0];
		assert!(p.text.contains("postcondition"), "{id}: {p:?}");
		assert_eq!((p.file.as_str(), p.line as usize), ("contract.rs", expected), "{id}: {p:?}");
		println!("{id} failed at its postcondition");
		checked += 1;
	}
	assert_eq!(checked, 10);
}

const WASM: &[u8] = include_bytes!("../../../contracts/built-in/write-a-text/contract.wasm");
const WRITER: Role = Role(1);
const READER: Role = Role(2);
const APPROVER: Role = Role(3);
const HOLDERS: [Who; 3] = [Who(1), Who(2), Who(3)];
const STEPS: &[StepRule] = &[
	StepRule::Work(WRITER),
	StepRule::Review(READER),
	StepRule::Work(WRITER),
	StepRule::Decide(APPROVER),
	StepRule::Escalate(APPROVER),
];

// The roles are pinned before the first order, including the person
// who might only be asked after several revisions.
fn excluded(outline: &Outline, holders: &[Who; 3]) -> Vec<Who> {
	let never = &outline.roles[READER.0 as usize - 1].never;
	outline.roles.iter().zip(holders).filter_map(|(r, &who)| never.contains(&r.name).then_some(who)).collect()
}

fn bind_reader(outline: &Outline, holders: &[Who; 3]) -> Option<Vec<Who>> {
	let other = excluded(outline, holders);
	(!other.contains(&holders[READER.0 as usize - 1])).then_some(other)
}

#[test]
fn reader_cannot_be_the_approver_or_writer() {
	let mut run = Run::start();
	run.write(1);
	for reader in [Who(3), Who(1)] {
		let holders = [Who(1), reader, Who(3)];
		assert_eq!(bind_reader(&run.outline, &holders), None);
		// Even if the host let that binding through, the kit must reject
		// the approval from the authenticated holder of both roles.
		let event =
			Event { order: OrderNo(2), issued: 2, what: What::Reviewed { of: OrderNo(1), approved: true, by: reader } };
		let facts = AnswerFacts::Review {
			identity: Identity { by: reader, member: true, human: false, person: reader == Who(3) },
			same_result: true,
			excluded: excluded(&run.outline, &holders),
		};
		assert!(!check_answer(&run.orders, &run.events, &event, &facts));
	}
}

struct Run {
	engine: Engine,
	module: Module,
	outline: Outline,
	excluded: Vec<Who>,
	state: Vec<u64>,
	orders: Vec<Order>,
	events: Vec<Event>,
}

impl Run {
	fn start() -> Self {
		let engine = Engine::new().unwrap();
		let module = engine.load(WASM).unwrap();
		let outline: Outline = serde_json::from_str(OUTLINE).unwrap();
		assert_eq!((outline.limits.steps, outline.limits.at_once, outline.limits.days), (8, 1, 7));
		assert_eq!(outline.steps[3].release.as_deref(), Some("Approve"));
		assert_eq!(outline.steps[4].release, None);
		assert_eq!(outline.roles[1].never, ["writer", "approver"]);
		assert!(outline.roles.iter().all(|r| r.apart.is_none() && !r.never.contains(&r.name)));
		assert!(outline.roles[2].person);
		let excluded = bind_reader(&outline, &HOLDERS).expect("reader also holds an excluded role");
		let mut run = Self { engine, module, outline, excluded, state: vec![], orders: vec![], events: vec![] };
		assert!(run.apply(None));
		assert_eq!(run.orders, [Order::Work { step: Step(1), role: WRITER, after: vec![] }]);
		run
	}

	// This host binds writer, reader and approver to principals 1, 2 and 3.
	// Only the third is a person. Each work result is pinned by order number.
	fn accepts(&self, e: &Event) -> bool {
		let identity = |role: Role| Identity {
			by: HOLDERS[role.0 as usize - 1],
			member: true,
			human: self.outline.roles[role.0 as usize - 1].person,
			person: HOLDERS[role.0 as usize - 1] == Who(3),
		};
		let latest = self.events.iter().rev().find(|x| matches!(x.what, What::Worked { .. })).map(|x| x.order);
		let n = e.order.0 as usize;
		if n == 0 || n > self.orders.len() {
			return false;
		}
		let facts = match &self.orders[n - 1] {
			Order::Work { .. } => AnswerFacts::Work {
				member: true,
				output_valid: matches!(&e.what, What::Worked { values } if values == &[Val::Hidden]),
			},
			Order::Review { role, of, .. } => AnswerFacts::Review {
				identity: identity(*role),
				same_result: latest == Some(*of),
				excluded: self.excluded.clone(),
			},
			Order::Decide { step, role, of } => {
				let step = &self.outline.steps[step.0 as usize - 1];
				let identity = identity(*role);
				let same_result = latest == Some(*of);
				let options = step.options.len() as u32;
				if step.release.is_none() {
					AnswerFacts::Escalate { identity, same_result, options }
				} else {
					AnswerFacts::Decide { identity, same_result, options }
				}
			}
			_ => return false,
		};
		check_answer(&self.orders, &self.events, e, &facts)
	}

	fn apply(&mut self, event: Option<Event>) -> bool {
		let needs = Needs { values: vec![Val::Hidden, Val::Absent, Val::Absent, Val::Absent] };
		let (export, input) = if let Some(e) = event {
			if !self.accepts(&e) {
				return false;
			}
			let input = encode_next(&needs, &self.state, &e).unwrap();
			self.events.push(e);
			(Export::Next, input)
		} else {
			(Export::Start, encode_start(&needs).unwrap())
		};
		let call = self.engine.call(&self.module, export, &input, Limits::CONTRACT).unwrap();
		// The longest measured call used under 34,000 fuel.
		assert!(call.steps <= 50_000, "{export:?} used {} fuel", call.steps);
		let Turn { state, orders } = decode_turn(&call.value).unwrap();
		let (id, rounds, payload) = decode_state(&state).unwrap();
		let entry = &self.outline.states[id as usize - 1];
		let phase = entry.phase.as_deref().unwrap_or(&entry.name);
		assert_eq!(entry.number, id);
		let limits = TurnLimits { steps: self.outline.limits.steps, at_once: self.outline.limits.at_once };
		assert!(check_turn(STEPS, &entry.steps, limits, &self.orders, &self.events, &orders));
		if let Some((old, _, _)) = decode_state(&self.state) {
			let next = &self.outline.states[old as usize - 1].next;
			let edge = next.iter().find(|f| f.to == id).expect("unlisted state change");
			assert!(edge.when.as_ref().is_some_and(|label| !label.trim().is_empty()));
		} else {
			assert_eq!(phase, "Building");
		}
		assert_eq!(orders.len(), 1);
		let expected = match (phase, &orders[0]) {
			("Checking", Order::Review { of, .. }) => Payload::Checking(begin(Batch {
				of: *of,
				test: None,
				first: OrderNo(self.orders.len() as u32 + 1),
				second: None,
			})),
			("Deciding", Order::Decide { of, .. }) => Payload::Subject(*of),
			("Building" | "Repairing", Order::Work { .. })
			| ("Asking", Order::Decide { .. })
			| ("Done" | "Stopped", Order::End { .. }) => Payload::Plain,
			_ => panic!("unexpected order in {}", entry.name),
		};
		assert_eq!(payload, expected, "wrong state payload in {}", entry.name);
		if matches!(orders[0], Order::Decide { .. }) {
			assert_eq!(self.orders.len(), self.events.len());
		}
		if let Order::End { outcome, .. } = &orders[0] {
			assert_eq!(phase, if *outcome == Outcome::Done { "Done" } else { "Stopped" });
		}
		self.orders.extend(orders);
		self.state = state;
		let revisions = self.orders.iter().filter(|o| matches!(o, Order::Work { step: Step(3), .. })).count();
		assert_eq!(rounds, Rounds { used: revisions as u32, limit: 2 });
		true
	}

	fn answer(&mut self, what: What, expected: Order) {
		let issued = self.orders.len() as u32;
		let order = OrderNo(issued);
		assert!(is_pending(&self.orders, &self.events, order));
		assert!(self.apply(Some(Event { order, issued, what })));
		assert_eq!(self.orders.last(), Some(&expected));
	}

	fn write(&mut self, draft: u32) {
		self.answer(
			What::Worked { values: vec![Val::Hidden] },
			Order::Review { step: Step(2), role: READER, of: OrderNo(draft) },
		);
	}

	fn pass(&mut self, draft: u32) {
		let of = OrderNo(draft);
		self.answer(
			What::Reviewed { of, approved: true, by: Who(2) },
			Order::Decide { step: Step(4), role: APPROVER, of },
		);
	}

	fn changes(&mut self, draft: u32) {
		self.answer(What::Reviewed { of: OrderNo(draft), approved: false, by: Who(2) }, revise(draft));
	}
}

fn revise(draft: u32) -> Order {
	Order::Work { step: Step(3), role: WRITER, after: vec![OrderNo(draft), OrderNo(draft + 1)] }
}

fn ask(draft: u32) -> Order {
	Order::Decide { step: Step(5), role: APPROVER, of: OrderNo(draft) }
}

fn decide(choice: u32) -> What {
	What::Decided { choice, by: Who(3) }
}

fn done(draft: u32) -> Order {
	Order::End { outcome: Outcome::Done, of: Some(OrderNo(draft)) }
}

fn stopped() -> Order {
	Order::End { outcome: Outcome::Stopped, of: None }
}

#[test]
fn all_good() {
	let mut r = Run::start();
	r.write(1);
	r.pass(1);
	r.answer(decide(1), done(1));
}

#[test]
fn changes_once() {
	let mut r = Run::start();
	r.write(1);
	r.changes(1);
	r.write(3);
	r.pass(3);
	r.answer(decide(1), done(3));
}

#[test]
fn third_request_asks_and_either_answer_or_failure_stops() {
	for answer in [decide(1), decide(2), What::Failed] {
		let mut r = Run::start();
		r.write(1);
		r.changes(1);
		r.write(3);
		r.changes(3);
		r.write(5);
		r.answer(What::Reviewed { of: OrderNo(5), approved: false, by: Who(2) }, ask(5));
		r.answer(answer, stopped());
		assert_eq!(r.orders.len(), 8);
	}
}

#[test]
fn last_revision_can_finish_in_eight_orders() {
	let mut r = Run::start();
	r.write(1);
	r.changes(1);
	r.write(3);
	r.changes(3);
	r.write(5);
	r.pass(5);
	r.answer(decide(1), done(5));
	assert_eq!(r.orders.len(), 8);
}

#[test]
fn failed_review_costs_a_revision_then_asks_at_the_limit() {
	let mut r = Run::start();
	r.write(1);
	r.answer(What::Failed, revise(1));
	r.write(3);
	r.answer(What::Failed, revise(3));
	r.write(5);
	r.answer(What::Failed, ask(5));
	r.answer(decide(2), stopped());
}

#[test]
fn failed_draft_or_revision_stops_without_a_result() {
	Run::start().answer(What::Failed, stopped());
	let mut r = Run::start();
	r.write(1);
	r.changes(1);
	r.answer(What::Failed, stopped());
}

#[test]
fn refusal_or_failed_vote_stops() {
	for answer in [decide(2), What::Failed] {
		let mut r = Run::start();
		r.write(1);
		r.pass(1);
		r.answer(answer, stopped());
	}
}

#[test]
fn repeated_order_and_review_of_the_old_draft_are_rejected() {
	let mut r = Run::start();
	r.write(1);
	r.changes(1);
	r.write(3);
	for (order, issued, subject) in [(2, 4, 1), (4, 4, 1), (4, 3, 3), (5, 4, 3)] {
		let what = What::Reviewed { of: OrderNo(subject), approved: true, by: Who(2) };
		assert!(!r.apply(Some(Event { order: OrderNo(order), issued, what })));
	}
	r.pass(3);
	r.answer(decide(1), done(3));
}

#[test]
fn wrong_reader_and_out_of_range_vote_do_not_advance_the_run() {
	let mut r = Run::start();
	r.write(1);
	let what = What::Reviewed { of: OrderNo(1), approved: true, by: Who(WRITER.0) };
	assert!(!r.apply(Some(Event { order: OrderNo(2), issued: 2, what })));
	r.pass(1);
	assert!(!r.apply(Some(Event { order: OrderNo(3), issued: 3, what: decide(3) })));
	r.answer(decide(2), stopped());
}
