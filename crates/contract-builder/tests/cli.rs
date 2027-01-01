use std::{fs, path::Path, process::Command};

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

#[cfg(unix)]
fn fail_proof(file: &str, change: &str) -> String {
	let temp = tempfile::tempdir().unwrap();
	let shim = temp.path().join("verifier");
	test_script::write(
		&shim,
		&format!(
			r#"
if [ "$1" != "--version" ]; then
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
