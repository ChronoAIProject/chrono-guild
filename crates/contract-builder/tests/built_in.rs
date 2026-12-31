use std::{fs, path::Path, process::Command};

use contract_builder::{build, source_hash};
use guild_contract::contracts::{ContractVersion, Source};
use tempfile::TempDir;

const BUILT_IN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts/built-in");

// Use the same checks as scripts/build-builtin.sh before any copy can
// turn a link into a regular file. Each builder gets a fresh source pair.
fn stage(root: &Path, key: &str) -> Result<TempDir, String> {
	let src = tempfile::tempdir().unwrap();
	let output = Command::new("python3")
		.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/stage_builtins.py"))
		.arg(root)
		.arg(key)
		.arg(src.path())
		.output()
		.unwrap();
	if !output.status.success() {
		return Err(String::from_utf8(output.stderr).unwrap());
	}
	Ok(src)
}

fn fixture(root: &Path, key: &str) {
	let dir = root.join(key);
	fs::create_dir(&dir).unwrap();
	for name in ["outline.json", "contract.rs"] {
		fs::write(dir.join(name), "").unwrap();
	}
}

#[test]
fn built_in_keys_cannot_start_with_a_hyphen() {
	let root = tempfile::tempdir().unwrap();
	fixture(root.path(), "draft");
	assert!(stage(root.path(), "-other").unwrap_err().contains("cannot start with '-'"));
	fixture(root.path(), "-other");
	for arg in ["draft", "--all"] {
		assert!(stage(root.path(), arg).unwrap_err().contains("cannot start with '-'"));
	}
}

#[test]
fn built_in_key_characters_and_length() {
	let root = tempfile::tempdir().unwrap();
	assert!(stage(root.path(), "").unwrap_err().contains("built-in key"));
	for key in ["A", "bad.key", &"a".repeat(65)] {
		let root = tempfile::tempdir().unwrap();
		fixture(root.path(), key);
		for arg in [key, "--all"] {
			assert!(stage(root.path(), arg).unwrap_err().contains("built-in key"));
		}
	}
	fixture(root.path(), "a");
	fixture(root.path(), &"a0_-".repeat(16));
	assert_eq!(fs::read_dir(stage(root.path(), "--all").unwrap().path()).unwrap().count(), 2);
	assert_eq!(fs::read_dir(stage(root.path(), "a").unwrap().path()).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn build_script_treats_all_as_an_option_only() {
	// Keep the copies under the workspace so the script can run the real builder.
	let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
	let target = repo.join("target");
	fs::create_dir_all(&target).unwrap();
	let temp = tempfile::tempdir_in(target).unwrap();
	let scripts = temp.path().join("scripts");
	fs::create_dir(&scripts).unwrap();
	for name in ["build-builtin.sh", "stage_builtins.py"] {
		fs::copy(repo.join("scripts").join(name), scripts.join(name)).unwrap();
	}
	let root = temp.path().join("contracts/built-in");
	for key in ["one", "two"] {
		fs::create_dir_all(root.join(key)).unwrap();
		for name in ["outline.json", "contract.rs"] {
			fs::copy(Path::new(BUILT_IN).join("write-a-text").join(name), root.join(key).join(name)).unwrap();
		}
	}
	// Linux can still count the fresh copy as open for writing, so the shell reads it instead of starting it.
	let run = |arg: &str| Command::new("sh").arg(scripts.join("build-builtin.sh")).arg(arg).output().unwrap();
	let outputs = ["contract.wasm", "version.json"];
	for arg in ["--all", "one"] {
		let result = run(arg);
		assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
		for key in ["one", "two"] {
			for name in outputs {
				let file = root.join(key).join(name);
				assert_eq!(fs::read(&file).unwrap() != b"old", arg == "--all" || key == arg, "{arg} on {key}/{name}");
				fs::write(file, b"old").unwrap();
			}
		}
	}
	fs::rename(root.join("two"), root.join("--all")).unwrap();
	for arg in ["--all", "one"] {
		let result = run(arg);
		assert!(!result.status.success(), "accepted a folder named --all when building {arg}");
		assert!(String::from_utf8_lossy(&result.stderr).contains("cannot start with '-'"));
		for key in ["one", "--all"] {
			for name in outputs {
				assert_eq!(fs::read(root.join(key).join(name)).unwrap(), b"old");
			}
		}
	}
}

#[cfg(unix)]
#[test]
fn linked_source_in_a_built_in() {
	let root = tempfile::tempdir().unwrap();
	fixture(root.path(), "draft");
	let dir = root.path().join("draft");
	let original = root.path().join("original");
	fs::write(&original, "").unwrap();
	for name in ["contract.rs", "outline.json", "contract.wasm", "version.json"] {
		let file = dir.join(name);
		if file.exists() {
			fs::remove_file(&file).unwrap();
		}
		std::os::unix::fs::symlink(&original, &file).unwrap();
		for arg in ["draft", "--all"] {
			assert!(stage(root.path(), arg).unwrap_err().contains("regular"));
		}
		fs::remove_file(&file).unwrap();
		fs::write(file, "").unwrap();
	}
	fs::remove_file(dir.join("contract.rs")).unwrap();
	fs::hard_link(original, dir.join("contract.rs")).unwrap();
	assert!(stage(root.path(), "--all").unwrap_err().contains("regular"));
	std::os::unix::fs::symlink(dir, root.path().join("link")).unwrap();
	assert!(stage(root.path(), "link").unwrap_err().contains("directory without links"));
}

#[test]
fn built_in_source_hash_matches_version() {
	let sources = stage(Path::new(BUILT_IN), "--all").unwrap();
	for entry in fs::read_dir(sources.path()).unwrap() {
		let entry = entry.unwrap();
		let dir = Path::new(BUILT_IN).join(entry.file_name());
		let source = Source {
			outline: fs::read_to_string(entry.path().join("outline.json")).unwrap(),
			rust: fs::read_to_string(entry.path().join("contract.rs")).unwrap(),
		};
		let record = fs::read(dir.join("version.json")).unwrap();
		let version: ContractVersion = serde_json::from_slice(&record).unwrap();
		assert_eq!(source_hash(&source), version.hash, "rebuild {}", dir.display());
	}
}

#[test]
#[ignore = "requires the pinned Verus release and wasm32"]
fn rebuild_every_built_in() {
	let sources = stage(Path::new(BUILT_IN), "--all").unwrap();
	for entry in fs::read_dir(sources.path()).unwrap() {
		let entry = entry.unwrap();
		let dir = Path::new(BUILT_IN).join(entry.file_name());
		println!("Rebuilding {}", dir.display());
		let mut built = build(&entry.path()).unwrap();
		assert!(built.version.proven, "{:?}", built.version.problems);
		let wasm = fs::read(dir.join("contract.wasm")).unwrap();
		assert!(built.module.as_ref() == Some(&wasm), "stale contract.wasm in {}", dir.display());

		// The builder reads the clock twice. Replay the original publication
		// and build times, then compare the entire serialized record.
		let bytes = fs::read(dir.join("version.json")).unwrap();
		let original: ContractVersion = serde_json::from_slice(&bytes).unwrap();
		built.version.published_at = original.published_at;
		built.version.build.as_mut().unwrap().built_at = original.build.unwrap().built_at;
		assert!(serde_json::to_vec_pretty(&built).unwrap() == bytes, "stale version.json in {}", dir.display());
	}
}
