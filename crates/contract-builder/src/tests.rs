use std::path::PathBuf;

use guild_contract::contracts::{ExampleKind, NodeKind, NodeOutcome};
use tempfile::TempDir;
use wasmparser::{Operator, Parser, Payload};

use super::*;

const CONTRACTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts");
fn example() -> Result<Artifact> {
	build_with(&Path::new(CONTRACTS).join("builder/tests/small"), &library())
}

const JSON: &str = include_str!("../../../contracts/builder/tests/small/outline.json");
const RUST: &str = include_str!("../../../contracts/builder/tests/small/contract.rs");

fn library() -> PathBuf {
	Path::new(CONTRACTS).join("builder/tests/library")
}

fn source_dir(outline: &str, rust: &str) -> TempDir {
	let dir = tempfile::tempdir().unwrap();
	fs::write(dir.path().join(source::OUTLINE), outline).unwrap();
	fs::write(dir.path().join(PROGRAM), rust).unwrap();
	dir
}

fn rejected(dir: &TempDir, expected: (&str, u32, u32)) {
	let problem = build(dir.path(), &library()).err().unwrap().remove(0);
	assert_eq!((problem.file.as_str(), problem.line, problem.column), expected);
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
	rejected(&source_dir(&" ".repeat(32769), RUST), (source::OUTLINE, 1, 32769));
}

#[test]
fn pair_one_byte_over() {
	let dir = source_dir(&" ".repeat(32768), &"é".repeat(32768));
	assert!(source::pair(dir.path()).is_ok());
	fs::write(dir.path().join(PROGRAM), format!("{}x", "é".repeat(32768))).unwrap();
	rejected(&dir, (PROGRAM, 1, 32769));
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
	let artifact = build_with(dir.path(), &dir.path().join("absent")).unwrap();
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

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn same_source_same_module_and_two_real_runs() {
	let (v, wasm) = built(example().unwrap());
	assert_eq!(v.hash, "ba9a3a06296883e90d53dd6aa003164899a76057c0f1f7f92b23c59e29f4bd79");
	inspect(&wasm);
	let (again, bytes) = built(example().unwrap());
	assert_eq!(wasm, bytes);
	assert_eq!(v.examples, again.examples);
	assert!(v.proven && v.promises[0].proven);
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
	build_with(dir.path(), &library()).unwrap()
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
	assert_eq!(v.problems[0].file, "outline.rs");
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn only_a_matching_checked_proof_counts() {
	let (v, _) = built(changed(&format!("// promise absent A second claim\n{RUST}")));
	assert!(!v.proven && !v.promises[0].proven && v.promises[1].proven);
	let (v, _) = built(changed(&RUST.replace("// promise ", "// ")));
	assert!(!v.proven && v.promises.is_empty());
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
	let (_, wasm) = built(build_with(dir.path(), &library()).unwrap());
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
	steps.push(json!({"number":4,"name":"Vote","kind":"decide","role":"reader","options":["yes","no"]}));
	let rust = RUST.replace(
		"pub proof fn one_order",
		"
pub proof fn tables()
    ensures phase_number(Phase::Building) == 1, in_state(1, Step(1)), !in_state(1, Step(2)),
        follows(1, 2), !follows(2, 1), declared(Step(2), 3, Role(2)), limits().0 == 3,
        command(Step(3)) == 2, human(Role(2)), owners(Role(2)), excludes(Role(2), Role(1)),
        choice(Step(4), 2), !choice(Step(4), 3), !choice(Step(4), 0),
        output(Step(1), seq![Val::Choice(1), Val::Number(0), Val::Flag(false), Val::Hidden]),
        !output(Step(1), seq![Val::Choice(3), Val::Number(0), Val::Flag(false), Val::Hidden]),
{}
pub proof fn one_order",
	);
	let dir = source_dir(&o.to_string(), &rust);
	let (v, _) = built(build_with(dir.path(), &library()).unwrap());
	assert_eq!(v.examples[0].needs["color"], "red");
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn examples_refuse_orders_outside_the_outline() {
	for bad in ["Step(99), role: Role(2)", "Step(2), role: Role(1)"] {
		let artifact = changed(&RUST.replace("Step(2), role: Role(2)", bad));
		assert!(artifact.module.is_none());
		assert!(artifact.version.problems[0].text.contains("invalid turn"), "{:?}", artifact.version.problems);
	}
}

#[test]
fn phase_names_are_data() {
	let o = outline::parse(&JSON.replace("Building", "}; unsafe fn f() {")).unwrap();
	let (logic, adapter) = outline::generate(&o);
	assert!(logic.contains("State1,"));
	assert!(adapter.contains("1 => Phase::State1"));
	assert!(!logic.contains("unsafe fn") && !adapter.contains("unsafe fn"));
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn examples_check_state_and_step_limits() {
	for (from, to, expected) in [
		("\"to\":2", "\"to\":3", "changed state"),
		("\"steps\":[2]", "\"steps\":[1]", "invalid turn"),
		("\"steps\":3", "\"steps\":2", "step limit"),
	] {
		let dir = source_dir(&JSON.replace(from, to), RUST);
		let artifact = build_with(dir.path(), &library()).unwrap();
		assert!(artifact.module.is_none());
		assert!(artifact.version.problems[0].text.contains(expected), "{:?}", artifact.version.problems);
	}
}

#[test]
fn invalid_step_points_at_the_steps_table() {
	let p = outline::parse(&JSON.replace("\"role\":\"reader\"", "\"role\":\"stranger\"")).unwrap_err();
	assert_eq!((p.line, p.column), (6, 3));
}
