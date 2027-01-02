//! Embed repository artifacts as data. The service never compiles submitted source.
use std::{env, fmt::Write, fs, path::Path};

use serde_json::Value;
use sha2::{Digest, Sha256};

fn hex(hash: Sha256) -> String {
	let mut text = String::with_capacity(64);
	for byte in hash.finalize() {
		write!(text, "{byte:02x}").unwrap();
	}
	text
}

fn package(dir: &Path, catalog: &mut String) {
	let key = dir.file_name().unwrap().to_str().unwrap();
	assert!(
		(1..=64).contains(&key.len())
			&& !key.starts_with('-')
			&& key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')),
		"invalid built-in key"
	);
	let read = |name: &str| fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{key}/{name}: {e}"));
	let record: Value = serde_json::from_slice(&read("version.json")).expect("invalid built-in record");
	assert!(record["state"] == "built", "{key} has no successful build");
	let module = hex(Sha256::new().chain_update(read("contract.wasm")));
	assert!(record["build"]["module_sha256"] == module, "{key} module digest mismatch");
	let mut source = Sha256::new();
	for (file, field, digest) in
		[("outline.json", "outline", "outline_sha256"), ("contract.rs", "rust", "contract_sha256")]
	{
		let bytes = read(file);
		assert!(record[digest] == hex(Sha256::new().chain_update(&bytes)), "{key}/{file} digest mismatch");
		assert!(
			record["source"][field].as_str().is_some_and(|s| s.as_bytes() == bytes),
			"{key}/{file} differs from the build record"
		);
		source.update((bytes.len() as u64).to_be_bytes());
		source.update(bytes);
	}
	assert!(
		record["hash"] == hex(source) && record["build"]["source_sha256"] == record["hash"],
		"{key} source digest mismatch"
	);
	let include = |name: &str| {
		format!("include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../contracts/built-in/{key}/{name}\"))")
	};
	let (description, replaces) = match key {
		"chrono-harness-engineering" => (Some("Plan, build and review a change, then test the merged commit."), None),
		"chrono-harness-engineering-v2" => (
			Some("Review the plan before building. Check proofs and require two independent reviews before merging."),
			Some("chrono-harness-engineering"),
		),
		"write-a-text" => {
			(Some("A writer drafts the text, a reader reviews it and a person decides whether to approve it."), None)
		}
		_ => (None, None),
	};
	if let Some(previous) = replaces {
		assert!(dir.with_file_name(previous).is_dir(), "{key} replaces missing built-in {previous}");
	}
	writeln!(
		catalog,
		"({key:?}, {description:?}, {replaces:?}, {}, {}),",
		include("version.json"),
		include("contract.wasm")
	)
	.unwrap();
	println!("cargo::rustc-cfg=guild_builtin=\"{key}\"");
}

fn main() {
	let root = Path::new("../../contracts/built-in");
	// Watch the parent until the first built-in arrives.
	println!("cargo::rerun-if-changed={}", if root.exists() { root } else { root.parent().unwrap() }.display());
	println!("cargo::rustc-check-cfg=cfg(guild_builtin, values(any()))");
	let mut catalog = String::from("&[\n");
	if root.exists() {
		let mut dirs = fs::read_dir(root).unwrap().map(|e| e.unwrap().path()).collect::<Vec<_>>();
		dirs.sort();
		for dir in dirs.into_iter().filter(|d| d.is_dir()) {
			package(&dir, &mut catalog);
		}
	}
	catalog.push_str("]\n");
	fs::write(Path::new(&env::var_os("OUT_DIR").unwrap()).join("catalog.rs"), catalog).unwrap();
}
