use std::{
	env, fs, io,
	path::{Path, PathBuf},
	process::{Command, Output},
};

use guild_contract::contracts::Problem;
use serde_json::Value;

use crate::{Result, problem, source::PROGRAM, syntax::Functions};

pub const RUST: &str = "1.100.1";
pub const VERUS: &str = "0.2026.12.20.7c69201";
const TARGET: &str = "wasm32-unknown-unknown";
const CHECK: &str = include_str!("../../../scripts/check_proofs.py");

pub struct Tools {
	rustc: PathBuf,
	verus: PathBuf,
}

fn failed(message: impl AsRef<str>) -> Problem {
	problem(PROGRAM, 1, 1, message)
}

fn query(cmd: &mut Command, missing: &str) -> Result<String> {
	let out = cmd.output().map_err(|_| failed(missing))?;
	if !out.status.success() {
		return Err(failed(missing));
	}
	Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn versions(rustc: &str, verus: &str) -> Result<()> {
	if rustc.split_whitespace().nth(1) != Some(RUST) {
		return Err(failed(format!("expected Rust {RUST}")));
	}
	if !verus.lines().any(|s| s.trim() == format!("Version: {VERUS}")) {
		return Err(failed(format!("expected Verus {VERUS}")));
	}
	Ok(())
}

impl Tools {
	pub fn installed() -> Result<Self> {
		let missing = format!("install Rust {RUST} with the {TARGET} target");
		let rustc =
			PathBuf::from(query(Command::new("rustup").args(["which", "--toolchain", RUST, "rustc"]), &missing)?);
		let rust = query(Command::new(&rustc).arg("--version"), &missing)?;
		let lib = query(Command::new(&rustc).args(["--target", TARGET, "--print", "target-libdir"]), &missing)?;
		if !Path::new(&lib).is_dir() {
			return Err(failed(missing));
		}
		let mut verus = PathBuf::from(env::var_os("VERUS").unwrap_or_else(|| "verus".into()));
		if verus.components().count() > 1 {
			verus = std::path::absolute(verus).map_err(io_problem)?;
		}
		let version = query(Command::new(&verus).arg("--version"), &format!("install Verus {VERUS} and set VERUS"))?;
		versions(&rust, &version)?;
		Ok(Self { rustc, verus })
	}

	fn prove(&self, root: &Path, names: &Functions) -> Result<()> {
		let report = run(Command::new(&self.verus).current_dir(root).args([
			"--crate-type",
			"lib",
			"--crate-name",
			"contract_logic",
			"--edition",
			"2024",
			"--no-cheating",
			"--output-json",
			"--error-format=json",
			"lib.rs",
		]))?;
		// Check the same report against both the parsed author functions and
		// the repository's independent inventory of the whole logical crate.
		let parsed: Value = serde_json::from_slice(&report).map_err(|_| failed("invalid Verus report"))?;
		check_names(&parsed, names)?;
		fs::write(root.join("results.json"), report).map_err(io_problem)?;
		Self::coverage(root)
	}

	fn coverage(root: &Path) -> Result<()> {
		let checked = Command::new("python3")
			.current_dir(root)
			.args(["-I", "-c", CHECK, "results.json", "--contract"])
			.output()
			.map_err(|_| failed("install Python 3"))?;
		if !checked.status.success() {
			return Err(failed(String::from_utf8_lossy(&checked.stderr).trim()));
		}
		Ok(())
	}

	fn compile(&self, dir: &Path) -> Result<Vec<u8>> {
		let compiler = || {
			let mut cmd = Command::new(&self.rustc);
			cmd.current_dir(dir).args([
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
			]);
			cmd
		};
		run(compiler().args(["-Funsafe-code", "--crate-type=rlib", "--crate-name=contract_logic", "logic/lib.rs"]))?;
		run(compiler().args([
			"--crate-type=cdylib",
			"--extern",
			"contract_logic=libcontract_logic.rlib",
			"-C",
			"link-arg=--max-memory=16777216",
			"-C",
			"link-arg=-zstack-size=524288",
			"adapter.rs",
		]))?;
		fs::read(dir.join("adapter.wasm")).map_err(io_problem)
	}

	pub fn module(&self, files: &[(&str, &str)], adapter: &str, names: &Functions) -> Result<Vec<u8>> {
		let first = tempfile::tempdir().map_err(io_problem)?;
		let second = tempfile::tempdir().map_err(io_problem)?;
		for dir in [&first, &second] {
			let root = dir.path().join("logic");
			fs::create_dir(&root).map_err(io_problem)?;
			for (file, text) in files {
				fs::write(root.join(file), text).map_err(io_problem)?;
			}
			fs::write(dir.path().join("adapter.rs"), adapter).map_err(io_problem)?;
		}
		self.prove(&first.path().join("logic"), names)?;
		identical(self.compile(first.path())?, self.compile(second.path())?)
	}
}

fn check_names(report: &Value, names: &Functions) -> Result<()> {
	if report["verus"]["version"] != VERUS {
		return Err(failed(format!("expected a report from Verus {VERUS}")));
	}
	for name in names.rules.union(&names.proofs) {
		if report["func-details"].get(format!("contract_logic::contract::{name}")).is_none() {
			return Err(failed(format!("Verus did not check contract::{name}")));
		}
	}
	Ok(())
}

fn identical(a: Vec<u8>, b: Vec<u8>) -> Result<Vec<u8>> {
	if a != b {
		return Err(failed("the two WebAssembly builds differ"));
	}
	Ok(a)
}

fn io_problem(e: io::Error) -> Problem {
	failed(e.to_string())
}

fn run(cmd: &mut Command) -> Result<Vec<u8>> {
	let Output { status, stdout, stderr } = cmd.output().map_err(io_problem)?;
	if status.success() {
		return Ok(stdout);
	}
	for line in stderr.split(|b| *b == b'\n') {
		if let Ok(d) = serde_json::from_slice::<Value>(line)
			&& d["level"] == "error"
			&& let Some(spans) = d["spans"].as_array()
			&& let Some(s) = spans.iter().find(|s| s["is_primary"] == true).or_else(|| spans.first())
		{
			let path = s["file_name"].as_str().unwrap_or(PROGRAM);
			return Err(problem(
				path.strip_prefix("logic/").unwrap_or(path),
				s["line_start"].as_u64().unwrap_or(1) as usize,
				s["column_start"].as_u64().unwrap_or(1) as usize,
				d["message"].as_str().unwrap_or("compiler failed"),
			));
		}
	}
	Err(failed(format!("compiler failed with {status}")))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn wrong_versions_identify_the_required_release() {
		assert!(versions("rustc 1.100.0", "").unwrap_err().text.contains(RUST));
		assert!(versions("rustc 1.100.1", "Version: other").unwrap_err().text.contains(VERUS));
	}

	#[test]
	fn even_a_single_byte_difference_refuses_both_modules() {
		assert!(identical(vec![1, 2], vec![1, 3]).is_err());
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
			"verification-results":{"success":true,"errors":0,"is-verifying-entire-crate":true,"verified":3},
			"func-details":{"contract_logic::contract::start":{},"contract_logic::contract::next":{}}
		});
		let check = |v: &Value| {
			fs::write(root.join("results.json"), v.to_string()).unwrap();
			Tools::coverage(root)
		};
		assert!(check_names(&report, &names).unwrap_err().text.contains("one_order"));
		assert!(check(&report).unwrap_err().text.contains("one_order"));
		report["func-details"]["contract_logic::contract::one_order"] = serde_json::json!({});
		check_names(&report, &names).unwrap();
		check(&report).unwrap();
		report["verification-results"]["is-verifying-entire-crate"] = false.into();
		assert!(check(&report).unwrap_err().text.contains("whole"));
		report["verification-results"]["is-verifying-entire-crate"] = true.into();
		report["verification-results"]["verified"] = 2.into();
		assert!(check(&report).unwrap_err().text.contains("only 2"));
		fs::write(root.join("unused.rs"), "").unwrap();
		assert!(check(&report).unwrap_err().text.contains("unused.rs"));
	}
}
