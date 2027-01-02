use base64::{Engine as _, prelude::BASE64_STANDARD};
use guild_contract::{
	builder::{Outcome, Record, Refusal, ResultLine},
	confirmation::body_digest,
	contracts::{Problem, VersionState},
};

use crate::{
	contracts::graph,
	docs::{BuildStatus, ContractVersionDoc},
};

impl ContractVersionDoc {
	fn matches_files(&self, record: &Record) -> bool {
		self.version.source.as_ref().is_some_and(|files| {
			record.version.hash == self.version.hash
				&& record.version.outline == self.version.outline
				&& body_digest(files.outline.as_bytes()) == record.outline_sha256
				&& body_digest(files.rust.as_bytes()) == record.contract_sha256
		})
	}

	fn status(&mut self, state: &str, reason: Option<String>) {
		self.build_status = Some(BuildStatus { state: state.into(), reason });
	}

	pub(super) fn wait(&mut self, reason: String) {
		self.version.problems = vec![problem(&reason)];
		self.status("waiting", Some(reason));
	}

	fn refuse(&mut self, problems: Vec<Problem>) {
		self.status("refused", problems.first().map(|p| p.text.clone()));
		self.version.state = VersionState::Refused;
		self.version.problems = problems;
	}

	pub(super) fn record(&mut self, image: String, line: Option<&ResultLine>) -> &'static str {
		let tries = self.tries.unwrap_or(0) + 1;
		self.tries = Some(tries);
		self.built_in = Some(false);
		match line.map(|l| &l.result) {
			Some(Outcome::Built { record, module })
				if self.matches_files(record)
					&& record.version.state == VersionState::Built
					&& record.version.build.as_ref().is_some_and(|b| {
						b.source_sha256 == self.version.hash
							&& BASE64_STANDARD.decode(module).is_ok_and(|bytes| {
								!bytes.is_empty() && bytes.len() <= 1 << 20 && body_digest(&bytes) == b.module_sha256
							})
					}) =>
			{
				let built = &record.version;
				self.version.state = VersionState::Built;
				self.version.proven = built.proven;
				self.version.build.clone_from(&built.build);
				self.version.promises.clone_from(&built.promises);
				self.version.examples.clone_from(&built.examples);
				self.version.problems.clear();
				graph::examples(&mut self.version);
				self.module = Some(module.clone());
				self.image_id = Some(image);
				self.status("built", None);
				"built"
			}
			Some(Outcome::Refused { refusal }) => {
				let problems = match refusal {
					Refusal::Problems { problems } => problems,
					Refusal::Record(r) if self.matches_files(r) && r.version.state == VersionState::Refused => {
						&r.version.problems
					}
					_ => return self.failed(tries),
				};
				if problems.is_empty() {
					return self.failed(tries);
				}
				self.refuse(problems.clone());
				"refused"
			}
			Some(why @ (Outcome::TooLong | Outcome::TooMuchMemory)) => {
				let (text, outcome) = if matches!(why, Outcome::TooLong) {
					let message = line.and_then(|l| l.message.as_deref()).filter(|m| !m.trim().is_empty());
					(message.unwrap_or("The build reached its limit of 90 seconds."), "too_long")
				} else {
					("The build reached the 2 GiB memory limit.", "too_much_memory")
				};
				if tries < 2 {
					self.wait(format!("{text} Guild will try once more."));
				} else {
					self.refuse(vec![problem(text)]);
				}
				outcome
			}
			_ => self.failed(tries),
		}
	}

	fn failed(&mut self, tries: u32) -> &'static str {
		if tries < 3 {
			self.wait("The builder failed. Guild will try again.".into());
		} else {
			self.stopped = Some(true);
			let reason = "The builder failed. Guild stopped after three attempts. Submit the files again to retry.";
			self.version.problems = vec![problem(reason)];
			self.status("stopped", Some(reason.into()));
		}
		"tool_fault"
	}
}

fn problem(text: &str) -> Problem {
	Problem { file: "contract.rs".into(), line: 1, column: 1, text: text.into() }
}
