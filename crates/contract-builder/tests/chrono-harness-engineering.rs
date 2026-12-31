use std::{fs, path::Path};

use guild_contract::contracts::{ContractVersion, ExampleKind, NeedType, Outline, StepKind, VersionState};
use guild_contract::values::ValueType;
use guild_contract_kit::{
	kit::{Event, Needs, Order, OrderNo, Outcome, Role, Rounds, Step, Val, What, Who},
	state::decode_state,
	validate::{AnswerFacts, Identity, Limits as TurnLimits, StepRule, check_answer, check_turn},
	wire::{decode_turn, encode_next, encode_start},
};
use program_engine::{Engine, Export, Limits, Module};
use sha2::{Digest, Sha256};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts/built-in/chrono-harness-engineering");

const REACTS: &str = "ensures reacts(n, s, e, out)";
const BROKEN_BODIES: [(&str, &str, &str, &str); 12] = [
	("outline", "step: Step(11)", "step: Step(12)", "ensures ask(out, z, q)"),
	(
		"start_order",
		"one(Phase::Planning, rounds(3), Order::Work { step: Step(1), role: Role(1)",
		"one(Phase::Building, rounds(3), Order::Work { step: Step(2), role: Role(2)",
		"ensures initial(n, out)",
	),
	(
		"fresh_gate",
		"return Turn { state: State { phase: Phase::Checking(x), rounds: z }, orders: Vec::new() };",
		"return stop(z);",
		REACTS,
	),
	("repairs", "one(Phase::Repairing, r,", "one(Phase::Repairing, z,", "ensures repair(out, z, q, after@)"),
	("on_red", "_ => stop(z),\n\t\t},\n\t\tPhase::Merging", "_ => stuck(z, k),\n\t\t},\n\t\tPhase::Merging", REACTS),
	("test_before_merge", "if !opens(x) {", "if let Mark::No = x.t { return merge(z, b.of); } if !opens(x) {", REACTS),
	(
		"independent_reviews",
		"if !opens(x) {",
		"if let (Mark::Yes(a), Mark::Yes(c)) = (x.a, x.z) { if a.0 == c.0 { return merge(z, b.of); } } if !opens(x) {",
		REACTS,
	),
	(
		"right_result",
		"one(Phase::Done, z, Order::End { outcome: Outcome::Done, of: Some(h)",
		"one(Phase::Done, z, Order::End { outcome: Outcome::Done, of: Some(q)",
		REACTS,
	),
	("progress", "choice: 2, .. } => merge", "choice: 2, .. } => decide", REACTS),
	(
		"frontier",
		"one(Phase::Stopped, z, Order::End { outcome: Outcome::Stopped, of: None })",
		"Turn { state: State { phase: Phase::Stopped, rounds: z }, orders: Vec::new() }",
		"ensures stopped_turn(out)",
	),
	("person_where_needed", "passed: true, .. } => merge", "passed: false, .. } => merge", REACTS),
	(
		"confirmed",
		"one(Phase::Confirming(record(g, &e)), z,\n\t\t\t\t\tOrder::Review { step: Step(10), role: Role(6), of: h })",
		"one(Phase::Done, z, Order::End { outcome: Outcome::Done, of: Some(h) })",
		REACTS,
	),
];

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn broken_bodies_fail_their_postconditions() {
	let dir = Path::new(DIR);
	let source = fs::read_to_string(dir.join("contract.rs")).unwrap();
	let copy = tempfile::tempdir().unwrap();
	fs::copy(dir.join("outline.json"), copy.path().join("outline.json")).unwrap();
	for (id, before, broken, postcondition) in BROKEN_BODIES {
		assert_eq!(source.matches(before).count(), 1, "{id}");
		let rust = source.replace(before, broken);
		let line = rust.lines().position(|s| s.contains(postcondition)).unwrap() + 1;
		fs::write(copy.path().join("contract.rs"), rust).unwrap();
		let artifact = contract_builder::build(copy.path()).unwrap();
		let v = artifact.version;
		assert_eq!(v.state, VersionState::Refused, "{id}");
		assert!(!v.proven && v.build.is_none() && artifact.module.is_none());
		let p = &v.problems[0];
		assert_eq!((p.file.as_str(), p.line as usize), ("contract.rs", line), "{id}: {p:?}");
		assert!(p.text.contains("postcondition not satisfied"), "{id}: {p:?}");
		println!("{id} failed at {postcondition} on line {line}");
	}
}

#[test]
fn build_record_matches_outline() {
	let dir = Path::new(DIR);
	let version: ContractVersion = serde_json::from_slice(&fs::read(dir.join("version.json")).unwrap()).unwrap();
	assert_eq!(version.number, 1);
	assert_eq!(version.state, VersionState::Built);
	assert_eq!(version.outline.name, "Chrono Harness Engineering");
	let source = version.source.unwrap();
	assert_eq!(source.outline, fs::read_to_string(dir.join("outline.json")).unwrap());
	assert_eq!(source.rust, fs::read_to_string(dir.join("contract.rs")).unwrap());
	assert_eq!(version.outline, serde_json::from_str::<Outline>(&source.outline).unwrap());
	let needs = &version.outline.needs;
	assert_eq!(needs.len(), 2);
	assert_eq!(needs[0].name, "goal");
	assert_eq!(needs[0].kind, NeedType::Text);
	assert_eq!(needs[1].name, "ask_before_merge");
	assert_eq!(needs[1].kind, NeedType::YesNo);
	assert!(needs.iter().all(|n| n.required));
	assert_eq!(version.outline.commands, ["test", "safe", "deployed"]);
	let roles = &version.outline.roles;
	assert_eq!(roles[2].never, ["builder"]);
	assert!(roles[3].person);
	assert_eq!(roles[5].never, ["builder", "merger"]);
	let outputs = |step: usize| {
		version.outline.steps[step - 1].gives.iter().map(|v| (v.name.as_str(), &v.kind, v.required)).collect::<Vec<_>>()
	};
	let link = ("link", &ValueType::Url, true);
	let commit = ("commit", &ValueType::Commit, true);
	assert_eq!(outputs(2), [link, commit]);
	assert_eq!(outputs(6), [link, commit]);
	assert_eq!(outputs(8), [commit]);
	let vote = &version.outline.steps[6];
	assert_eq!(vote.options, ["No", "Yes"]);
	assert_eq!(vote.release.as_deref(), Some("Yes"));
	let ask = &version.outline.steps[10];
	assert_eq!(ask.options, ["Nobody", "I take over"]);
	assert_eq!(ask.release, None);
	assert_eq!(version.hash, contract_builder::source_hash(&source));
	assert_eq!(
		version.build.unwrap().module_sha256,
		hex::encode(Sha256::digest(fs::read(dir.join("contract.wasm")).unwrap()))
	);
	assert!(version.proven && version.promises.iter().all(|p| p.proven));
	assert_eq!(version.promises.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), BROKEN_BODIES.map(|(id, ..)| id));
	assert_eq!(
		version.examples.iter().map(|e| e.example).collect::<Vec<_>>(),
		[ExampleKind::AllGood, ExampleKind::ChangesOnce]
	);
}

struct Run {
	engine: Engine,
	needs: Needs,
	module: Module,
	outline: Outline,
	rules: Vec<StepRule>,
	state: Vec<u64>,
	orders: Vec<Order>,
	answers: Vec<Event>,
	fuel: u64,
}

impl Run {
	fn start(ask: bool) -> Self {
		let dir = Path::new(DIR);
		let engine = Engine::new().unwrap();
		let module = engine.load(&fs::read(dir.join("contract.wasm")).unwrap()).unwrap();
		let outline: Outline = serde_json::from_slice(&fs::read(dir.join("outline.json")).unwrap()).unwrap();
		let rules = outline
			.steps
			.iter()
			.map(|s| {
				let role =
					|| Role(1 + outline.roles.iter().position(|r| Some(&r.name) == s.role.as_ref()).unwrap() as u32);
				match s.kind {
					StepKind::Work => StepRule::Work(role()),
					StepKind::Review => StepRule::Review(role()),
					StepKind::Check => StepRule::Check,
					StepKind::Decide if s.release.is_none() => StepRule::Escalate(role()),
					StepKind::Decide => StepRule::Decide(role()),
					StepKind::Unknown => panic!("unknown step"),
				}
			})
			.collect();
		let needs = Needs { values: vec![Val::Hidden, Val::Flag(ask)] };
		let mut run =
			Self { engine, needs, module, outline, rules, state: vec![], orders: vec![], answers: vec![], fuel: 0 };
		run.turn(None, "Planning", &[work(1, 1, &[])]);
		run
	}

	fn turn(&mut self, answer: Option<(u32, What)>, phase: &str, expected: &[Order]) {
		let needs = &self.needs;
		let (export, input) = if let Some((number, what)) = answer {
			let event = Event { order: OrderNo(number), issued: self.orders.len() as u32, what };
			let mut facts = match self.orders[number as usize - 1] {
				Order::Work { step, .. } => {
					let gives = &self.outline.steps[step.0 as usize - 1].gives;
					let output_valid = matches!(&event.what, What::Worked { values }
						if values.len() == gives.len() && values.iter().all(|v| *v == Val::Hidden));
					AnswerFacts::Work { member: true, output_valid }
				}
				Order::Check { step, .. } => {
					let command = match step.0 {
						3 => 1,
						4 => 2,
						9 => 3,
						_ => panic!("unexpected check"),
					};
					let configured = &self.outline.steps[step.0 as usize - 1].run;
					assert_eq!(configured.as_ref(), self.outline.commands.get(command as usize - 1));
					AnswerFacts::Check {
						command,
						ran: command,
						bound: 10,
						runner: 10,
						exit: i32::from(!matches!(event.what, What::Checked { passed: true, .. })),
						same_result: true,
					}
				}
				Order::Review { role, of, .. } => {
					let reviewer = &self.outline.roles[role.0 as usize - 1];
					let facts = |by| AnswerFacts::Review {
						identity: Identity { by, member: true, human: reviewer.person, person: false },
						same_result: true,
						excluded: reviewer
							.never
							.iter()
							.map(|r| match r.as_str() {
								"builder" => BUILDER,
								"merger" => MERGER,
								_ => panic!("unexpected role exclusion"),
							})
							.collect(),
					};
					let ineligible = if reviewer.name == "tester" { &[BUILDER, MERGER][..] } else { &[BUILDER][..] };
					for &by in ineligible {
						let what = What::Reviewed { of, approved: true, by };
						let invalid = Event { what, ..event };
						assert!(!check_answer(&self.orders, &self.answers, &invalid, &facts(by)));
					}
					let by = match event.what {
						What::Reviewed { by, .. } => by,
						What::Failed => Who(5),
						_ => panic!("expected a review"),
					};
					facts(by)
				}
				Order::Decide { step, role, .. } => {
					let decision = &self.outline.steps[step.0 as usize - 1];
					let human = self.outline.roles[role.0 as usize - 1].person;
					let identity = Identity { by: Who(3), member: true, human, person: true };
					let options = decision.options.len() as u32;
					if decision.release.is_some() {
						AnswerFacts::Decide { identity, same_result: true, options }
					} else {
						AnswerFacts::Escalate { identity, same_result: true, options }
					}
				}
				Order::End { .. } => panic!("answer after the end"),
			};
			assert!(check_answer(&self.orders, &self.answers, &event, &facts));
			match (&mut facts, &event.what) {
				(AnswerFacts::Check { same_result, .. }, What::Checked { passed: true, .. })
				| (AnswerFacts::Review { same_result, .. }, What::Reviewed { approved: true, .. })
				| (AnswerFacts::Decide { same_result, .. }, What::Decided { .. }) => {
					*same_result = false;
					assert!(!check_answer(&self.orders, &self.answers, &event, &facts));
				}
				_ => {}
			}
			let input = encode_next(needs, &self.state, &event).unwrap();
			self.answers.push(event);
			(Export::Next, input)
		} else {
			(Export::Start, encode_start(needs).unwrap())
		};
		let limits = Limits { fuel: guild_contract_kit::FUEL_PER_CALL, ..Limits::CONTRACT };
		let result = self.engine.call(&self.module, export, &input, limits).unwrap();
		self.fuel += result.steps;
		let turn = decode_turn(&result.value).unwrap();
		let (id, rounds, _) = decode_state(&turn.state).unwrap();
		let state = &self.outline.states[id as usize - 1];
		assert_eq!(state.phase.as_ref().unwrap_or(&state.name), phase);
		if !self.state.is_empty() {
			let (old, _, _) = decode_state(&self.state).unwrap();
			assert!(self.outline.states[old as usize - 1].next.iter().any(|edge| edge.to == id));
		}
		assert_eq!(turn.orders, expected);
		let limits = TurnLimits { steps: self.outline.limits.steps, at_once: self.outline.limits.at_once };
		assert!(check_turn(&self.rules, &state.steps, limits, &self.orders, &self.answers, &turn.orders));
		self.orders.extend(turn.orders);
		let repairs = self.orders.iter().filter(|o| matches!(o, Order::Work { step: Step(6), .. })).count();
		assert_eq!(rounds, Rounds { used: repairs as u32, limit: 3 });
		self.state = turn.state;
	}
}

fn work(step: u32, role: u32, after: &[u32]) -> Order {
	Order::Work { step: Step(step), role: Role(role), after: after.iter().copied().map(OrderNo).collect() }
}

const BUILDER: Who = Who(4);
const MERGER: Who = Who(6);
const STOP: Order = Order::End { outcome: Outcome::Stopped, of: None };

#[derive(Clone, Copy, PartialEq)]
enum Finding {
	Pass,
	Changes,
	FailedCheck,
	LostCheck,
	LostReview,
	SameReviewer,
	NeedsVote,
	LostSafeCheck,
	Refusal,
	UnsafeRefusal,
	VoteFailed,
	WorkFailed,
	MergeFailed,
	DeploymentRed,
	DeploymentFailed,
	TesterRed,
	TesterFailed,
	VotedTesterRed,
}

fn checked(of: OrderNo, passed: bool) -> What {
	What::Checked { of, passed }
}

fn vote(choice: u32) -> What {
	What::Decided { choice, by: Who(3) }
}

impl Run {
	fn latest(&self) -> u32 {
		self.orders.len() as u32
	}

	fn answer(&mut self, what: What, phase: &str, order: Order) {
		self.turn(Some((self.latest(), what)), phase, &[order]);
	}

	fn ask(&mut self, event: (u32, What), of: OrderNo, choice: u32) {
		self.turn(Some(event), "Asking", &[Order::Decide { step: Step(11), role: Role(4), of }]);
		self.answer(vote(choice), "Stopped", STOP);
	}

	fn repair(&mut self, event: (u32, What), deps: &[u32], round: usize) {
		if round == 3 {
			self.ask(event, OrderNo(deps[0]), 2);
		} else {
			self.turn(Some(event), "Repairing", &[work(6, 2, deps)]);
		}
	}

	fn finish(self) -> (u32, u64) {
		assert!(matches!(self.orders.last(), Some(Order::End { .. })));
		assert_eq!(self.answers.len() + 1, self.orders.len());
		(self.latest(), self.fuel)
	}
}

fn run(ask: bool, findings: &[Finding]) -> (u32, u64) {
	use Finding::*;

	let mut run = Run::start(ask);
	run.answer(What::Worked { values: vec![] }, "Building", work(2, 2, &[1]));
	for (round, &finding) in findings.iter().enumerate() {
		let n = run.latest();
		let of = OrderNo(n);
		if finding == WorkFailed {
			run.ask((n, What::Failed), of, 1);
			continue;
		}
		let review = || Order::Review { step: Step(5), role: Role(3), of };
		let change = What::Worked { values: vec![Val::Hidden, Val::Hidden] };
		run.turn(Some((n, change)), "Checking", &[Order::Check { step: Step(3), of }, review(), review()]);
		let second = What::Reviewed { of, approved: true, by: Who(2) };
		let first = match finding {
			LostReview => What::Failed,
			SameReviewer => What::Reviewed { of, approved: true, by: Who(2) },
			_ => What::Reviewed { of, approved: finding != Changes, by: Who(1) },
		};
		let test = if finding == LostCheck { What::Failed } else { checked(of, finding != FailedCheck) };
		run.turn(Some((n + 3, second)), "Checking", &[]);
		run.turn(Some((n + 1, test)), "Checking", &[]);
		let mut event = (n + 2, first);
		if matches!(finding, Changes | FailedCheck | LostCheck | LostReview | SameReviewer) {
			run.repair(event, &[n, n + 1, n + 2, n + 3], round);
			continue;
		}

		let safe = !matches!(finding, NeedsVote | LostSafeCheck | UnsafeRefusal | VotedTesterRed);
		if !ask {
			run.turn(Some(event), "Weighing", &[Order::Check { step: Step(4), of }]);
			event = (run.latest(), if finding == LostSafeCheck { What::Failed } else { checked(of, safe) });
		}
		if ask || !safe {
			run.turn(Some(event), "Deciding", &[Order::Decide { step: Step(7), role: Role(4), of }]);
			if matches!(finding, Refusal | UnsafeRefusal | VoteFailed) {
				run.answer(if finding == VoteFailed { What::Failed } else { vote(1) }, "Stopped", STOP);
				continue;
			}
			event = (run.latest(), vote(2));
		}
		run.turn(Some(event), "Merging", &[work(8, 5, &[n])]);
		let h = run.latest();
		let merged = OrderNo(h);
		if finding == MergeFailed {
			run.ask((h, What::Failed), merged, 1);
			continue;
		}
		let result = What::Worked { values: vec![Val::Hidden] };
		run.answer(result, "Confirming", Order::Check { step: Step(9), of: merged });
		match finding {
			DeploymentFailed => run.ask((h + 1, What::Failed), merged, 1),
			DeploymentRed => run.repair((h + 1, checked(merged, false)), &[h, h + 1], round),
			_ => {
				run.answer(
					checked(merged, true),
					"Confirming",
					Order::Review { step: Step(10), role: Role(6), of: merged },
				);
				let approved = !matches!(finding, TesterRed | VotedTesterRed);
				let reply = What::Reviewed { of: merged, approved, by: Who(5) };
				if finding == TesterFailed {
					run.ask((h + 2, What::Failed), merged, 1);
				} else if approved {
					run.answer(reply, "Done", Order::End { outcome: Outcome::Done, of: Some(merged) });
				} else {
					run.repair((h + 2, reply), &[h, h + 1, h + 2], round);
				}
			}
		}
	}
	run.finish()
}

#[test]
fn turns_and_fuel() {
	use Finding::*;
	for (name, ask, findings, expected) in [
		("all_good", false, &[Pass][..], (10, 304_187)),
		("changes_once", false, &[Changes, Pass], (14, 427_547)),
		("needs_vote", false, &[NeedsVote], (11, 332_455)),
		("deployed_red", false, &[DeploymentRed, Pass], (17, 519_999)),
		("round_limit", false, &[Changes; 4], (19, 573_373)),
		("failed_check", false, &[FailedCheck, Pass], (14, 427_547)),
		("lost_review", false, &[LostReview, Pass], (14, 426_894)),
		("vote_required", true, &[Pass], (10, 304_299)),
		("changes_with_vote", true, &[Changes, Pass], (14, 427_659)),
		("refusal", true, &[Refusal], (7, 201_094)),
		("unsafe_refusal", false, &[UnsafeRefusal], (8, 229_250)),
		("vote_failed", true, &[VoteFailed], (7, 200_660)),
		("safe_failed", false, &[LostSafeCheck], (11, 332_017)),
		("build_failed", false, &[WorkFailed], (4, 107_904)),
		("repair_failed", false, &[Changes, WorkFailed], (8, 231_264)),
		("merge_failed", false, &[MergeFailed], (9, 259_462)),
		("deployed_failed", false, &[DeploymentFailed], (10, 295_452)),
		("tester_failed", false, &[TesterFailed], (11, 331_451)),
		("vote_again", true, &[TesterRed, Pass], (18, 556_533)),
		("shared_limit", false, &[SameReviewer, LostCheck, TesterRed, DeploymentRed], (26, 794_341)),
		("last_repair", false, &[Changes, DeploymentRed, TesterRed, Pass], (29, 895_481)),
		("all_orders", false, &[VotedTesterRed; 4], (39, 1_201_589)),
	] {
		assert_eq!(run(ask, findings), expected, "{name}");
	}
}

#[test]
fn failed_plan_asks_about_failed_order() {
	let mut run = Run::start(false);
	run.ask((1, What::Failed), OrderNo(1), 1);
	assert_eq!(run.finish(), (3, 77_240));
}
