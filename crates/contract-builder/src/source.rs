use std::{
	fs::{self, File},
	io::Read,
	path::Path,
};

use guild_contract::contracts::Source;
use sha2::{Digest, Sha256};

use crate::{Result, problem};

pub const OUTLINE: &str = "outline.json";
pub const PROGRAM: &str = "contract.rs";
const MAX_OUTLINE: usize = 32 * 1024;
const MAX_PAIR: usize = 96 * 1024;

/// Hash the original UTF-8 bytes of the outline, then the Rust source.
/// Each byte count is an unsigned 64-bit big-endian prefix.
pub fn source_hash(source: &Source) -> String {
	let mut hash = Sha256::new();
	for bytes in [source.outline.as_bytes(), source.rust.as_bytes()] {
		hash.update((bytes.len() as u64).to_be_bytes());
		hash.update(bytes);
	}
	hex::encode(hash.finalize())
}

pub fn digest(bytes: &[u8]) -> String {
	hex::encode(Sha256::digest(bytes))
}

fn read(dir: &Path, file: &str, limit: usize) -> Result<String> {
	let error = |e: std::io::Error| problem(file, 1, 1, e.to_string());
	let mut bytes = Vec::new();
	File::open(dir.join(file)).map_err(error)?.take((limit + 1) as u64).read_to_end(&mut bytes).map_err(error)?;
	let at = |offset, text| {
		let prefix = String::from_utf8_lossy(&bytes[..offset]);
		let mut lines = prefix.split('\n');
		let column = lines.next_back().unwrap().chars().count() + 1;
		problem(file, lines.count() + 1, column, text)
	};
	if bytes.len() > limit {
		return Err(at(
			limit,
			if file == OUTLINE {
				"outline.json exceeds 32 KiB"
			} else {
				"outline.json and contract.rs together exceed 96 KiB"
			},
		));
	}
	std::str::from_utf8(&bytes).map(str::to_owned).map_err(|e| at(e.valid_up_to(), "expected UTF-8"))
}

pub fn pair(dir: &Path) -> Result<Source> {
	let error = |e: std::io::Error| problem("source", 1, 1, e.to_string());
	for entry in fs::read_dir(dir).map_err(error)? {
		let entry = entry.map_err(error)?;
		let name = entry.file_name();
		if !(name == OUTLINE || name == PROGRAM) || !entry.file_type().map_err(error)?.is_file() {
			return Err(problem(
				&name.to_string_lossy(),
				1,
				1,
				"expected only regular files outline.json and contract.rs",
			));
		}
	}
	let outline = read(dir, OUTLINE, MAX_OUTLINE)?;
	let rust = read(dir, PROGRAM, MAX_PAIR - outline.len())?;
	Ok(Source { outline, rust })
}
