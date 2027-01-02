use std::{
	fs::{self, File},
	io::Read,
	path::Path,
};

use guild_contract::contracts::Source;
use sha2::{Digest, Sha256};

use crate::{BuildResult, problem};

pub const OUTLINE: &str = "outline.json";
pub const PROGRAM: &str = "contract.rs";
const MAX_OUTLINE: usize = 32 * 1024;
pub(super) const MAX_RUST: usize = 64 * 1024;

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

fn read(dir: &Path, file: &str, limit: usize) -> BuildResult<String> {
	let mut bytes = Vec::new();
	let input = File::open(dir.join(file))?;
	(&input).take((limit + 1) as u64).read_to_end(&mut bytes)?;
	let at = |offset, text: &str| {
		let prefix = String::from_utf8_lossy(&bytes[..offset]);
		let mut lines = prefix.split('\n');
		let column = lines.next_back().unwrap().chars().count() + 1;
		problem(file, lines.count() + 1, column, text)
	};
	if bytes.len() > limit {
		let size = input.metadata()?.len().max(bytes.len() as u64);
		let over = size - limit as u64;
		let message = format!("{file} is {size} bytes, {over} over the {} KiB limit.", limit / 1024);
		return Err(at(limit, &message).into());
	}
	let text = std::str::from_utf8(&bytes).map_err(|e| at(e.valid_up_to(), "expected UTF-8"))?;
	// Python's proof inventory and Rust disagree about where a line comment ends at a bare CR.
	if let Some((offset, _)) = text.match_indices('\r').find(|(i, _)| bytes.get(i + 1) != Some(&b'\n')) {
		return Err(at(offset, "use LF or CRLF instead of a lone carriage return").into());
	}
	Ok(text.to_owned())
}

pub fn pair(dir: &Path) -> BuildResult<Source> {
	let mut missing = vec![OUTLINE, PROGRAM];
	for entry in fs::read_dir(dir)? {
		let entry = entry?;
		let name = entry.file_name();
		if !(name == OUTLINE || name == PROGRAM) || !entry.file_type()?.is_file() {
			return Err(problem(
				&name.to_string_lossy(),
				1,
				1,
				"expected only regular files outline.json and contract.rs",
			)
			.into());
		}
		missing.retain(|file| name != *file);
	}
	if let Some(file) = missing.first() {
		return Err(problem(file, 1, 1, "missing source file").into());
	}
	let outline = read(dir, OUTLINE, MAX_OUTLINE)?;
	let rust = read(dir, PROGRAM, MAX_RUST)?;
	Ok(Source { outline, rust })
}
