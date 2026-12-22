//! Writes `spec/`, or with `--check` fails when it differs from the contract.

use std::{collections::BTreeSet, fs, path::Path, process::ExitCode};

fn main() -> ExitCode {
	let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec");
	let check = std::env::args().any(|arg| arg == "--check");
	let files = guild_contract::spec::files();

	let expected: BTreeSet<_> = files.keys().filter_map(|name| name.strip_prefix("events/")).collect();
	let stale: Vec<_> = fs::read_dir(root.join("events"))
		.into_iter()
		.flatten()
		.filter_map(|entry| entry.ok()?.file_name().into_string().ok())
		.filter(|name| !expected.contains(name.as_str()))
		.map(|name| format!("events/{name}"))
		.collect();

	if check {
		let changed = files
			.iter()
			.filter(|(name, text)| fs::read_to_string(root.join(name)).ok().as_ref() != Some(text))
			.map(|(name, _)| name.clone());
		let wrong: Vec<_> = changed.chain(stale).collect();
		for name in &wrong {
			eprintln!("spec/{name} does not match crates/guild-contract");
		}
		if !wrong.is_empty() {
			eprintln!("run: cargo run -p guild-contract --features spec --bin spec");
			return ExitCode::FAILURE;
		}
		return ExitCode::SUCCESS;
	}

	for (name, text) in &files {
		let path = root.join(name);
		fs::create_dir_all(path.parent().expect("a generated file has a folder")).expect("create the folder");
		fs::write(path, text).expect("write the file");
	}
	for name in stale {
		fs::remove_file(root.join(name)).expect("remove a file for an event that no longer exists");
	}
	println!("wrote {} files", files.len());
	ExitCode::SUCCESS
}
