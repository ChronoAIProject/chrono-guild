//! Build the repository's contracts from a bounded pair of source files.

mod examples;
mod limits;
mod outline;
mod source;
mod syntax;
mod tools;

use std::{io, path::Path};

use guild_contract::{
	common::{Actor, Timestamp},
	contracts::{BuildRecord, ContractVersion, Problem, Promise, PromiseReason, Source, VersionState},
};
use program_engine::Engine;
use serde::Serialize;
use source::{PROGRAM, digest};

pub use source::source_hash;

const KIT: &str = include_str!("../../guild-contract-kit/src/kit.rs");
const REVIEWED: &str = include_str!("../../guild-contract-kit/src/reviewed.rs");
const STATE: &str = include_str!("../../guild-contract-kit/src/state.rs");
const TRACE: &str = include_str!("../../guild-contract-kit/src/trace.rs");
const WIRE: &str = include_str!("../../guild-contract-kit/src/wire.rs");
const VALIDATE: &str = include_str!("../../guild-contract-kit/src/validate.rs");
const KIT_FILES: &[(&str, &str)] = &[
	("lib.rs", "#![cfg_attr(verus_only, feature(proc_macro_hygiene))]\npub mod kit;\npub mod state;\npub mod wire;\n"),
	("kit.rs", KIT),
	("state.rs", STATE),
	("wire.rs", WIRE),
];
const ROOT: &str = "#![cfg_attr(verus_only, feature(proc_macro_hygiene))]\npub use workflow_kit::{kit, state, wire};\npub mod trace;\npub mod validate;\npub mod contract;\npub mod outline;\n";

pub enum Phase {
	Source,
	Proof,
	Translation,
	Examples,
}

pub fn prepare_kit(dir: &Path) -> BuildResult<()> {
	tools::Tools::installed()?.prepare_kit(dir)
}

type Result<T> = std::result::Result<T, Problem>;

/// A refusal before a version can be assembled, or a failure of the build environment.
#[derive(Debug)]
pub enum BuildError {
	Refused(Problem),
	Tool(io::Error),
}

impl From<Problem> for BuildError {
	fn from(p: Problem) -> Self {
		Self::Refused(p)
	}
}

impl From<io::Error> for BuildError {
	fn from(e: io::Error) -> Self {
		Self::Tool(e)
	}
}

type BuildResult<T> = std::result::Result<T, BuildError>;

// A diagnostic can also be a line in a CI log. Escape legacy commands even
// in the middle of a line and keep the excerpt bounded after escaping.
fn excerpt(text: &str) -> String {
	text.escape_debug().take(80).collect::<String>().replace("##[", r"\u{23}#[").chars().take(80).collect()
}

fn problem(file: &str, line: usize, column: usize, text: impl AsRef<str>) -> Problem {
	Problem {
		file: excerpt(file),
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
pub fn build(dir: &Path) -> BuildResult<Artifact> {
	build_inner(dir, None, &mut |_| {})
}

/// The image supplies the immutable kit produced by this same builder.
pub fn build_with_kit(dir: &Path, kit: &Path, mut phase: impl FnMut(Phase)) -> BuildResult<Artifact> {
	build_inner(dir, Some(kit), &mut phase)
}

fn build_inner(dir: &Path, kit: Option<&Path>, phase: &mut dyn FnMut(Phase)) -> BuildResult<Artifact> {
	phase(Phase::Source);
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
	let module = match compile(&pair, &mut version, kit, phase) {
		Ok(bytes) => Some(bytes),
		Err(BuildError::Tool(e)) => return Err(e.into()),
		Err(BuildError::Refused(p)) => {
			version.problems.push(p);
			None
		}
	};
	let outline_sha256 = digest(pair.outline.as_bytes());
	let contract_sha256 = digest(pair.rust.as_bytes());
	version.source = Some(pair);
	Ok(Artifact { outline_sha256, contract_sha256, version, module })
}

fn sentence(id: &str) -> Option<&'static str> {
	profile_sentence(id, false)
}

fn profile_sentence(id: &str, reviewed: bool) -> Option<&'static str> {
	let source = if reviewed && !matches!(id, "outline" | "frontier") { REVIEWED } else { TRACE };
	source
		.lines()
		.filter_map(|line| line.strip_prefix("// promise ")?.split_once(' '))
		.find_map(|(name, text)| (name == id).then_some(text))
}

#[cfg(test)]
fn promises(text: &str) -> Result<Vec<Promise>> {
	profile_promises(text, false)
}

fn promise_lines(text: &str) -> impl Iterator<Item = (usize, &str, &str)> {
	let text = text.strip_prefix('\u{feff}').unwrap_or(text);
	let mut depth = 0;
	text.lines().enumerate().filter_map(move |(i, line)| {
		if depth == 0
			&& let Some(claim) = line.strip_prefix("// promise ")
		{
			let claim = claim.trim_end();
			let (id, supplied) = claim.split_once(' ').unwrap_or((claim, ""));
			return Some((i + 1, id, supplied));
		}
		let mut bytes = line.bytes().peekable();
		while let Some(c) = bytes.next() {
			match (c, bytes.peek()) {
				(b'/', Some(b'/')) if depth == 0 => break,
				(b'/', Some(b'*')) => depth += 1,
				(b'*', Some(b'/')) if depth > 0 => depth -= 1,
				_ => continue,
			}
			bytes.next();
		}
		None
	})
}

fn profile_promises(text: &str, reviewed: bool) -> Result<Vec<Promise>> {
	let mut promises = Vec::<Promise>::new();
	for (line, id, supplied) in promise_lines(text) {
		let description = match profile_sentence(id, reviewed) {
			Some(text) if supplied.is_empty() => text,
			Some(_) => return Err(problem(PROGRAM, line, 1, "use only the id for a library promise")),
			None => supplied,
		};
		if !outline::identifier(id)
			|| promises.iter().any(|p| p.id == id)
			|| description.trim().is_empty()
			|| description.chars().count() > 300
		{
			return Err(problem(
				PROGRAM,
				line,
				1,
				"expected a unique library id or a new id with a description of 1–300 characters",
			));
		}
		promises.push(Promise { id: id.into(), text: description.into(), proven: false, reason: None });
	}
	if let Some(i) = promises.iter().position(|p| p.id == "outline") {
		promises[..=i].rotate_right(1);
	} else {
		promises.insert(
			0,
			Promise { id: "outline".into(), text: sentence("outline").unwrap().into(), proven: false, reason: None },
		);
	}
	Ok(promises)
}

fn engine_error(context: &str, error: program_engine::Error) -> BuildError {
	match error {
		program_engine::Error::HostMemory => io::Error::other(error).into(),
		_ => problem(PROGRAM, 1, 1, format!("{context}: {error}")).into(),
	}
}

fn compile(
	pair: &Source,
	v: &mut ContractVersion,
	kit: Option<&Path>,
	phase: &mut dyn FnMut(Phase),
) -> BuildResult<Vec<u8>> {
	let reviewed = v.outline.reviewed.is_some();
	let plan_decision = v.outline.reviewed.as_ref().is_some_and(|r| r.plan_input.is_some());
	v.promises = profile_promises(&pair.rust, reviewed)?;
	let ids = outline::ids_at(&pair.outline, &v.outline, &mut v.promises)?;
	let names = syntax::parse_profile(&pair.rust, reviewed)?;
	names.check_phases(&v.outline)?;
	let (mut generated, adapter) = outline::generate(&v.outline);
	// Requiring a call for an arbitrary valid prefix prevents a proof
	// with stronger (possibly impossible) premises from certifying a claim.
	generated.push_str(&ids);
	for p in &v.promises {
		let id = &p.id;
		if id == "outline" || names.claims.contains_key(id) {
			let arity = names.claims.get(id).copied().unwrap_or(0);
			let args = match arity {
				0 => "",
				1 => "r",
				2 => "r,i",
				_ => return Err(problem(PROGRAM, 1, 1, "a promise proof takes (), (Trace) or (Trace, int)").into()),
			};
			let post = if profile_sentence(id, reviewed).is_some() {
				let (module, binding, prefix) = if reviewed && id != "frontier" && (id != "outline" || plan_decision) {
					("reviewed", "reviewed_ids", "reviewed_")
				} else {
					("trace", "ids", "")
				};
				format!("ensures crate::{module}::claim_{prefix}{id}(model(), {binding}(), r, i),")
			} else {
				String::new()
			};
			let proof = if names.claims.contains_key(id) {
				format!("contract::{id}({args});")
			} else {
				"if i > 0 { every_edge(model(), r, i - 1); }".to_owned()
			};
			generated.push_str(&format!(
				"
#[cfg(verus_only)]
verus! {{
pub proof fn check_{id}(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    {post}
{{
    {proof}
}}
}}
"
			));
		}
	}
	let mut root = ROOT.to_owned();
	if reviewed {
		root.push_str("pub mod reviewed;\n");
	}
	let mut files = vec![("lib.rs", root.as_str()), ("trace.rs", TRACE), ("validate.rs", VALIDATE)];
	if reviewed {
		files.push(("reviewed.rs", REVIEWED));
	}
	let scheduled = names.schedule(&pair.rust);
	files.extend([("outline.rs", generated.as_str()), (PROGRAM, scheduled.as_str())]);
	let tools = tools::Tools::installed()?;
	let local;
	let kit = match kit {
		Some(path) => path,
		None => {
			local = tempfile::tempdir()?;
			tools.prepare_kit(local.path())?;
			local.path()
		}
	};
	let module = tools.module(&files, &adapter, &names, kit, phase).map_err(|mut error| {
		if let BuildError::Refused(p) = &mut error {
			if p.file == PROGRAM {
				p.column = names.source_column(p.line, p.column);
			} else {
				let source = files.iter().find(|(name, _)| *name == p.file).map_or("", |(_, text)| *text);
				*p = outline::source_problem(pair, &names, source, p);
			}
		}
		if let BuildError::Refused(p) = &mut error
			&& p.text.contains("postcondition")
			&& !reviewed
			&& v.promises.iter().any(|p| p.id == "on_red")
		{
			let steps: Vec<_> = v
				.outline
				.steps
				.iter()
				.filter(|s| s.kind == guild_contract::contracts::StepKind::Decide && s.release.is_none())
				.map(|s| s.number.to_string())
				.collect();
			if !steps.is_empty() {
				p.text.push_str(&format!(
					". Check on_red for decisions without release ({}). Every answer must end the run as Stopped.",
					steps.join(", ")
				));
			}
		}
		error
	})?;
	phase(Phase::Examples);
	let engine = Engine::new().map_err(io::Error::other)?;
	let loaded = engine.load(&module).map_err(|e| engine_error("module rejected by the engine", e))?;
	v.examples = examples::examples(&v.outline, &v.hash, &engine, &loaded)?;
	let identity = tools::identity(&[KIT_FILES, &files].concat(), &adapter);
	v.build = Some(BuildRecord {
		source_sha256: v.hash.clone(),
		logic_sha256: Some(identity.logic_sha256),
		module_sha256: hex::encode(loaded.sha256()),
		compiler: format!("rustc {}", tools::RUST),
		verus: tools::VERUS.into(),
		library: identity.library,
		built_by: Actor::System,
		built_at: Timestamp(jiff::Timestamp::now()),
	});
	for promise in &mut v.promises {
		let checked = names.claims.contains_key(&promise.id);
		promise.proven = promise.id == "outline" || checked && profile_sentence(&promise.id, reviewed).is_some();
		if !promise.proven {
			promise.reason = Some(if checked { PromiseReason::AuthorRule } else { PromiseReason::NoProof });
		}
	}
	v.proven = !v.promises.is_empty() && v.promises.iter().all(|p| p.proven);
	v.state = VersionState::Built;
	Ok(module)
}

#[cfg(test)]
mod tests;
