mod confirm;
mod inputs;

use std::fs;

use guild_contract::contracts::{ContractGraph, EdgeKind, ExampleKind, NodeKind, NodeOutcome, NodeState};
use guild_contract_kit::kit::{Event, Order, OrderNo};
use tempfile::TempDir;
use wasmparser::{Operator, Parser, Payload};

use super::*;

const CONTRACTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts");
fn example() -> BuildResult<Artifact> {
	build(&Path::new(CONTRACTS).join("builder/tests/small"))
}

const JSON: &str = include_str!("../../../contracts/builder/tests/small/outline.json");
const RUST: &str = include_str!("../../../contracts/builder/tests/small/contract.rs");

fn source_dir(outline: &str, rust: &str) -> TempDir {
	let dir = tempfile::tempdir().unwrap();
	fs::write(dir.path().join(source::OUTLINE), outline).unwrap();
	fs::write(dir.path().join(PROGRAM), rust).unwrap();
	dir
}

fn syntax_problem(text: &str) -> Problem {
	let Err(BuildError::Refused(p)) = syntax::parse(text) else { panic!("expected a syntax problem") };
	p
}

fn rejected(dir: &TempDir, expected: (&str, u32, u32)) -> Problem {
	let Err(BuildError::Refused(problem)) = build(dir.path()) else { panic!("expected refusal") };
	assert_eq!((problem.file.as_str(), problem.line, problem.column), expected);
	problem
}

#[test]
fn build_script() {
	let dir = source_dir(JSON, RUST);
	fs::write(dir.path().join("build.rs"), "").unwrap();
	rejected(&dir, ("build.rs", 1, 1));
}

#[test]
fn manifest() {
	let dir = source_dir(JSON, RUST);
	fs::write(dir.path().join("Cargo.toml"), "").unwrap();
	rejected(&dir, ("Cargo.toml", 1, 1));
}

#[cfg(unix)]
#[test]
fn linked_source() {
	let dir = source_dir(JSON, RUST);
	let file = dir.path().join(PROGRAM);
	fs::remove_file(&file).unwrap();
	std::os::unix::fs::symlink(source::OUTLINE, &file).unwrap();
	rejected(&dir, (PROGRAM, 1, 1));
}

#[test]
fn missing_file() {
	let dir = source_dir(JSON, RUST);
	fs::remove_file(dir.path().join(PROGRAM)).unwrap();
	rejected(&dir, (PROGRAM, 1, 1));
}

#[test]
fn outline_one_byte_over() {
	let p = rejected(&source_dir(&" ".repeat(32769), RUST), (source::OUTLINE, 1, 32769));
	assert!(p.text.contains("32 KiB") && p.text.contains("32769 bytes") && p.text.contains("1 over"), "{p:?}");
}

#[test]
fn pair_one_byte_over() {
	let dir = source_dir(&" ".repeat(32768), &"é".repeat(32768));
	assert!(source::pair(dir.path()).is_ok());
	fs::write(dir.path().join(PROGRAM), format!("{}x", "é".repeat(32768))).unwrap();
	rejected(&dir, (PROGRAM, 1, 32769));
}

#[test]
fn rust_limit_counts_bytes_even_when_the_pair_fits() {
	let dir = source_dir(JSON, &"é".repeat(32770));
	let p = rejected(&dir, (PROGRAM, 1, 32769));
	assert!(p.text.contains("64 KiB") && p.text.contains("65540 bytes") && p.text.contains("4 over"), "{p:?}");
}

#[test]
fn source_hash_matches_the_contract_vector() {
	let outline = r#"{"name":"Test","needs":[],"roles":[],"limits":{"steps":1,"at_once":1,"days":1},"steps":[],"states":[],"commands":[]}"#;
	let source = Source { outline: outline.into(), rust: "fn test() {}\n".into() };
	assert_eq!((source.outline.len(), source.rust.len()), (116, 13));
	assert_eq!(source_hash(&source), "fa54d06fa733aa8ad697895ec37f79511874fc2a7b22addf1b4022af8673c3de");
}

#[test]
fn source_hash_counts_utf8_bytes_and_preserves_line_endings() {
	let mut s = Source { outline: "{}\r\n".into(), rust: "// é".into() };
	let a = source_hash(&s);
	assert_eq!(a, digest(b"\0\0\0\0\0\0\0\x04{}\r\n\0\0\0\0\0\0\0\x05// \xc3\xa9"));
	s.outline = "{}\n".into();
	assert_ne!(a, source_hash(&s));
}

#[test]
fn limits_and_references() {
	for (before, after) in [
		("\"steps\":3", "\"steps\":201"),
		("\"to\":2", "\"to\":6"),
		("\"role\":\"reader\"", "\"role\":\"stranger\""),
		("\"type\":\"text\"", "\"type\":\"future\""),
		("\"number\":1", "\"number\":0"),
	] {
		let p = outline::parse(&JSON.replace(before, after)).unwrap_err();
		assert_eq!(p.file, source::OUTLINE);
		assert!(p.line > 1 && p.column > 1);
	}
}

#[test]
fn duplicate_promise() {
	let p = promises("// promise change A\n// promise change B").unwrap_err();
	assert_eq!((p.line, p.column), (2, 1));
}

#[test]
fn refusal_has_problems_before_library_or_compiler_lookup() {
	let dir = source_dir(JSON, "// promise test A claim\nunsafe fn bad() {}");
	let artifact = build(dir.path()).unwrap();
	let record = artifact.version;
	assert_eq!(record.state, VersionState::Refused);
	assert_eq!(record.problems[0].line, 2);
	assert_eq!(record.problems[0].column, 1);
	assert!(!record.proven && !record.promises[0].proven && record.build.is_none() && artifact.module.is_none());
}

// Inspect the delivered module independently of engine validation. The
// implicit function label is not an explicit block.
fn inspect(wasm: &[u8]) -> usize {
	let mut exports = vec![];
	let mut peak = 0;
	for part in Parser::new(0).parse_all(wasm) {
		match part.unwrap() {
			Payload::ImportSection(imports) => assert_eq!(imports.count(), 0),
			Payload::ExportSection(section) => exports.extend(section.into_iter().map(|e| e.unwrap().name)),
			Payload::CodeSectionEntry(body) => {
				let mut depth = 0usize;
				for op in body.get_operators_reader().unwrap() {
					match op.unwrap() {
						Operator::Block { .. } | Operator::Loop { .. } | Operator::If { .. } => {
							depth += 1;
							peak = peak.max(depth);
						}
						Operator::End => depth = depth.saturating_sub(1),
						_ => (),
					}
				}
			}
			_ => (),
		}
	}
	exports.sort();
	assert_eq!(exports, ["input", "memory", "next", "start"]);
	assert!(wasm.len() <= 1024 * 1024);
	assert!(peak > 0);
	println!("{} bytes, maximum explicit block depth {peak}, SHA-256 {}", wasm.len(), digest(wasm));
	peak
}

fn built(artifact: Artifact) -> (ContractVersion, Vec<u8>) {
	let version = artifact.version;
	assert_eq!(version.state, VersionState::Built, "{:?}", version.problems);
	let wasm = artifact.module.unwrap();
	let record = version.build.as_ref().unwrap();
	assert_eq!(record.source_sha256, version.hash);
	assert_eq!(record.module_sha256, digest(&wasm));
	assert_eq!(artifact.outline_sha256, digest(version.source.as_ref().unwrap().outline.as_bytes()));
	assert_eq!(artifact.contract_sha256, digest(version.source.as_ref().unwrap().rust.as_bytes()));
	(version, wasm)
}

// Check every example against the engine's orders and answers. An answer's
// issued count is the last order number of the wave it follows.
pub(super) fn check_graph(graph: &ContractGraph, orders: &[Order], answers: &[Event]) {
	let mut edges = std::collections::BTreeMap::new();
	for edge in &graph.edges {
		let pair = (&edge.from, &edge.to);
		assert_eq!(edges.insert(pair, edge.kind), None, "duplicate edge {pair:?}");
	}
	assert_eq!(graph.nodes.len(), orders.len() + 1);
	assert_eq!((graph.nodes[0].kind, graph.nodes[0].wave), (NodeKind::Start, 0));
	for (i, node) in graph.nodes.iter().enumerate() {
		assert_eq!(node.state, NodeState::Planned);
		assert_eq!(node.number, i as u32);
		assert_eq!(node.id, i.to_string());
		assert!(node.version.is_none());
		if i == 0 {
			continue;
		}
		assert!(node.outcome.is_some());
		if node.kind == NodeKind::Decide {
			assert!(node.evidence.is_none());
		}
		let prior = answers.iter().rfind(|a| a.issued < node.number).map_or(0, |a| a.issued);
		assert_eq!(node.wave, graph.nodes[prior as usize].wave + 1, "wave of order {i}");
		for from in &graph.nodes[..i] {
			let q = OrderNo(from.number);
			let expected = match &orders[i - 1] {
				Order::Check { of, .. }
				| Order::Review { of, .. }
				| Order::Decide { of, .. }
				| Order::End { of: Some(of), .. }
					if *of == q =>
				{
					EdgeKind::Result
				}
				Order::Work { after, .. } if after.contains(&q) => EdgeKind::After,
				_ if prior == 0 && from.number == 0 => EdgeKind::Order,
				_ if answers.iter().any(|a| a.issued == prior && a.order == q) => EdgeKind::Order,
				_ => continue,
			};
			assert_eq!(edges.remove(&(&from.id, &node.id)), Some(expected), "{} to {i}", from.number);
		}
	}
	assert!(edges.is_empty(), "unexpected edges {edges:?}");
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn same_source_same_module_and_two_real_runs() {
	let (v, wasm) = built(example().unwrap());
	assert_eq!(v.hash, "e51dcb6d6cb808797f022ee85d25f04f509480207708b984daca5c3c1561cddb");
	assert_eq!(digest(&wasm), "991180af3a3f131f81f7d395e75f3f47e48ab7ce94274cbc6c41bb274a0da89e");
	let logic = v.build.as_ref().unwrap().logic_sha256.as_ref().unwrap();
	assert_eq!(logic.len(), 64);
	let edited = changed(&format!("{RUST}\n// author note\n"));
	assert_ne!(&edited.version.build.unwrap().logic_sha256.unwrap(), logic);
	inspect(&wasm);
	let (again, bytes) = built(example().unwrap());
	assert_eq!(wasm, bytes);
	let library = &v.build.as_ref().unwrap().library;
	assert_eq!(library, &again.build.as_ref().unwrap().library);
	assert!(library.len() < 100);

	assert_eq!(v.examples, again.examples);
	replay_guide(&v, &wasm);
	replay_failed_draft(&v, &wasm);
	// Even an outline supplied directly, bypassing the source checks, must
	// not let the example host deliver an impossible approval.
	let mut invalid = v.outline.clone();
	invalid.roles[1].never.push("reader".into());
	let engine = Engine::new().unwrap();
	let module = engine.load(&wasm).unwrap();
	let Err(BuildError::Refused(err)) = examples::examples(&invalid, &v.hash, &engine, &module) else {
		panic!("expected example refusal")
	};
	assert!(err.text.contains("example answer"), "{err:?}");
	assert!(!v.proven && v.promises[0].proven && !v.promises[1].proven);
	assert_eq!(v.examples.len(), 2);
	for e in &v.examples {
		let good = e.example == ExampleKind::AllGood;
		assert_eq!(e.graph.contract.hash, v.hash);
		assert_eq!(
			e.graph.nodes.iter().map(|n| n.kind).collect::<Vec<_>>(),
			[NodeKind::Start, NodeKind::Work, NodeKind::Review, NodeKind::End]
		);
		assert_eq!(e.graph.nodes[2].ordered_in, Some(2));
		assert_eq!(e.graph.nodes[2].subject.as_ref().unwrap().of, "1");
		assert_eq!(e.graph.nodes[2].outcome, Some(if good { NodeOutcome::Approved } else { NodeOutcome::Changes }));
		assert_eq!(e.graph.nodes[3].name, if good { "Done" } else { "Stopped" });
		assert_eq!(e.graph.nodes[3].subject.is_some(), good);
	}
}

fn changed(source: &str) -> Artifact {
	let dir = source_dir(JSON, source);
	build(dir.path()).unwrap()
}

fn rejects_wrong_start_order(name: &str, outline: &str, rust: &str) {
	let dir = source_dir(outline, &rust.replacen("step: Step(1)", "step: Step(2)", 1));
	let artifact = build(dir.path()).unwrap();
	let v = artifact.version;
	assert_eq!(v.state, VersionState::Refused, "{name}");
	assert!(!v.proven && v.build.is_none() && artifact.module.is_none(), "{name}");
	let p = &v.problems[0];
	let line = rust.lines().position(|s| s.contains("ensures initial(n, out)")).unwrap() + 1;
	assert_eq!((p.file.as_str(), p.line as usize), (PROGRAM, line), "{name}: {p:?}");
	assert!(p.text.contains("postcondition not satisfied"), "{name}: {p:?}");
	println!("{name} rejected step 2 at the start postcondition on line {line}");
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn generated_errors_point_to_model_functions() {
	let reviewed = include_str!("../../../contracts/builder/tests/reviewed-basic/contract.rs");
	let outline = include_str!("../../../contracts/builder/tests/reviewed-basic/outline.json");
	let private = |rust: &str| rust.replace("pub open spec fn initial", "open spec fn initial");
	let cases = [
		(JSON, private(RUST)),
		(JSON, RUST.replace("pub open spec fn reacts", "open spec fn reacts")),
		(JSON, RUST.replace("initial(n: Needs,", "initial(").replace("initial(n, out)", "initial(out)")),
		(outline, private(reviewed)),
	];
	let places = cases.map(|(outline, rust)| {
		let dir = source_dir(outline, &rust);
		let p = build(dir.path()).unwrap().version.problems.remove(0);
		(p.file, p.line)
	});
	assert_eq!(places, [10, 14, 10, 19].map(|line| (PROGRAM.to_owned(), line)));
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn generated_errors_skip_commented_functions() {
	let places = [("start", "initial(n, out)"), ("next", "reacts(n, s, e, out)")].map(|(name, post)| {
		let rust = RUST.replace(&format!("ensures {post}"), "ensures true");
		let source = format!("/*\npub fn {name}(s: Old) {{}}\n*/\n{rust}");
		let p = changed(&source).version.problems.remove(0);
		assert!(p.text.contains("postcondition"), "{p:?}");
		(p.file, p.line)
	});
	assert_eq!(places, [30, 39].map(|line| (PROGRAM.to_owned(), line)));
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn generated_errors_prefer_a_live_promise_then_its_lemma() {
	let rust = RUST.replace("ensures claim_outline(model(), ids(), r, i)", "ensures true");
	let places = ["", "/* /* nested */\n// promise outline\n*/\n", "// /*\n// promise outline\n"].map(|prefix| {
		let p = changed(&format!("{prefix}{rust}")).version.problems.remove(0);
		assert!(p.text.contains("Promise outline"), "{p:?}");
		(p.file, p.line)
	});
	assert_eq!(places, [83, 86, 2].map(|line| (PROGRAM.to_owned(), line)));
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn commented_promises_cannot_claim_an_author_rule() {
	let rust = RUST.replace(
		"// promise one_order The first turn issues one order.",
		"/*\n/* nested */\n// promise one_order A hidden claim.\n*/\n// /*\n// promise visible A live claim.",
	);
	let (v, _) = built(changed(&rust));
	assert_eq!(v.promises.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["outline", "visible"]);
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn wrong_start_order_in_examples_and_built_ins() {
	for name in [
		"builder/tests/small",
		"builder/tests/confirm",
		"builder/tests/reviewed-basic",
		"built-in/write-a-text",
		"built-in/chrono-harness-engineering",
		"built-in/chrono-harness-engineering-v2",
	] {
		let dir = Path::new(CONTRACTS).join(name);
		let outline = fs::read_to_string(dir.join(source::OUTLINE)).unwrap();
		let rust = fs::read_to_string(dir.join(PROGRAM)).unwrap();
		rejects_wrong_start_order(name, &outline, &rust);
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn wrong_start_order_in_both_phase_sets() {
	for code in [false, true] {
		let (outline, rust) = phases(code);
		rejects_wrong_start_order(if code { "code" } else { "text" }, &outline, &rust);
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn false_promise_fails_in_verus_and_has_no_module() {
	let source = RUST.replace("ensures r.t[0].orders@.len() == 1", "ensures r.t[0].orders@.len() == 2");
	let artifact = changed(&source);
	let v = artifact.version;
	assert_eq!(v.state, VersionState::Refused);
	assert!(!v.proven && !v.promises[0].proven);
	assert!(artifact.module.is_none() && v.build.is_none());
	assert!(v.promises.iter().all(|p| serde_json::json!(p).get("reason").is_none()));
	let p = &v.problems[0];
	assert!(p.text.contains("postcondition"), "{p:?}");
	assert_eq!((p.file.as_str(), p.line, p.column), (PROGRAM, 20, 13));
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn incompatible_precondition_is_not_a_proof_of_the_promise() {
	let source = RUST.replace("requires history(model(), r)", "requires false, history(model(), r)");
	let v = changed(&source).version;
	assert_eq!(v.state, VersionState::Refused);
	assert!(!v.proven && !v.promises[0].proven);
	assert!(v.problems[0].text.contains("precondition"), "{:?}", v.problems);
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn weaker_entry_promise_cannot_certify_the_model() {
	let v = changed(&RUST.replace("ensures initial(n, out)", "ensures true")).version;
	assert_eq!(v.state, VersionState::Refused);
	assert!(v.problems[0].text.contains("postcondition"), "{:?}", v.problems);
	let p = &v.problems[0];
	assert_eq!((p.file.as_str(), p.line), (PROGRAM, 27), "{p:?}");
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn only_a_matching_checked_proof_counts() {
	let (v, _) = built(changed(&format!("// promise absent A second claim\n// promise frontier\n{RUST}")));
	assert!(!v.proven && v.promises[0].proven && !v.promises[1].proven && !v.promises[2].proven);
	let claims = serde_json::json!(v.promises);
	assert!(claims[0].get("reason").is_none());
	assert_eq!(claims[1]["reason"], "no_proof");
	assert_eq!(claims[2]["reason"], "no_proof");
	assert_eq!(claims[3]["reason"], "author_rule");
	let (v, _) = built(changed(&RUST.replace("// promise ", "// ")));
	assert!(v.proven && v.promises.len() == 1 && v.promises[0].id == "outline");
	assert!(serde_json::json!(v.promises[0]).get("reason").is_none());
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn full_outline_and_many_arms() {
	let mut outline = outline::parse(JSON).unwrap();
	outline.limits.steps = 200;
	outline.limits.at_once = 20;
	outline.limits.days = 30;
	for n in 3..=200 {
		let mut step = outline.steps[0].clone();
		step.number = n;
		step.name = format!("Write {n}");
		outline.steps.push(step);
		if n > 4 {
			let mut state = outline.states[0].clone();
			state.number = n;
			state.name = format!("State {n}");
			state.steps = vec![n];
			// Only the original Building state needs the failed-draft transition.
			state.next.truncate(1);
			outline.states.push(state);
		}
	}
	let mut json = serde_json::to_string(&outline).unwrap();
	println!("{} bytes before padding", json.len());
	json.push_str(&" ".repeat(32768 - json.len()));
	let arms = (1..=200).map(|n| format!("{n} => e.order.0 / {n},\n")).collect::<String>();
	let rust = RUST
		.replace(" && t.state.rounds == s.rounds", "")
		.replace("rounds: s.rounds", &format!("rounds: rounds(match e.issued {{ {arms} _ => 0 }})"));
	let rust = format!("{rust}{}", " ".repeat(96 * 1024 - json.len() - rust.len()));
	let dir = source_dir(&json, &rust);
	let (_, wasm) = built(build(dir.path()).unwrap());
	inspect(&wasm);
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn tables_use_the_wire_indices_and_types() {
	use serde_json::json;
	let mut o: serde_json::Value = serde_json::from_str(JSON).unwrap();
	o["needs"] = json!([
		{"name":"color","type":"choice","required":false,"choices":["red","blue"]},
		{"name":"ok","type":"yes_no","required":true},
		{"name":"count","type":"number","required":true},
		{"name":"url","type":"url","required":true},
		{"name":"commit","type":"commit","required":true},
		{"name":"text","type":"text","required":true}
	]);
	o["commands"] = json!(["other", "test"]);
	o["roles"][1]["person"] = json!(true);
	o["steps"][0]["gives"] = json!([
		{"name":"color","type":"choice","required":true,"choices":["red","blue"]},
		{"name":"count","type":"number","required":true},
		{"name":"ok","type":"boolean","required":true},
		{"name":"text","type":"text","required":true}
	]);
	let steps = o["steps"].as_array_mut().unwrap();
	steps.push(json!({"number":3,"name":"Test","kind":"check","run":"test"}));
	steps
		.push(json!({"number":4,"name":"Vote","kind":"decide","role":"reader","options":["yes","no"],"release":"yes"}));
	let rust = RUST.replace(
		"pub proof fn one_order",
		"
pub proof fn tables()
    ensures phase_number(Phase::Building) == 1, in_state(1, Step(1)), !in_state(1, Step(2)),
        follows(1, 2), !follows(2, 1), declared(Step(2), 3, Role(2)), limits().0 == 3,
        command(Step(3)) == 2, human(Role(2)), owners(Role(2)), excludes(Role(2), Role(1)),
        choice(Step(4), 2), !choice(Step(4), 3), !choice(Step(4), 0),
        output(Step(1), seq![Val::Choice(1), Val::Number(0), Val::Flag(false), Val::Hidden]),
        !output(Step(1), seq![Val::Choice(1), Val::Number(9007199254740992), Val::Flag(false), Val::Hidden]),
        !output(Step(1), seq![Val::Choice(3), Val::Number(0), Val::Flag(false), Val::Hidden]),
{}
pub proof fn one_order",
	);
	let dir = source_dir(&o.to_string(), &rust);
	let (v, _) = built(build(dir.path()).unwrap());
	assert_eq!(v.examples[0].needs["color"], "red");
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn examples_refuse_orders_outside_the_outline() {
	for bad in ["Step(99), role: Role(2)", "Step(2), role: Role(1)"] {
		let artifact = changed(&RUST.replace("Step(2), role: Role(2)", bad));
		assert!(artifact.module.is_none());
		assert!(artifact.version.problems[0].text.contains("postcondition"), "{:?}", artifact.version.problems);
	}
}

#[test]
fn phase_names_are_data() {
	let o = outline::parse(&JSON.replace("Building", "}; unsafe fn f() {")).unwrap();
	let (logic, adapter) = outline::generate(&o);
	assert!(logic.contains("State1,"));
	assert!(adapter.contains("(1, Payload::Plain) => Phase::State1"));
	assert!(!logic.contains("unsafe fn") && !adapter.contains("unsafe fn"));
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn examples_check_state_and_step_limits() {
	let (v, wasm) = built(example().unwrap());
	let engine = Engine::new().unwrap();
	let module = engine.load(&wasm).unwrap();
	for (from, to, expected) in [
		(r#""to":2"#, r#""to":3"#, "from Building to Checking"),
		(r#""steps":[2]"#, r#""steps":[1]"#, "invalid turn"),
		(r#""steps":3"#, r#""steps":2"#, "step limit"),
	] {
		let o = outline::parse(&JSON.replace(from, to)).unwrap();
		let Err(BuildError::Refused(err)) = examples::examples(&o, &v.hash, &engine, &module) else {
			panic!("expected example refusal")
		};
		assert!(err.text.contains(expected), "{err:?}");
	}
}

#[test]
fn engine_host_memory_is_a_tool_fault() {
	use program_engine::Error;
	assert!(matches!(engine_error("load", Error::Memory), BuildError::Refused(_)));
	assert!(matches!(engine_error("load", Error::HostMemory), BuildError::Tool(_)));
}

#[test]
fn example_reports_the_cost_of_an_over_budget_call() {
	use guild_contract_kit::{kit::*, state::*, wire::*};
	use program_engine::{Export, Limits};
	let turn = encode_turn(&Turn {
		state: encode_state(1, rounds(0), Payload::Plain).unwrap(),
		orders: vec![Order::End { outcome: Outcome::Stopped, of: None }],
	})
	.unwrap();
	let data: String = turn.iter().map(|b| format!("\\{b:02x}")).collect();
	let wasm = wat::parse_str(format!(
		r#"(module
		(memory (export "memory") 1)
		(data (i32.const 0) "{data}")
		(func (export "input") (result i32) i32.const 1024)
		(func (export "start") (param i32) (result i64) (local i32)
			i32.const 12000000 local.set 1
			loop local.get 1 i32.const 1 i32.sub local.tee 1 br_if 0 end
			i64.const {})
		(func (export "next") (param i32) (result i64) unreachable))"#,
		(turn.len() as u64) << 32
	))
	.unwrap();
	let engine = Engine::new().unwrap();
	let module = engine.load(&wasm).unwrap();
	let input = encode_start(&Needs { values: vec![Val::Hidden] }).unwrap();
	let run = engine.call(&module, Export::Start, &input, Limits::CONTRACT).unwrap();
	assert_eq!(guild_contract_kit::FUEL_PER_CALL, 25_000_000);
	assert!(run.steps > guild_contract_kit::FUEL_PER_CALL);
	let Err(BuildError::Refused(err)) = examples::examples(&outline::parse(JSON).unwrap(), "", &engine, &module) else {
		panic!("expected example refusal")
	};
	assert!(
		err.text.contains("all_good") && err.text.contains(&run.steps.to_string()) && err.text.contains("25000000"),
		"{err:?}"
	);
	println!("{}", err.text);
}

#[test]
fn invalid_step_points_at_the_steps_table() {
	let p = outline::parse(&JSON.replace("\"role\":\"reader\"", "\"role\":\"stranger\"")).unwrap_err();
	assert_eq!((p.line, p.column), (6, 3));
}

#[test]
fn library_claims_have_the_library_sentence() {
	let p = promises("// promise start_order").unwrap();
	assert!(p[1].text.contains("first"));
	assert!(promises("// promise start_order Something else.").is_err());
}

#[test]
fn reserved_names_cannot_be_defined() {
	for name in ["certified", "human", "claim_start_order", "encode_event", "ids", "r#history", "Order"] {
		let rust = RUST.replace("fn one_order", &format!("fn {name}"));
		assert!(syntax::parse(&rust).is_err(), "{name}");
	}
}

#[test]
fn proof_without_a_postcondition_cannot_help() {
	let rust = RUST.replace("ensures r.t[0].orders@.len() == 1,", "");
	assert!(!syntax::parse(&rust).unwrap().claims.contains_key("one_order"));
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn weaker_custom_statement_does_not_certify_the_sentence() {
	let rust = RUST.replace("ensures r.t[0].orders@.len() == 1", "ensures r.t[0].orders@.len() <= 1");
	let (v, _) = built(changed(&rust));
	assert!(!v.proven && v.promises[0].proven && !v.promises[1].proven);
	assert_eq!(v.promises[1].text, "The first turn issues one order.");
}

#[test]
fn unknown_fields_point_to_the_key_at_every_depth() {
	for anchor in [
		"\"name\": \"Read",
		"\"name\":\"draft",
		"\"name\":\"writer",
		"\"steps\":3",
		"\"number\":1,\"name\":\"Write",
		"\"name\":\"result",
		"\"number\":1,\"name\":\"Building",
		"\"to\":2",
	] {
		let json = JSON
			.replace("\"role\":\"writer\"", "\"role\":\"writer\",\"gives\":[{\"name\":\"result\",\"type\":\"text\"}]");
		let (prefix, _) = json.split_once(anchor).unwrap();
		let json = json.replacen(anchor, &format!("\n    \"nevr\":[],{anchor}"), 1);
		let p = outline::parse(&json).unwrap_err();
		assert_eq!((p.file.as_str(), p.line, p.column), (source::OUTLINE, prefix.split('\n').count() as u32 + 1, 5));
		assert!(p.text.contains("nevr"));
	}
}

#[test]
fn gives_only_on_work_and_at_most_thirty() {
	use serde_json::json;
	let mut o: serde_json::Value = serde_json::from_str(JSON).unwrap();
	let outputs: Vec<_> = (1..=31).map(|i| json!({"name":format!("field{i}"),"type":"text"})).collect();
	o["steps"][0]["gives"] = json!(outputs);
	assert!(outline::parse(&o.to_string()).is_err());
	o["steps"][0]["gives"] = json!(outputs[..30]);
	outline::parse(&o.to_string()).unwrap();
	o["commands"] = json!(["test"]);
	for step in [
		json!({"kind":"review","role":"reader"}),
		json!({"kind":"decide","role":"reader","options":["yes"],"release":"yes"}),
		json!({"kind":"check","run":"test"}),
	] {
		let s = &mut o["steps"][1];
		*s = step;
		s["number"] = json!(2);
		s["name"] = json!("Step");
		outline::parse(&o.to_string()).unwrap();
		for gives in [json!([]), json!(outputs[..1])] {
			o["steps"][1]["gives"] = gives;
			assert!(outline::parse(&o.to_string()).is_err());
		}
	}
}

// These programs stop after the first draft or build. The outlines exercise
// both shapes of the shared model without implementing either workflow.
fn phases(code: bool) -> (String, String) {
	use serde_json::json;
	let mut steps = vec![];
	let mut states = vec![];
	for (name, kinds) in [
		("Planning", &["work"][..]),
		("Building", &["work"]),
		("Checking", if code { &["check", "review"][..] } else { &["review"] }),
		("Repairing", &["work"]),
		("Deciding", &["decide"]),
		("Merging", &["work"]),
		("Asking", &["decide"]),
		("Done", &[]),
		("Stopped", &[]),
	] {
		if !code && matches!(name, "Planning" | "Merging") {
			continue;
		}
		let mut here = vec![];
		for &kind in kinds {
			let n = steps.len() + 1;
			let mut step = json!({"number":n,"name":name,"kind":kind});
			if kind == "check" {
				step["run"] = json!("test");
			} else {
				step["role"] = json!("writer");
			}
			if kind == "decide" {
				step["options"] = json!(["No", "Yes"]);
				if name == "Deciding" {
					step["release"] = json!("Yes");
				}
			}
			steps.push(step);
			here.push(n);
		}
		let next = match name {
			"Planning" => json!([{"to":2},{"to":9}]),
			"Building" => json!([{"to":if code {9} else {7}}]),
			_ => json!([]),
		};
		states.push(json!({"name":name,"number":states.len()+1,"steps":here,"next":next}));
	}
	let mut o: serde_json::Value = serde_json::from_str(JSON).unwrap();
	o["commands"] = json!(["test"]);
	o["states"] = json!(states);
	o["steps"] = json!(steps);
	o["roles"][0]["person"] = json!(true);
	let mut rust = include_str!("../../../contracts/builder/tests/phases/contract.rs").to_string();
	if code {
		rust = rust
			.replace("Phase::Building", "Phase::Planning")
			.replace(
				"return Turn { state: State { phase: Phase::Planning",
				"return Turn { state: State { phase: Phase::Building",
			)
			.replace("if false", "if true");
	}
	(o.to_string(), rust)
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn both_phase_sets_prove_the_library_start_order() {
	for code in [false, true] {
		let (outline, rust) = phases(code);
		let dir = source_dir(&outline, &rust);
		let (v, _) = built(build(dir.path()).unwrap());
		assert_eq!(v.outline.states.len(), if code { 9 } else { 7 });
		assert!(v.proven && v.promises[0].proven);
		assert_eq!(v.promises[0].id, "outline");
		if code {
			assert_eq!(v.promises[1].text, sentence("start_order").unwrap());
		} else {
			assert!(v.promises[1].text.contains("the first result exactly once"));
		}
		assert_eq!(v.examples[0].graph.nodes.len(), if code { 4 } else { 3 });
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn empty_lemma_leaves_the_library_promise_unproven() {
	let (outline, rust) = phases(false);
	let rust = rust.replace("ensures claim_start_order(model(), ids(), r, i),", "");
	let dir = source_dir(&outline, &rust);
	let (v, _) = built(build(dir.path()).unwrap());
	assert!(!v.proven && v.promises[0].proven && !v.promises[1].proven);
	assert_eq!(serde_json::json!(v.promises[1])["reason"], "no_proof");
}

fn weakened_start_order() -> Source {
	let (outline, rust) = phases(false);
	let rust = rust
		.replacen("&&& a.len() == 1", "&&& a.len() <= 1", 1)
		.replacen("let a = t.orders@;", "if stopped_turn(t) { true } else { let a = t.orders@;", 1)
		.replacen("after@.len() == 0", "a.len() == 1 && after@.len() == 0 }", 1)
		.replace("ensures claim_start_order(model(), ids(), r, i),", "ensures r.t[0].orders@.len() <= 1,");
	Source { outline, rust }
}

fn assert_failed_start_order(v: &ContractVersion, line: u32) {
	assert_eq!(v.state, VersionState::Refused);
	assert!(!v.proven && !v.promises[0].proven);
	let p = &v.problems[0];
	assert_eq!((p.file.as_str(), p.line, p.column), (PROGRAM, line, 1), "{p:?}");
	assert!(p.text.contains("start_order"), "{p:?}");
	assert!(p.text.contains("postcondition"), "{p:?}");
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn a_weaker_model_and_lemma_do_not_prove_the_library_claim() {
	let source = weakened_start_order();
	let dir = source_dir(&source.outline, &source.rust);
	assert_failed_start_order(&build(dir.path()).unwrap().version, 7);
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn failed_promise_after_a_byte_order_mark() {
	let mut source = weakened_start_order();
	source.rust = source.rust.replace("// promise start_order", "/*\n// promise start_order\n*/");
	source.rust.insert_str(0, "\u{feff}// promise start_order\n");
	let dir = source_dir(&source.outline, &source.rust);
	let v = build(dir.path()).unwrap().version;
	assert_eq!(v.source.as_ref(), Some(&source));
	assert_eq!(v.hash, source_hash(&source));
	source.rust.remove(0);
	assert_ne!(v.hash, source_hash(&source));
	assert_failed_start_order(&v, 1);
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn failed_promise_with_a_trailing_no_break_space() {
	let mut source = weakened_start_order();
	source.rust = source.rust.replace("// promise start_order", "// promise start_order\u{a0}");
	let dir = source_dir(&source.outline, &source.rust);
	assert_failed_start_order(&build(dir.path()).unwrap().version, 7);
}

#[test]
fn narrow_types_proof_options_and_blocks() {
	for (from, to, expected) in [
		("let mut orders =", "let x: f64 = 1; let mut orders =", (28, 12)),
		("let mut orders =", "let x: String = 1; let mut orders =", (28, 12)),
		("let mut orders =", "let x: Box<u32> = 1; let mut orders =", (28, 12)),
		("let mut orders =", "'block: {}; let mut orders =", (28, 5)),
		("== 1,\n{}", "== 1,\n{ assert(true) by(bit_vector); }", (21, 3)),
		("== 1,\n{}", "== 1,\n{ assert(true) by(anything); }", (21, 3)),
		("ensures initial(n, out)", "ensures initial(n, out) no_unwind", (25, 5)),
		("ensures initial(n, out)", "ensures initial(n, out) opens_invariants none", (25, 5)),
		("ensures initial(n, out)", "ensures initial(n, out) returns out", (25, 5)),
		("use crate::kit", "pub use crate::kit", (3, 5)),
		("use vstd", "use ::vstd", (2, 1)),
		("pub fn start", "pub(crate) fn start", (27, 1)),
		(
			"pub fn start",
			"#[cfg_attr(verus_only, verus_verify(dual_spec(a)))]\n#[cfg_attr(verus_only, verus_verify(dual_spec(b)))]\npub fn start",
			(28, 1),
		),
	] {
		let rust = RUST.replacen(from, to, 1);
		assert_ne!(rust, RUST);
		let p = syntax_problem(&rust);
		assert_eq!(p.file, PROGRAM);
		assert_eq!((p.line, p.column), expected, "{to} {p:?}");
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn supplier_invoice_proves_all_ten_promises_with_the_text_program() {
	let dir = source_dir(
		include_str!("../../../contracts/examples/supplier-invoice/outline.json"),
		include_str!("../../../contracts/built-in/write-a-text/contract.rs"),
	);
	let (v, _) = built(build(dir.path()).unwrap());
	assert!(v.proven && v.promises.len() == 10);
	for p in v.promises {
		assert!(p.proven && serde_json::json!(p).get("reason").is_none());
		for word in ["draft", "writer", "reader"] {
			assert!(!p.text.to_lowercase().contains(word), "{p:?}");
		}
	}
}

#[test]
fn planning_without_merging_describes_the_three_library_rules() {
	let (json, _) = phases(true);
	let o = outline::parse(&json.replace("Merging", "Finishing")).unwrap();
	let mut claims = promises("// promise start_order\n// promise frontier\n// promise progress").unwrap();
	outline::ids(&o, &mut claims).unwrap();
	let sentences = claims[1..].iter().map(|p| p.text.as_str()).collect::<Vec<_>>();
	assert_eq!(
		sentences,
		[
			"The run orders a plan exactly once, alone on the first turn. It orders the first result if and only if the plan succeeds, alone on the next turn and based solely on that plan.",
			"Until the run ends, a step awaits an answer. Afterward nothing is open and no new step starts.",
			"Each answer brings the run closer to its end. There are at most 19 answers and 20 orders, including the final order.",
		]
	);
}

#[test]
fn workflows_without_a_merge_use_neutral_sentences_and_keep_the_release_label() {
	let (json, _) = phases(false);
	let mut text = outline::parse(&json).unwrap();
	let mut claims =
		promises("// promise start_order\n// promise person_said_yes\n// promise note My own words.").unwrap();
	outline::ids(&text, &mut claims).unwrap();
	assert_eq!(claims[0].text, sentence("outline").unwrap());
	assert_eq!(claims[1].text, "The run asks for the first result exactly once, at the start.");
	assert!(claims[2].text.contains("“Yes”") && claims[2].text.contains("result"));
	assert_eq!(claims[3].text, "My own words.");

	let mut check = text.steps[0].clone();
	check.kind = guild_contract::contracts::StepKind::Check;
	check.role = None;
	check.run = Some("test".into());
	check.number = text.steps.len() as u32 + 1;
	text.steps.push(check);
	let mut ordinary = promises("// promise start_order").unwrap();
	outline::ids(&text, &mut ordinary).unwrap();
	assert_eq!(ordinary[1].text, claims[1].text);
}

#[test]
fn release_is_a_label_from_this_decision() {
	use serde_json::json;
	let (json, _) = phases(false);
	let mut o: serde_json::Value = serde_json::from_str(&json).unwrap();
	let vote = 3;
	assert_eq!(o["steps"][vote]["kind"], "decide");
	for value in [json!("yes"), json!("Unknown"), json!(null)] {
		o["steps"][vote]["release"] = value;
		assert!(outline::parse(&o.to_string()).is_err());
	}
	o["steps"][vote].as_object_mut().unwrap().remove("release");
	let stopped = outline::parse(&o.to_string()).unwrap();
	let mut yes = promises("// promise person_said_yes").unwrap();
	assert!(outline::ids(&stopped, &mut yes).unwrap_err().text.contains("release"));
	assert!(outline::ids(&stopped, &mut []).unwrap().contains("yes: 0"));
	o["steps"][vote]["release"] = json!("Yes");
	o["steps"][0]["release"] = json!("Yes");
	assert!(outline::parse(&o.to_string()).is_err());
	let text = outline::parse(&json).unwrap();
	let mut promises = promises("// promise person_said_yes\n// promise test_before_merge").unwrap();
	assert!(outline::ids(&text, &mut promises).is_err());
	promises.pop();
	let ids = outline::ids(&text, &mut promises).unwrap();
	assert!(ids.contains("yes: 2"));
	assert!(promises[1].text.contains("“Yes”"));
}

#[test]
fn logic_hash_covers_only_the_ordered_prover_files() {
	let hash = |wrapper: &str, author: &str, adapter: &str| {
		tools::identity(&[("kit.rs", "// é\n"), ("outline.rs", wrapper), (PROGRAM, author)], adapter).logic_sha256
	};
	let base = hash("fn check() {}", "fn start() {}", "adapter");
	assert_ne!(base, hash("fn check() {}", "fn start() { }", "adapter"));
	assert_ne!(base, hash("fn check() { }", "fn start() {}", "adapter"));
	assert_eq!(base, hash("fn check() {}", "fn start() {}", "changed"));
	assert_eq!(base, "70413ff021f7915e66176aac5ed96750552e0c235f9224411dbef5534c92e09f");
}

#[test]
fn proof_identity_changes_with_a_generated_predicate() {
	let o = outline::parse(JSON).unwrap();
	let (model, adapter) = outline::generate(&o);
	let hash = |logic: &str, wire: &str, adapter: &str| {
		tools::identity(&[("wire.rs", wire), ("outline.rs", logic), (PROGRAM, RUST)], adapter).library
	};
	let base = hash(&model, WIRE, &adapter);
	let changed = model.replace("r.0 == 2 && t.0 == 1", "r.0 == 2 && t.0 == 2");
	assert_ne!(base, hash(&changed, WIRE, &adapter));
	assert_ne!(base, hash(&model, "", &adapter));
	assert_ne!(base, hash(&model, WIRE, ""));
	assert!(base.len() < 100);
}

#[test]
#[ignore = "requires the pinned Verus release"]
fn the_kit_checks_concrete_histories() {
	let dir = tempfile::tempdir().unwrap();
	let root = dir.path();
	let kit_root = include_str!("../../guild-contract-kit/src/lib.rs");
	fs::write(root.join("lib.rs"), format!("{kit_root}\npub mod claims;\n")).unwrap();
	for (file, text) in [
		("kit.rs", KIT),
		("state.rs", STATE),
		("trace.rs", TRACE),
		("wire.rs", WIRE),
		("validate.rs", VALIDATE),
		("reviewed.rs", REVIEWED),
		("claims.rs", include_str!("../../guild-contract-kit/tests/proofs/claims.rs")),
	] {
		fs::write(root.join(file), text).unwrap();
	}
	tools::Tools::installed().unwrap().prove(root, &syntax::Functions::default(), None).unwrap();
}

#[test]
fn a_reviewer_needs_a_separate_role() {
	let json = JSON.replace(r#""never":["writer"]"#, r#""never":["writer","reader"]"#);
	let err = outline::parse(&json).unwrap_err();
	assert!(err.text.contains("role of its own") && err.line == 4);
}

#[test]
fn escalation_without_release_and_unbound_work() {
	let (text, _) = phases(true);
	let mut o: serde_json::Value = serde_json::from_str(&text).unwrap();
	assert!(o["steps"][7].get("release").is_none());
	let parsed = outline::parse(&o.to_string()).unwrap();
	assert!(outline::ids(&parsed, &mut promises("// promise on_red").unwrap()).is_ok());
	o["steps"]
		.as_array_mut()
		.unwrap()
		.push(serde_json::json!({"number":9,"name":"Merge","kind":"work","role":"writer"}));
	o["states"].as_array_mut().unwrap().push(serde_json::json!({"number":10,"name":"Shipping","steps":[9],"next":[]}));
	let parsed = outline::parse(&o.to_string()).unwrap();
	for id in [
		"fresh_gate",
		"repairs",
		"on_red",
		"test_before_merge",
		"independent_reviews",
		"person_said_yes",
		"right_result",
	] {
		let err = outline::ids(&parsed, &mut promises(&format!("// promise {id}")).unwrap()).unwrap_err();
		assert!(err.text.contains("step 9 (Merge)"), "{err:?}");
	}
	for id in ["outline", "start_order", "frontier", "progress"] {
		outline::ids(&parsed, &mut promises(&format!("// promise {id}")).unwrap()).unwrap();
	}
}

#[test]
fn outline_is_first_even_when_omitted() {
	for text in ["", "// promise progress", "// promise progress\n// promise outline"] {
		let p = promises(text).unwrap();
		assert_eq!(p[0].id, "outline");
		assert_eq!(p.iter().filter(|v| v.id == "outline").count(), 1);
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn false_flag_cannot_issue_a_repair_in_building() {
	let json = JSON.replace(r#""type":"text""#, r#""type":"yes_no""#).replace(
		r#""role":"reader"}"#,
		r#""role":"reader"},{"number":3,"name":"Repair","kind":"work","role":"writer"}"#,
	);
	let rust = RUST.replace("step: Step(1), role: Role(1)", "step: if n.values.len() == 1 { if let Val::Flag(false) = n.values[0] { Step(3) } else { Step(1) } } else { Step(1) }, role: Role(1)");
	let rust = rust.replace("step == Step(1)", "(step == Step(1) || step == Step(3))");
	let permitted = json.replace(r#""steps":[1]"#, r#""steps":[1,3]"#);
	built(build(source_dir(&permitted, &rust).path()).unwrap());
	let dir = source_dir(&json, &rust);
	let v = build(dir.path()).unwrap().version;
	assert_eq!(v.state, VersionState::Refused);
	assert!(v.problems[0].text.contains("postcondition"), "{:?}", v.problems);
}

#[test]
fn only_counted_reviewers_have_to_be_independent() {
	assert!(
		sentence("independent_reviews")
			.unwrap()
			.contains("No reviewer whose approval counts made or repaired an earlier version.")
	);
}

fn replay_guide(version: &ContractVersion, wasm: &[u8]) {
	use base64::{Engine as _, engine::general_purpose::STANDARD};
	use guild_contract_kit::{kit::*, wire::*};
	use program_engine::Export;
	let guide = include_str!("../../../spec/contracts.md");
	let example = guide.split("```json\n").nth(1).unwrap().split("```").next().unwrap();
	let entries: Vec<serde_json::Value> = serde_json::from_str(example).unwrap();
	let engine = Engine::new().unwrap();
	let module = engine.load(wasm).unwrap();
	let start = &entries[0]["body"];
	assert_eq!(entries[0]["contract"], version.hash);
	assert_eq!(start["format"], FORMAT_VERSION);
	assert_eq!(start["module_sha256"], digest(wasm));
	assert_eq!(start["engine"], serde_json::to_value(engine.identity()).unwrap());
	assert_eq!(start["limits"], serde_json::to_value(examples::CALL_LIMITS).unwrap());
	let bytes = |i: usize, name: &str| STANDARD.decode(entries[i]["body"][name].as_str().unwrap()).unwrap();
	let mut input = bytes(0, "needs");
	let needs = decode_start(&input).unwrap();
	assert_eq!(needs.values, [Val::Hidden]);
	let mut export = Export::Start;
	for i in [1, 3, 5] {
		let run = engine.call(&module, export, &input, examples::CALL_LIMITS).unwrap();
		let state = bytes(i, "state");
		let orders = bytes(i, "orders");
		assert_eq!(run.value, [state.as_slice(), &orders[8..]].concat());
		assert_eq!(entries[i]["body"]["fuel"], run.steps);
		let turn = decode_turn(&run.value).unwrap();
		assert_eq!(decode_state_frame(&state).unwrap(), turn.state);
		assert_eq!(decode_orders(&orders).unwrap(), turn.orders);
		if i == 5 {
			assert_eq!(turn.orders, [Order::End { outcome: Outcome::Done, of: Some(OrderNo(1)) }]);
			assert_eq!(entries[i + 1]["body"]["result_of"], 1);
		} else {
			let event = decode_event(&bytes(i + 1, "event")).unwrap();
			assert_eq!(event.order.0, entries[i + 1]["body"]["order"]);
			input = encode_next(&needs, &turn.state, &event).unwrap();
			export = Export::Next;
		}
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn false_inputs_exercise_unlisted_transitions_without_storing_a_graph() {
	let permitted = JSON.replace(r#""type":"text""#, r#""type":"yes_no""#);
	let json = permitted.replace(r#""next":[{"to":2},{"to":4}]"#, r#""next":[{"to":2}]"#);
	let rust = RUST.replace("&& response(s, e, t)", "&& (stopped_turn(t) || response(s, e, t))").replace(
		"    let phase = match",
		r#"    if n.values.len() > 0 {
        if let Val::Flag(false) = n.values[0] {
            orders.push(Order::End { outcome: Outcome::Stopped, of: None });
            return Turn { state: State { phase: Phase::Stopped, rounds: s.rounds }, orders };
        }
    }
    let phase = match"#,
	);
	let v = build(source_dir(&json, &rust).path()).unwrap().version;
	assert_eq!(v.state, VersionState::Refused);
	assert!(v.problems[0].text.contains("postcondition"), "{:?}", v.problems);
	let (v, wasm) = built(build(source_dir(&permitted, &rust).path()).unwrap());
	// Bypass the proof to exercise the example host's own transition check.
	let engine = Engine::new().unwrap();
	let module = engine.load(&wasm).unwrap();
	let Err(BuildError::Refused(err)) = examples::examples(&outline::parse(&json).unwrap(), &v.hash, &engine, &module)
	else {
		panic!("expected example refusal")
	};
	assert!(err.text.contains("draft false") && err.text.contains("changed state"), "{err:?}");
	assert_eq!(v.examples.len(), 2);
	assert!(v.examples.iter().all(|e| e.needs["draft"] == true));
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn a_missing_outline_lemma_still_generates_a_proof_obligation() {
	let rust = RUST.split("pub proof fn outline(").next().unwrap().to_owned() + "}\n";
	let rust = rust.replace("&& draft(t)", "");
	let v = changed(&rust).version;
	assert_eq!(v.state, VersionState::Refused);
	assert_eq!(v.promises[0].id, "outline");
	assert!(!v.promises[0].proven);
	assert_eq!(v.problems[0].file, source::OUTLINE);
	assert!(v.problems[0].text.contains("outline"));
	assert!(v.problems[0].text.contains("postcondition"));
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn escalation_answers_stop_and_cannot_release() {
	use serde_json::json;
	let (text, source) = phases(false);
	let mut o: serde_json::Value = serde_json::from_str(&text).unwrap();
	o["roles"][0]["person"] = json!(true);
	o["states"][0]["next"] = json!([{"to":5},{"to":7}]);
	o["states"][4]["next"] = json!([{"to":7}]);
	let rust = source
		.replace("// promise start_order", "// promise on_red")
		.replace(
			"    } else {\n        stopped_turn(t)",
			r#"    } else if s.phase is Building && e.what is Worked {
        t.state.phase is Asking && a[0] == question(ids().ask, e.order)
    } else {
        stopped_turn(t)"#,
		)
		.replace(
			"    orders.push(Order::End",
			r#"    if let Phase::Building = s.phase {
        if let What::Worked { .. } = e.what {
            orders.push(Order::Decide { step: Step(5), role: Role(1), of: e.order });
            return Turn { state: State { phase: Phase::Asking, rounds: s.rounds }, orders };
        }
    }
    orders.push(Order::End"#,
		)
		.replace(
			"    ensures claim_outline(model(), ids(), r, i),",
			"    ensures claim_outline(model(), ids(), r, i), claim_on_red(model(), ids(), r, i),",
		)
		.replace(
			"pub proof fn start_order",
			r#"pub proof fn on_red(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_on_red(model(), ids(), r, i),
{ outline(r, i); }

pub proof fn start_order"#,
		);
	let (v, _) = built(build(source_dir(&o.to_string(), &rust).path()).unwrap());
	assert!(v.proven && v.promises[1].id == "on_red");
	let nodes = &v.examples[0].graph.nodes;
	assert_eq!(nodes[2].kind, NodeKind::Decide);
	assert_eq!(nodes[3].name, "Stopped");
	let bad = rust
		.replace("        stopped_turn(t)", "        t.state.phase is Stopped && a[0] is End")
		.replace("Outcome::Stopped, of: None", "Outcome::Done, of: Some(OrderNo(1))");
	let v = build(source_dir(&o.to_string(), &bad).path()).unwrap().version;
	assert_eq!(v.state, VersionState::Refused);
	assert!(
		!v.proven && v.problems[0].text.contains("on_red") && v.problems[0].text.contains("without release"),
		"{:?}",
		v.problems
	);
}

fn replay_failed_draft(v: &ContractVersion, wasm: &[u8]) {
	use guild_contract_kit::{kit::*, state::decode_state, wire::*};
	use program_engine::Export;
	let engine = Engine::new().unwrap();
	let module = engine.load(wasm).unwrap();
	let needs = Needs { values: vec![Val::Hidden] };
	let call = |export, bytes: Vec<u8>| {
		decode_turn(&engine.call(&module, export, &bytes, examples::CALL_LIMITS).unwrap().value).unwrap()
	};
	let start = call(Export::Start, encode_start(&needs).unwrap());
	let e = Event { order: OrderNo(1), issued: 1, what: What::Failed };
	let end = call(Export::Next, encode_next(&needs, &start.state, &e).unwrap());
	let from = decode_state(&start.state).unwrap().0;
	let to = decode_state(&end.state).unwrap().0;
	assert_eq!(end.orders, [Order::End { outcome: Outcome::Stopped, of: None }]);
	assert!(v.outline.states[from as usize - 1].next.iter().any(|edge| edge.to == to));
}
