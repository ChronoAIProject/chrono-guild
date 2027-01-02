use std::{collections::BTreeSet, fs, path::Path, process::Command};

fn builder() -> Command {
	Command::new(env!("CARGO_BIN_EXE_contract-builder"))
}

#[test]
fn existing_destination_precedes_build_and_tool_failure_leaves_no_record() {
	let temp = tempfile::tempdir().unwrap();
	let out = temp.path().join("out");
	let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/builder/tests/small");
	let mut command = builder();
	command.arg(&source).arg(&out).env("VERUS", temp.path().join("missing"));
	let result = command.output().unwrap();
	assert!(!result.status.success());
	let stderr = String::from_utf8(result.stderr).unwrap();
	assert!(stderr.contains("install Verus") || stderr.contains("install Rust"), "{stderr}");
	assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
	fs::write(out.join("version.json"), "prior").unwrap();
	let retry = command.output().unwrap();
	assert!(!retry.status.success());
	assert!(String::from_utf8(retry.stderr).unwrap().contains("AlreadyExists"));
	assert_eq!(fs::read_to_string(out.join("version.json")).unwrap(), "prior");
}

#[test]
fn refusal_publishes_just_the_problem_record() {
	let temp = tempfile::tempdir().unwrap();
	let out = temp.path().join("out");
	let source = temp.path().join("empty");
	fs::create_dir(&source).unwrap();
	let result = builder().arg(&source).arg(&out).output().unwrap();
	assert!(!result.status.success());
	let v: serde_json::Value = serde_json::from_slice(&fs::read(out.join("version.json")).unwrap()).unwrap();
	assert_eq!(v["state"], "refused");
	assert_eq!(v["proven"], false);
	assert_eq!(v["problems"][0]["file"], "outline.json");
	assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn success_publishes_the_module_and_its_record() {
	let temp = tempfile::tempdir().unwrap();
	let out = temp.path().join("out");
	let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/builder/tests/small");
	assert!(builder().arg(source).arg(&out).status().unwrap().success());
	let v: serde_json::Value = serde_json::from_slice(&fs::read(out.join("version.json")).unwrap()).unwrap();
	assert_eq!(v["state"], "built");
	let bytes = fs::read(out.join("contract.wasm")).unwrap();
	use sha2::{Digest, Sha256};
	assert_eq!(v["build"]["module_sha256"], hex::encode(Sha256::digest(bytes)));
	assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
}

#[test]
fn diagnostics_keep_excerpts_on_one_line() {
	let temp = tempfile::tempdir().unwrap();
	let source = temp.path().join("source");
	fs::create_dir(&source).unwrap();
	let key = format!("x\n::error::\u{1b}[31m##[warning]{}", "é".repeat(100));
	fs::write(source.join("outline.json"), serde_json::json!({key:null}).to_string()).unwrap();
	fs::write(source.join("contract.rs"), "").unwrap();
	let out = temp.path().join("out");
	let result = builder().arg(&source).arg(&out).output().unwrap();
	assert!(!result.status.success());
	let stderr = String::from_utf8(result.stderr).unwrap();
	assert_eq!(stderr.lines().count(), 2);
	let v: serde_json::Value = serde_json::from_slice(&fs::read(out.join("version.json")).unwrap()).unwrap();
	let text = v["problems"][0]["text"].as_str().unwrap();
	assert!(stderr.contains(text) && text.contains(r"x\n") && text.contains(r"\u{1b}"));
	assert!(!text.contains("##[") && !text.contains('\n'));
	assert!(text.strip_prefix("unknown field ").unwrap().chars().count() <= 80);
}

#[cfg(unix)]
#[path = "../../../scripts/test_script.rs"]
mod test_script;

fn private_lemmas(scheduled: &str) -> BTreeSet<String> {
	use verus_syn::{File, FnMode, Item, Visibility};

	let mut names = BTreeSet::new();
	for item in verus_syn::parse_file(scheduled).unwrap().items {
		let Item::Macro(block) = item else { continue };
		if !block.mac.path.is_ident("verus") {
			continue;
		}
		for item in block.mac.parse_body::<File>().unwrap().items {
			let Item::Fn(f) = item else { panic!("expected a function in verus!") };
			let private_proof = matches!(f.sig.mode, FnMode::Proof(_)) && matches!(f.vis, Visibility::Inherited);
			let markers = f
				.attrs
				.iter()
				.filter(|a| a.path().segments.iter().map(|s| &s.ident).eq(["verifier", "spinoff_prover"]))
				.count();
			let name = f.sig.ident;
			assert_eq!(markers, usize::from(private_proof), "wrong number of solver markers on {name}");
			if private_proof {
				assert!(names.insert(name.to_string()), "duplicate private lemma {name}");
			}
		}
	}
	names
}

fn check_lemma_costs(workflow: &str, scheduled: &str, functions: &[serde_json::Value]) -> Vec<String> {
	const LIMIT: u64 = 30_000_000;
	let mut failures = vec![];
	let lemmas = private_lemmas(scheduled);
	assert!(!lemmas.is_empty(), "no private lemmas in {workflow}");
	for name in lemmas {
		let path = format!("contract::{name}");
		let cost = functions.iter().find(|f| f["def-path"] == path).and_then(|f| f["rlimit"].as_u64());
		let Some(cost) = cost else {
			failures.push(format!("missing proof cost for {workflow}::{name}"));
			continue;
		};
		let row = format!("{workflow}::{name} {cost}");
		println!("{row}");
		if cost > LIMIT * 2 / 3 {
			failures.push(format!("{row} exceeds two thirds of the resource limit"));
		}
	}
	failures
}

#[test]
fn a_comment_in_a_proof_declaration_cannot_hide_its_cost() {
	let source = "verus! {
		#[verifier::spinoff_prover] proof fn prefix() {}
		#[verifier::spinoff_prover] proof /* prefix */ fn dependencies_ready() {}
	}";
	let mut functions = [
		serde_json::json!({"def-path": "contract::prefix", "rlimit": 100}),
		serde_json::json!({"def-path": "contract::dependencies_ready", "rlimit": 20_000_000}),
	];
	assert!(check_lemma_costs("confirm", source, &functions).is_empty());
	functions[1]["rlimit"] = 20_000_001.into();
	assert!(!check_lemma_costs("confirm", source, &functions).is_empty());
	assert!(!check_lemma_costs("confirm", source, &functions[..1]).is_empty());
}

#[test]
#[should_panic(expected = "duplicate private lemma prefix")]
fn private_lemma_names_must_be_unique() {
	let proof = "#[verifier::spinoff_prover] proof fn prefix() {}";
	private_lemmas(&format!("verus! {{ {proof} {proof} }}"));
}

#[test]
#[should_panic(expected = "wrong number of solver markers on prefix")]
fn each_private_lemma_needs_its_own_marker() {
	private_lemmas("verus! { proof fn prefix() {} }");
}

#[cfg(unix)]
#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn private_lemma_costs() {
	let temp = tempfile::tempdir().unwrap();
	let shim = temp.path().join("verifier");
	test_script::write(
		&shim,
		r#"set -eu
if [ ! -f contract.rs ]; then exec "$PROVER" "$@"; fi
cp contract.rs "$REPORT/contract.rs"
"$PROVER" --time-expanded "$@" > "$REPORT/costs.json"
cat "$REPORT/costs.json""#,
		0o700,
	)
	.unwrap();
	let contracts = Path::new("../../contracts");
	let mut workflows: Vec<_> = fs::read_dir(contracts.join("built-in")).unwrap().map(|e| e.unwrap().path()).collect();
	workflows.sort();
	workflows.extend(["reviewed-basic", "confirm"].map(|name| contracts.join("builder/tests").join(name)));
	let mut failures = vec![];
	for workflow in workflows {
		let dir = tempfile::tempdir().unwrap();
		let source = dir.path().join("source");
		fs::create_dir(&source).unwrap();
		for file in ["outline.json", "contract.rs"] {
			fs::copy(workflow.join(file), source.join(file)).unwrap();
		}
		let status = builder()
			.arg(source)
			.arg(dir.path().join("out"))
			.env("PROVER", std::env::var_os("VERUS").unwrap_or_else(|| "verus".into()))
			.env("VERUS", &shim)
			.env("REPORT", dir.path())
			.status()
			.unwrap();
		assert!(status.success(), "{}", workflow.display());
		let report: serde_json::Value =
			serde_json::from_slice(&fs::read(dir.path().join("costs.json")).unwrap()).unwrap();
		let modules = report["times-ms"]["smt"]["smt-run-module-times"].as_array().unwrap();
		let contract = modules.iter().find(|m| m["module"] == "contract").unwrap();
		let functions = contract["function-breakdown"].as_array().unwrap();
		let scheduled = fs::read_to_string(dir.path().join("contract.rs")).unwrap();
		failures.extend(check_lemma_costs(&workflow.file_name().unwrap().to_string_lossy(), &scheduled, functions));
	}
	assert!(failures.is_empty(), "private lemma cost checks failed: {failures:?}");
}

#[cfg(unix)]
fn fail_proof(file: &str, change: &str) -> String {
	let temp = tempfile::tempdir().unwrap();
	let shim = temp.path().join("verifier");
	test_script::write(
		&shim,
		&format!(
			r#"
if [ -f contract.rs ]; then
    sed '{change}' {file} > changed
    mv changed {file}
fi
exec "$PROVER" "$@""#
		),
		0o700,
	)
	.unwrap();
	let source = temp.path().join("source");
	fs::create_dir(&source).unwrap();
	let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/builder/tests/small");
	fs::copy(example.join("outline.json"), source.join("outline.json")).unwrap();
	let rust = fs::read_to_string(example.join("contract.rs")).unwrap();
	fs::write(source.join("contract.rs"), format!("// promise outline\n{rust}")).unwrap();
	let result = builder()
		.arg(source)
		.arg(temp.path().join("out"))
		.env("PROVER", std::env::var_os("VERUS").unwrap_or_else(|| "verus".into()))
		.env("VERUS", shim)
		.output()
		.unwrap();
	let stderr = String::from_utf8(result.stderr).unwrap();
	assert!(!result.status.success() && stderr.contains("missing_step"), "{stderr}");
	stderr
}

#[cfg(unix)]
#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn a_failed_generated_table_points_to_its_outline_row() {
	let stderr = fail_proof("outline.rs", "s/s.0 == 2 && kind/s.0 == missing_step \\&\\& kind/");
	assert!(stderr.contains("outline.json:8:") && !stderr.contains("outline.rs"), "{stderr}");
}

#[cfg(unix)]
#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn a_failed_library_rule_points_to_the_promise() {
	let stderr = fail_proof("trace.rs", "/fn claim_outline(/s/-> bool/-> missing_step/");
	assert!(
		stderr.contains("contract.rs:1:1") && stderr.contains("outline") && !stderr.contains("trace.rs"),
		"{stderr}"
	);
}
