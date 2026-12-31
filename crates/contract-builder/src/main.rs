use std::{env, fs, io, path::Path, process::ExitCode};

fn main() -> io::Result<ExitCode> {
	let args: Vec<_> = env::args_os().skip(1).collect();
	let [library, source, out] = args.as_slice() else {
		eprintln!("usage: contract-builder TRUSTED_LIBRARY SOURCE_DIRECTORY NEW_OUTPUT_DIRECTORY");
		return Ok(ExitCode::FAILURE);
	};
	let out = Path::new(out);
	let result = contract_builder::build(Path::new(source), Path::new(library));
	fs::create_dir(out)?;
	let record = out.join("version.json");
	let problems = match result {
		Ok(artifact) => {
			fs::write(&record, serde_json::to_vec_pretty(&artifact)?)?;
			if let Some(module) = artifact.module {
				fs::write(out.join("contract.wasm"), module)?;
				return Ok(ExitCode::SUCCESS);
			}
			artifact.version.problems
		}
		Err(problems) => {
			let refused = serde_json::json!({"state":"refused","proven":false,"problems":problems});
			fs::write(&record, serde_json::to_vec_pretty(&refused)?)?;
			problems
		}
	};
	for problem in problems {
		eprintln!("{}:{}:{} {}", problem.file, problem.line, problem.column, problem.text);
	}
	eprintln!("build refused, see {}", record.display());
	Ok(ExitCode::FAILURE)
}
