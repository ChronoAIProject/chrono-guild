use std::{
	env, fs,
	io::{self, Write},
	path::Path,
	process::ExitCode,
};

use contract_builder::BuildError;
use tempfile::NamedTempFile;

fn main() -> io::Result<ExitCode> {
	let args: Vec<_> = env::args_os().skip(1).collect();
	let [source, out] = args.as_slice() else {
		eprintln!("usage: contract-builder SOURCE_DIRECTORY NEW_OUTPUT_DIRECTORY");
		return Ok(ExitCode::FAILURE);
	};
	let out = Path::new(out);
	fs::create_dir(out)?;
	let record = out.join("version.json");
	let problems = match contract_builder::build(Path::new(source)) {
		Ok(artifact) => {
			write_version(out, artifact.module.as_deref(), &serde_json::to_vec_pretty(&artifact)?)?;
			if artifact.module.is_some() {
				return Ok(ExitCode::SUCCESS);
			}
			artifact.version.problems
		}
		Err(BuildError::Refused(p)) => {
			let problems = vec![p];
			let refused = serde_json::json!({"state":"refused","proven":false,"problems":problems});
			publish(&record, &serde_json::to_vec_pretty(&refused)?)?;
			problems
		}
		Err(BuildError::Tool(e)) => return Err(e),
	};
	for problem in problems {
		eprintln!("problem in {}:{}:{} {}", problem.file, problem.line, problem.column, problem.text);
	}
	eprintln!("build refused, see version.json in the output directory");
	Ok(ExitCode::FAILURE)
}

fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
	let mut file = NamedTempFile::new_in(path.parent().unwrap())?;
	file.write_all(bytes)?;
	file.as_file().sync_all()?;
	file.persist_noclobber(path)?;
	Ok(())
}

fn write_version(out: &Path, module: Option<&[u8]>, record: &[u8]) -> io::Result<()> {
	if let Some(bytes) = module {
		publish(&out.join("contract.wasm"), bytes)?;
	}
	publish(&out.join("version.json"), record)
}

#[test]
fn failure_to_publish_a_module_leaves_no_success_record() {
	let temp = tempfile::tempdir().unwrap();
	let out = temp.path();
	fs::create_dir(out.join("contract.wasm")).unwrap();
	assert!(write_version(out, Some(b"module"), b"built").is_err());
	assert!(!out.join("version.json").exists());
	assert_eq!(fs::read_dir(out).unwrap().count(), 1);
}
