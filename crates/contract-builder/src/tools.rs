use std::{
	env, fs, io,
	path::{Path, PathBuf},
	process::{Command, Output},
};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{BuildResult as Result, KIT_FILES, Phase, excerpt, problem, source::PROGRAM, syntax::Functions};

pub const RUST: &str = "1.100.1";
pub const VERUS: &str = "0.2026.12.20.7c69201";
const TARGET: &str = "wasm32-unknown-unknown";
const CHECK: &str = include_str!("../../../scripts/check_proofs.py");

const PROOF: &[&str] =
	&["--crate-type", "lib", "--edition", "2024", "--no-cheating", "--output-json", "--error-format=json", "lib.rs"];
const EXPORT: &[&str] = &["--crate-name", "workflow_kit", "--export", "kit.vir", "--compile"];
const IMPORT: &[&str] = &["--crate-name", "contract_logic", "--num-threads", "2"];
const KIT_COVERAGE: &[&str] = &["-I", "-c", CHECK, "--kit", "results.json"];
const COVERAGE: &[&str] = &["-I", "-c", CHECK, "--contract", "results.json"];
const COMMON: &[&str] = &[
	"--edition=2024",
	"--target",
	TARGET,
	"--error-format=json",
	"-C",
	"opt-level=s",
	"-C",
	"panic=abort",
	"-C",
	"overflow-checks=yes",
	"-C",
	"strip=symbols",
	"-C",
	"codegen-units=1",
	"--remap-path-prefix=.=src",
];
const KIT: &[&str] =
	&["-Funsafe-code", "--crate-type=rlib", "--crate-name=workflow_kit", "--out-dir", "wasm", "lib.rs"];
const LOGIC: &[&str] =
	&["-Funsafe-code", "--crate-type=rlib", "--crate-name=contract_logic", "--extern", "workflow_kit", "logic/lib.rs"];
const ADAPTER: &[&str] = &[
	"--crate-type=cdylib",
	"--extern",
	"contract_logic=libcontract_logic.rlib",
	"-C",
	"link-arg=--max-memory=16777216",
	"-C",
	"link-arg=-zstack-size=524288",
	"adapter.rs",
];

pub struct Identity {
	pub library: String,
	pub logic_sha256: String,
}

// Both hashes use the exact names and bytes handed to the tools.
pub fn identity(files: &[(&str, &str)], adapter: &str) -> Identity {
	let mut logic = Sha256::new();
	let mut library = Sha256::new();
	let add = |hash: &mut Sha256, s: &str| {
		hash.update((s.len() as u64).to_be_bytes());
		hash.update(s.as_bytes());
	};
	for &(name, text) in files {
		for part in [name, text] {
			add(&mut logic, part);
			if name != PROGRAM {
				add(&mut library, part);
			}
		}
	}
	for part in ["adapter.rs", adapter, VERUS, RUST] {
		add(&mut library, part);
	}
	for args in [PROOF, EXPORT, IMPORT, KIT_COVERAGE, COVERAGE, COMMON, KIT, LOGIC, ADAPTER] {
		add(&mut library, &args.len().to_string());
		for arg in args {
			add(&mut library, arg);
		}
	}
	Identity {
		library: format!("{}+{}", env!("CARGO_PKG_VERSION"), hex::encode(library.finalize())),
		logic_sha256: hex::encode(logic.finalize()),
	}
}

pub struct Tools {
	rustc: PathBuf,
	linker: PathBuf,
	verus: PathBuf,
}

fn query(cmd: &mut Command, missing: &str) -> io::Result<String> {
	let out = cmd.output().map_err(|_| io::Error::other(missing.to_owned()))?;
	if !out.status.success() {
		return Err(io::Error::other(missing.to_owned()));
	}
	Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn versions(rustc: &str, verus: &str) -> io::Result<()> {
	if rustc.split_whitespace().nth(1) != Some(RUST) {
		return Err(io::Error::other(format!("expected Rust {RUST}")));
	}
	if !verus.lines().any(|s| s.trim() == format!("Version: {VERUS}")) {
		return Err(io::Error::other(format!("expected Verus {VERUS}")));
	}
	Ok(())
}

impl Tools {
	pub fn installed() -> io::Result<Self> {
		let missing = format!("install Rust {RUST} with the {TARGET} target");
		let rustc =
			PathBuf::from(query(Command::new("rustup").args(["which", "--toolchain", RUST, "rustc"]), &missing)?);
		let rust = query(Command::new(&rustc).arg("--version"), &missing)?;
		let lib = query(Command::new(&rustc).args(["--target", TARGET, "--print", "target-libdir"]), &missing)?;
		if !Path::new(&lib).is_dir() {
			return Err(io::Error::other(missing));
		}
		let mut verus = PathBuf::from(env::var_os("VERUS").unwrap_or_else(|| "verus".into()));
		if verus.components().count() > 1 {
			verus = std::path::absolute(verus)?;
		}
		let version = query(Command::new(&verus).arg("--version"), &format!("install Verus {VERUS} and set VERUS"))?;
		versions(&rust, &version)?;
		// The absolute path lets rustc spawn the same linker without opening a socket pair for PATH lookup.
		let host = query(Command::new(&rustc).args(["--print", "target-libdir"]), &missing)?;
		let linker = Path::new(&host).with_file_name("bin").join("rust-lld");
		Ok(Self { rustc, linker, verus })
	}

	pub(super) fn prepare_kit(&self, dir: &Path) -> Result<()> {
		for &(name, text) in KIT_FILES {
			fs::write(dir.join(name), text)?;
		}
		let mut command = Command::new(&self.verus);
		command.args(EXPORT);
		Self::verify(&mut command, dir, &Functions::default(), KIT_COVERAGE)?;
		fs::create_dir(dir.join("wasm"))?;
		run(Command::new(&self.rustc).current_dir(dir).args(COMMON).args(KIT), "compiler")?;
		Ok(())
	}

	pub(super) fn prove(&self, root: &Path, names: &Functions, kit: Option<&Path>) -> Result<()> {
		let mut command = Command::new(&self.verus);
		command.args(IMPORT);
		if let Some(kit) = kit {
			let mut metadata = std::ffi::OsString::from("workflow_kit=");
			metadata.push(kit.join("kit.vir"));
			command.arg("-L").arg(kit).args(["--extern", "workflow_kit", "--import"]).arg(metadata);
		}
		Self::verify(&mut command, root, names, COVERAGE)
	}

	fn verify(command: &mut Command, root: &Path, names: &Functions, coverage: &[&str]) -> Result<()> {
		let report = run(command.current_dir(root).args(PROOF), "verifier")?;
		if report.trim_ascii().is_empty() {
			return Err(stopped("verifier"));
		}
		// Check the same report against both the parsed author functions and
		// the repository's independent inventory of the whole logical crate.
		let parsed: Value = serde_json::from_slice(&report).map_err(|_| io::Error::other("invalid Verus report"))?;
		check_names(&parsed, names)?;
		fs::write(root.join("results.json"), report)?;
		Self::coverage(root, names, coverage)
	}

	fn coverage(root: &Path, names: &Functions, coverage: &[&str]) -> Result<()> {
		let checked = Command::new("python3")
			.current_dir(root)
			.args(coverage)
			.output()
			.map_err(|_| io::Error::other("install Python 3"))?;
		Self::check_coverage(checked, names)
	}

	fn check_coverage(checked: Output, names: &Functions) -> Result<()> {
		if !checked.status.success() {
			let stderr = String::from_utf8_lossy(&checked.stderr);
			let mut fields = stderr.trim().splitn(4, ':');
			if checked.status.code() == Some(1)
				&& fields.next() == Some(PROGRAM)
				&& let Some(line) = fields.next().and_then(|n| n.parse().ok())
				&& let Some(column) = fields.next().and_then(|n| n.parse().ok())
				&& let Some(text) = fields.next()
			{
				return Err(problem(PROGRAM, line, column, excerpt(text)).into());
			}
			return Err(io::Error::other(excerpt(stderr.trim())).into());
		}
		let report = std::str::from_utf8(&checked.stdout).map_err(|_| stopped("coverage checker"))?;
		let mut lines = report.lines();
		for (prefix, label, expected) in
			[("Verus checked ", " rules: ", &names.rules), ("and ", " proofs about them: ", &names.proofs)]
		{
			let Some((count, list)) =
				lines.next().and_then(|s| s.strip_prefix(prefix)).and_then(|s| s.split_once(label))
			else {
				return Err(stopped("coverage checker"));
			};
			let entries: std::collections::BTreeSet<_> = list.split(", ").filter(|s| !s.is_empty()).collect();
			let author = entries.iter().filter_map(|s| s.strip_prefix("contract::"));
			if count.parse::<usize>() != Ok(entries.len()) || !author.eq(expected.keys().map(String::as_str)) {
				return Err(stopped("coverage checker"));
			}
		}
		// A report that stops early has too few names for its count, or its last name has no end.
		if lines.next().is_some() || !report.ends_with('\n') {
			return Err(stopped("coverage checker"));
		}
		Ok(())
	}

	fn compile(&self, dir: &Path, kit: &Path) -> Result<Vec<u8>> {
		for args in [LOGIC, ADAPTER] {
			let mut command = Command::new(&self.rustc);
			command.current_dir(dir).args(COMMON).args(args).arg("-L").arg(kit.join("wasm"));
			if args == ADAPTER {
				let mut linker = std::ffi::OsString::from("linker=");
				linker.push(&self.linker);
				// The linker starts one thread for each processor of the host. The module is the same with one.
				command.arg("-C").arg(linker).args(["-C", "link-arg=--threads=1"]);
			}
			run(&mut command, "compiler")?;
		}
		match fs::read(dir.join("adapter.wasm")) {
			Ok(bytes) if bytes.is_empty() => Err(stopped("compiler")),
			Err(e) if e.kind() == io::ErrorKind::NotFound => Err(stopped("compiler")),
			result => Ok(result?),
		}
	}

	pub fn module(
		&self,
		files: &[(&str, &str)],
		adapter: &str,
		names: &Functions,
		kit: &Path,
		phase: &mut dyn FnMut(Phase),
	) -> Result<Vec<u8>> {
		let first = tempfile::tempdir()?;
		let second = tempfile::tempdir()?;
		for dir in [&first, &second] {
			let root = dir.path().join("logic");
			fs::create_dir(&root)?;
			for (file, text) in files {
				fs::write(root.join(file), text)?;
			}
			fs::write(dir.path().join("adapter.rs"), adapter)?;
		}
		phase(Phase::Proof);
		self.prove(&first.path().join("logic"), names, Some(kit))?;
		phase(Phase::Translation);
		Ok(identical(self.compile(first.path(), kit)?, self.compile(second.path(), kit)?)?)
	}
}

fn check_names(report: &Value, names: &Functions) -> io::Result<()> {
	if report["verus"]["version"] != VERUS {
		return Err(io::Error::other(format!("expected a report from Verus {VERUS}")));
	}
	for name in names.rules.keys().chain(names.proofs.keys()) {
		if report["func-details"].get(format!("contract_logic::contract::{name}")).is_none() {
			return Err(io::Error::other(format!("Verus did not check contract::{}", excerpt(name))));
		}
	}
	Ok(())
}

fn identical(a: Vec<u8>, b: Vec<u8>) -> io::Result<Vec<u8>> {
	if a != b {
		return Err(io::Error::other("the two WebAssembly builds differ"));
	}
	Ok(a)
}

fn stopped(tool: &str) -> crate::BuildError {
	io::Error::other(format!("the {tool} stopped without reporting a result")).into()
}

fn run(cmd: &mut Command, tool: &str) -> Result<Vec<u8>> {
	let Output { status, stdout, stderr } = cmd.output()?;
	if status.success() {
		return Ok(stdout);
	}
	if status.code().is_none() {
		return Err(stopped(tool));
	}
	let mut message = None;
	for line in stderr.split(|b| *b == b'\n') {
		if let Ok(d) = serde_json::from_slice::<Value>(line)
			&& d["level"] == "error"
			&& let Some(text) = d["message"].as_str()
		{
			if text.contains("Resource temporarily unavailable") {
				return Err(io::Error::other(format!("{tool} could not start a process")).into());
			}
			message.get_or_insert_with(|| text.to_owned());
			if let Some(spans) = d["spans"].as_array()
				&& let Some(s) = spans.iter().find(|s| s["is_primary"] == true).or_else(|| spans.first())
			{
				let path = s["file_name"].as_str().unwrap_or(PROGRAM);
				return Err(problem(
					path.strip_prefix("logic/").unwrap_or(path),
					s["line_start"].as_u64().unwrap_or(1) as usize,
					s["column_start"].as_u64().unwrap_or(1) as usize,
					excerpt(text),
				)
				.into());
			}
		}
	}
	let reason = message.unwrap_or_else(|| String::from_utf8_lossy(&stderr).trim().to_owned());
	if reason.is_empty() {
		return Err(stopped(tool));
	}
	Err(io::Error::other(format!("{tool} failed with {status}: {}", excerpt(&reason))).into())
}

#[cfg(all(test, unix))]
#[path = "../../../scripts/test_script.rs"]
mod test_script;

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn wrong_versions_identify_the_required_release() {
		assert!(versions("rustc 1.100.0", "").unwrap_err().to_string().contains(RUST));
		assert!(versions("rustc 1.100.1", "Version: other").unwrap_err().to_string().contains(VERUS));
	}

	#[test]
	fn even_a_single_byte_difference_refuses_both_modules() {
		assert!(identical(vec![1, 2], vec![1, 3]).is_err());
	}
	#[test]
	fn kit_coverage_requires_the_shared_rules() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path();
		for &(name, text) in KIT_FILES {
			fs::write(root.join(name), text).unwrap();
		}
		let report = serde_json::json!({
			"verification-results":{"success":true,"errors":0,"is-verifying-entire-crate":true,"verified":200},
			"func-details":{}
		});
		fs::write(root.join("results.json"), report.to_string()).unwrap();
		let error = Tools::coverage(root, &Functions::default(), KIT_COVERAGE).unwrap_err();
		assert!(matches!(error, crate::BuildError::Tool(e) if e.to_string().contains("workflow_kit::kit::")));
	}

	#[test]
	fn coverage_requires_every_file_name_and_a_whole_crate_run() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path();
		fs::write(root.join("lib.rs"), "pub mod contract;").unwrap();
		fs::write(root.join("contract.rs"), include_str!("../../../contracts/builder/tests/small/contract.rs"))
			.unwrap();
		let names = crate::syntax::parse(&fs::read_to_string(root.join("contract.rs")).unwrap()).unwrap();
		let mut report = serde_json::json!({
			"verus":{"version":VERUS},
			"verification-results":{"success":true,"errors":0,"is-verifying-entire-crate":true,"verified":4},
			"func-details":{"contract_logic::contract::start":{},"contract_logic::contract::next":{},"contract_logic::contract::outline":{}}
		});
		let check = |v: &Value| {
			fs::write(root.join("results.json"), v.to_string()).unwrap();
			Tools::coverage(root, &names, COVERAGE).map_err(|e| match e {
				crate::BuildError::Tool(e) => e,
				crate::BuildError::Refused(p) => panic!("unexpected source problem {p:?}"),
			})
		};
		assert!(check_names(&report, &names).unwrap_err().to_string().contains("one_order"));
		assert!(check(&report).unwrap_err().to_string().contains("one_order"));
		report["func-details"]["contract_logic::contract::one_order"] = serde_json::json!({});
		check_names(&report, &names).unwrap();
		check(&report).unwrap();
		report["verification-results"]["is-verifying-entire-crate"] = false.into();
		assert!(check(&report).unwrap_err().to_string().contains("whole"));
		report["verification-results"]["is-verifying-entire-crate"] = true.into();
		report["verification-results"]["success"] = "no".into();
		assert!(check(&report).is_err());
		report["verification-results"]["success"] = true.into();
		report["verification-results"]["verified"] = 2.into();
		assert!(check(&report).unwrap_err().to_string().contains("only 2"));
		fs::write(root.join("unused.rs"), "").unwrap();
		assert!(check(&report).unwrap_err().to_string().contains("unused.rs"));
	}
	#[cfg(unix)]
	fn script(root: &Path, name: &str, body: &str) -> PathBuf {
		let path = root.join(name);
		test_script::write(&path, &format!("set -eu\n{body}"), 0o700).unwrap();
		path
	}

	#[cfg(unix)]
	#[test]
	fn a_rewritten_tool_runs_while_an_old_writer_is_open() {
		let dir = tempfile::tempdir().unwrap();
		let _writer = fs::File::create(dir.path().join("tool")).unwrap();
		let tool = script(dir.path(), "tool", "echo ready");
		assert_eq!(run(&mut Command::new(tool), "compiler").unwrap(), b"ready\n");
	}

	#[cfg(unix)]
	#[test]
	fn module_uses_two_fresh_folders_and_both_proof_checks() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path();
		let rust = include_str!("../../../contracts/builder/tests/small/contract.rs");
		let mut names = crate::syntax::parse(rust).unwrap();
		let files = [("lib.rs", "pub mod contract;"), (PROGRAM, rust)];
		let report = serde_json::json!({
			"verus":{"version":VERUS},
			"verification-results":{"success":true,"errors":0,"is-verifying-entire-crate":true,"verified":4},
			"func-details":{"contract_logic::contract::start":{},"contract_logic::contract::next":{},"contract_logic::contract::outline":{},"contract_logic::contract::one_order":{}}
		});
		let verifier = |report: &str| {
			script(
				root,
				"verify",
				&format!(
					r#"
case " $* " in *" --no-cheating "*) ;; *) exit 2 ;; esac
echo '{report}'"#
				),
			)
		};
		let rustc = script(
			root,
			"compile",
			r#"
case " $* " in *" --remap-path-prefix=.=src "*) ;; *) exit 2 ;; esac
case " $* " in
    *" --crate-type=rlib "*) mkdir first_call ;;
    *" --crate-type=cdylib "*) test -d first_call && echo module >adapter.wasm ;;
    *) exit 2 ;;
esac"#,
		);
		let tools = Tools { linker: "rust-lld".into(), rustc, verus: verifier(&report.to_string()) };
		assert_eq!(tools.module(&files, "", &names, root, &mut |_| {}).unwrap(), b"module\n");
		// Python sees every name in the files. Only the parsed inventory can catch this one.
		names.proofs.insert("absent".into(), 1);
		let error = tools.module(&files, "", &names, root, &mut |_| {}).unwrap_err();
		assert!(matches!(error,crate::BuildError::Tool(e) if e.to_string().contains("absent")));
		names.proofs.remove("absent");
		let mut partial = report;
		partial["verification-results"]["is-verifying-entire-crate"] = false.into();
		verifier(&partial.to_string());
		let error = tools.module(&files, "", &names, root, &mut |_| {}).unwrap_err();
		assert!(matches!(error,crate::BuildError::Tool(e) if e.to_string().contains("whole")));
		verifier("not a report");
		let error = tools.module(&files, "", &names, root, &mut |_| {}).unwrap_err();
		assert!(matches!(error,crate::BuildError::Tool(e) if e.to_string().contains("invalid Verus")));
	}

	#[cfg(unix)]
	#[test]
	fn interrupted_or_silent_tools_are_tool_faults() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path();
		for body in [
			"echo 'fatal runtime error' >&2; kill -TERM $$",
			r#"echo '{"level":"error","message":"partial","spans":[{"line_start":2}]}' >&2; kill -TERM $$"#,
			"exit 1",
			"exit 0",
		] {
			let tool = script(root, "stop", body);
			let tools = Tools { linker: "rust-lld".into(), rustc: tool.clone(), verus: tool };
			for (name, error) in [
				("verifier", tools.prove(root, &Functions::default(), None).unwrap_err()),
				("compiler", tools.compile(root, root).unwrap_err()),
			] {
				let crate::BuildError::Tool(error) = error else { panic!("{error:?}") };
				let text = error.to_string();
				assert!(text.contains(name) && text.contains("stopped"), "{text}");
			}
		}
		let silent = Command::new(script(root, "silent", "exit 0")).output().unwrap();
		assert!(matches!(Tools::check_coverage(silent, &Functions::default()), Err(crate::BuildError::Tool(_))));
	}

	#[cfg(unix)]
	#[test]
	fn coverage_counts_must_match_the_inventory_and_the_source() {
		let names = crate::syntax::parse(include_str!("../../../contracts/builder/tests/small/contract.rs")).unwrap();
		let rules = "2 rules: contract::next, contract::start";
		let proofs = "2 proofs about them: contract::one_order, contract::outline";
		for (rules, proofs) in [
			("2 rules: contract::next", proofs),
			("1 rules: contract::next", proofs),
			("2 rules: contract::next, contract::next", proofs),
			(rules, "2 proofs about them: contract::outline"),
			(rules, "1 proofs about them: contract::outline"),
		] {
			let checked = Command::new("echo").arg(format!("Verus checked {rules}\nand {proofs}")).output().unwrap();
			assert!(matches!(Tools::check_coverage(checked, &names), Err(crate::BuildError::Tool(_))), "{rules}");
		}
		let report = format!(
			"Verus checked {rules}\nand 3 proofs about them: contract::one_order, contract::outline, wire::round_trip\n"
		);
		for (end, complete) in [(0, true), (1, false), (4, false), (16, false), (report.len() - 40, false)] {
			let checked = Command::new("printf").args(["%s", &report[..report.len() - end]]).output().unwrap();
			assert_eq!(Tools::check_coverage(checked, &names).is_ok(), complete, "{end} bytes missing");
		}
	}

	#[cfg(unix)]
	#[test]
	fn empty_module_is_a_tool_fault() {
		let dir = tempfile::tempdir().unwrap();
		let tool = script(dir.path(), "empty", ": > adapter.wasm");
		let tools = Tools { linker: "rust-lld".into(), rustc: tool.clone(), verus: tool };
		assert!(matches!(tools.compile(dir.path(), dir.path()), Err(crate::BuildError::Tool(_))));
	}

	#[cfg(unix)]
	#[test]
	fn unable_to_start_a_tool_is_not_a_source_diagnostic() {
		let dir = tempfile::tempdir().unwrap();
		let msg = serde_json::json!({
			"level":"error", "message":"could not exec the linker: Resource temporarily unavailable (os error 11)",
			"spans":[{"file_name":PROGRAM,"line_start":1}]
		});
		let tool = script(dir.path(), "error", &format!("echo '{msg}' >&2; exit 1"));
		assert!(matches!(run(&mut Command::new(tool), "compiler"), Err(crate::BuildError::Tool(_))));
	}

	#[cfg(unix)]
	#[test]
	fn tool_errors_preserve_unlocated_diagnostics() {
		let dir = tempfile::tempdir().unwrap();
		for msg in ["No space left on device", r#"{"level":"error","message":"No space left on device","spans":[]}"#] {
			let tool = script(dir.path(), "error", &format!("echo '{msg}' >&2; exit 1"));
			let err = run(&mut Command::new(tool), "compiler").unwrap_err();
			assert!(matches!(err,crate::BuildError::Tool(e) if e.to_string().contains("No space left on device")));
		}
	}

	#[cfg(unix)]
	#[test]
	fn tool_excerpts_and_source_refusals() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path();
		let text = format!("bad\n::error::\u{1b}{}", "x".repeat(100));
		let diagnostic =
			serde_json::json!({"level":"error", "message":text,"spans":[{"file_name":text,"line_start":2}]});
		let tool = script(root, "compiler", &format!("printf '%s\\n' '{diagnostic}' >&2; exit 1"));
		let Err(crate::BuildError::Refused(p)) = run(&mut Command::new(tool), "compiler") else { panic!() };
		for excerpt in [p.file, p.text] {
			assert!(excerpt.chars().count() <= 80 && excerpt.contains(r"bad\n") && excerpt.contains(r"\u{1b}"));
		}
	}

	#[test]
	fn author_error_in_the_independent_inventory() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path();
		fs::write(root.join("lib.rs"), "pub mod contract;").unwrap();
		fs::write(root.join(PROGRAM), "\nfn extra() {}").unwrap();
		let Err(crate::BuildError::Refused(p)) = Tools::coverage(root, &Functions::default(), COVERAGE) else {
			panic!("expected a source problem")
		};
		assert_eq!((p.file.as_str(), p.line, p.column), (PROGRAM, 2, 1));
		assert!(p.text.contains("extra promises nothing"));
	}
}
