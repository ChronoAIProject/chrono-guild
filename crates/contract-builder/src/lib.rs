//! Build the repository's contracts from a bounded pair of source files.

mod examples;
mod outline;
mod source;
mod syntax;
mod tools;

use std::{fs, path::Path};

use guild_contract::{
	common::{Actor, Timestamp},
	contracts::{BuildRecord, ContractVersion, Problem, Promise, Source, VersionState},
};
use program_engine::Engine;
use serde::Serialize;
use source::{PROGRAM, digest};

pub use source::source_hash;

const ROOT: &str = "pub mod kit;\npub mod trace;\npub mod contract;\npub mod outline;\n";

type Result<T> = std::result::Result<T, Problem>;

fn problem(file: &str, line: usize, column: usize, text: impl AsRef<str>) -> Problem {
	Problem {
		file: file.into(),
		line: line.max(1) as u32,
		column: column.max(1) as u32,
		text: text.as_ref().chars().take(2000).collect(),
	}
}

/// The JSON record is a wire version plus independent file digests.
/// Only a successful build has module bytes.
#[derive(Serialize)]
pub struct Artifact {
	pub outline_sha256: String,
	pub contract_sha256: String,
	#[serde(flatten)]
	pub version: ContractVersion,
	#[serde(skip)]
	pub module: Option<Vec<u8>>,
}

/// Build a repository contract with a trusted repository library. Before
/// there is a valid outline a refusal can carry only the list of problems.
pub fn build(dir: &Path, library: &Path) -> std::result::Result<Artifact, Vec<Problem>> {
	build_with(dir, library).map_err(|p| vec![p])
}

fn build_with(dir: &Path, library: &Path) -> Result<Artifact> {
	let pair = source::pair(dir)?;
	let mut version = ContractVersion {
		contract_id: None,
		number: 1,
		hash: source_hash(&pair),
		state: VersionState::Refused,
		outline: outline::parse(&pair.outline)?,
		promises: vec![],
		proven: false,
		build: None,
		problems: vec![],
		examples: vec![],
		source: None,
		published_by: Actor::System,
		published_at: Timestamp(jiff::Timestamp::now()),
		approval: None,
	};
	let module = match compile(&pair, library, &mut version) {
		Ok(bytes) => Some(bytes),
		Err(p) => {
			version.problems.push(p);
			None
		}
	};
	let outline_sha256 = digest(pair.outline.as_bytes());
	let contract_sha256 = digest(pair.rust.as_bytes());
	version.source = Some(pair);
	Ok(Artifact { outline_sha256, contract_sha256, version, module })
}

fn promises(text: &str) -> Result<Vec<Promise>> {
	let mut promises = Vec::<Promise>::new();
	for (i, line) in text.lines().enumerate() {
		if let Some(claim) = line.strip_prefix("// promise ") {
			let (id, description) = claim.split_once(' ').unwrap_or(("", ""));
			if !outline::identifier(id)
				|| promises.iter().any(|p| p.id == id)
				|| description.trim().is_empty()
				|| description.chars().count() > 300
			{
				return Err(problem(
					PROGRAM,
					i + 1,
					1,
					"expected a unique promise id and a description of 1–300 characters",
				));
			}
			promises.push(Promise { id: id.into(), text: description.into(), proven: false });
		}
	}
	Ok(promises)
}

fn compile(pair: &Source, library: &Path, v: &mut ContractVersion) -> Result<Vec<u8>> {
	v.promises = promises(&pair.rust)?;
	let names = syntax::parse(&pair.rust)?;
	let (mut generated, adapter) = outline::generate(&v.outline);
	// Requiring a call for an arbitrary valid prefix prevents a proof
	// with stronger (possibly impossible) premises from certifying a claim.
	for p in &v.promises {
		let id = &p.id;
		if let Some(arity) = names.claims.get(id) {
			let args = match arity {
				0 => "",
				1 => "r",
				2 => "r,i",
				_ => return Err(problem(PROGRAM, 1, 1, "a promise proof takes (), (Trace) or (Trace, int)")),
			};
			generated.push_str(&format!(
				"
#[cfg(verus_only)]
verus! {{
pub proof fn check_{id}(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
{{
    contract::{id}({args});
}}
}}
"
			));
		}
	}
	let read = |name: &str| {
		fs::read_to_string(library.join(name))
			.map_err(|e| problem(name, 1, 1, format!("could not read the contract library: {e}")))
	};
	let kit = read("kit.rs")?;
	let trace = read("trace.rs")?;
	let files =
		[("lib.rs", ROOT), ("kit.rs", &kit), ("trace.rs", &trace), ("outline.rs", &generated), (PROGRAM, &pair.rust)];
	let module = tools::Tools::installed()?.module(&files, &adapter, &names)?;
	let error = |e: program_engine::Error| problem(PROGRAM, 1, 1, format!("module rejected by the engine: {e}"));
	let engine = Engine::new().map_err(error)?;
	let loaded = engine.load(&module).map_err(error)?;
	v.examples = examples::examples(&v.outline, &v.hash, &engine, &loaded)?;
	v.build = Some(BuildRecord {
		source_sha256: v.hash.clone(),
		module_sha256: hex::encode(loaded.sha256()),
		compiler: format!("rustc {}", tools::RUST),
		verus: tools::VERUS.into(),
		library: format!("{}+{}", env!("CARGO_PKG_VERSION"), digest(format!("{kit}\0{trace}").as_bytes())),
		built_by: Actor::System,
		built_at: Timestamp(jiff::Timestamp::now()),
	});
	for promise in &mut v.promises {
		promise.proven = names.claims.contains_key(&promise.id);
	}
	v.proven = !v.promises.is_empty() && v.promises.iter().all(|p| p.proven);
	v.state = VersionState::Built;
	Ok(module)
}

#[cfg(test)]
mod tests;
