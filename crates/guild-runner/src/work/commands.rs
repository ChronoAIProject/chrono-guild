use std::{collections::BTreeMap, io, os::unix::process::ExitStatusExt, process::Stdio, time::Duration};

use guild_client::{
	contract::{
		confirmation::body_digest,
		values::{ExpectedValue, ValueType, commit_id, wrong_values},
		work::*,
	},
	outbox::Call,
};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{io::AsyncReadExt, net::unix::pipe, process::Command, sync::watch, time::Instant};

use super::{End, LONGEST_TEXT, Sent, Working, over, stop};
use crate::{
	guild::random,
	process::{COMMAND_TAG, Mark},
	program::without_guild,
	settings::{Failure, command_name},
};

struct Check<'a> {
	name: &'a str,
	commit: Option<&'a str>,
	variables: BTreeMap<String, String>,
}

impl<'a> Check<'a> {
	fn read(input: &'a Value) -> Option<Self> {
		let check = input.get("check")?.as_object()?;
		if check.keys().any(|key| !matches!(key.as_str(), "run" | "commit" | "with")) {
			return None;
		}
		let name = check.get("run")?.as_str().filter(|name| command_name(name))?;
		let commit = match check.get("commit") {
			None => None,
			Some(value) => Some(value.as_str().filter(|id| commit_id(id))?),
		};
		let mut variables = BTreeMap::new();
		if let Some(with) = check.get("with") {
			let with = with.as_object().filter(|with| with.len() <= 20)?;
			for (key, value) in with {
				if !(1..=32).contains(&key.len()) || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
					return None;
				}
				let text = match value {
					Value::String(s) if s.chars().count() <= 1000 && !s.contains('\0') => s.clone(),
					Value::Bool(_) | Value::Number(_) => value.to_string(),
					_ => return None,
				};
				if variables.insert(format!("CHECK_WITH_{}", key.to_ascii_uppercase()), text).is_some() {
					return None;
				}
			}
		}
		Some(Self { name, commit, variables })
	}
}

impl Working<'_> {
	async fn refuse_check(&mut self, code: &str, message: &str) -> Result<End, Failure> {
		let failure = guild_client::contract::work::Failure { code: code.into(), message: message.into() };
		let fail = Fail { failure, retryable: false, usage: None };
		self.machine.results.keep(&self.run, Call::Fail(fail)).await?;
		Ok(End::Told)
	}

	pub(super) async fn command(&mut self, ended: &watch::Sender<bool>) -> Result<End, Failure> {
		let Some(check) = self.item.input.as_ref().and_then(Check::read) else {
			return self.refuse_check("not_a_check", "This agent needs a valid input.check.").await;
		};
		let Some((name, command)) = self.agent.commands.get_key_value(check.name) else {
			return self.refuse_check("unknown_command", "This agent has no such command.").await;
		};
		let machine = self.machine;
		let workspace = self.run.held.workspace_id.clone();
		let mut stopping = machine.stopping.clone();
		let lost = async {
			tokio::select! {
				() = over(ended) => End::Over,
				() = stop(&mut stopping) => End::Stopping,
				() = machine.halted.until(&workspace, true) => End::Halted,
			}
		};
		tokio::pin!(lost);
		let ran_on = tokio::select! {
			biased;
			end = &mut lost => return Ok(end),
			opened = self.worktree.for_command(&self.agent.base, check.commit) => opened?,
		};
		if check.commit.is_some() && check.commit != ran_on.as_deref() {
			return self.refuse_check("commit_not_found", "This agent cannot check that commit.").await;
		}

		let argv = &command.run;
		let mut output =
			json!({ "values": { "command": name, "argv_sha256": body_digest(argv.join("\0").as_bytes()) } });
		if let Some(commit) = &ran_on {
			output["values"]["ran_on"] = json!(commit);
		}
		let possible = |value: &ExpectedValue| match value.name.as_str() {
			"exit_code" | "duration_ms" | "output_bytes" => {
				matches!(value.kind, ValueType::Number | ValueType::Unknown)
			}
			"timed_out" => matches!(value.kind, ValueType::Boolean | ValueType::Unknown),
			"output_sha256" => match value.kind {
				ValueType::Text | ValueType::Commit | ValueType::Unknown => true,
				ValueType::Choice => value.choices.iter().any(|choice| choice.len() == 64 && commit_id(choice)),
				_ => false,
			},
			_ => wrong_values(std::slice::from_ref(value), Some(&output)).is_empty(),
		};
		if !self.item.expected_values.iter().all(possible) {
			return self.refuse_check("not_a_check", "The command cannot provide the expected values.").await;
		}

		let mut process = Command::new(&argv[0]);
		without_guild(&mut process);
		for (key, _) in std::env::vars_os().filter(|(key, _)| key.as_encoded_bytes().starts_with(b"CHECK_WITH_")) {
			process.env_remove(key);
		}
		let tag = random();
		process.env(COMMAND_TAG, &tag).env("CHECK_COMMIT", ran_on.as_deref().unwrap_or_default()).envs(check.variables);
		let (write, read) = pipe::pipe()?;
		let write = write.into_blocking_fd()?;
		process.args(&argv[1..]).stdin(Stdio::null()).stdout(write.try_clone()?).stderr(write);

		let start = Instant::now();
		let deadline = start + Duration::from_secs(command.timeout_seconds);
		let (mut child, mark) = Mark::start(process, &machine.folder, &self.worktree.path, tag).await?;
		let mut group = child.id().and_then(|id| Pid::from_raw(id as i32));
		let mut kill = || {
			if let Some(group) = group.take() {
				let _ = kill_process_group(group, Signal::KILL);
			}
		};
		let execute = async {
			self.lease.program(mark.clone()).await?;
			let wait = async {
				let status = tokio::time::timeout_at(deadline, child.wait()).await;
				let duration = start.elapsed();
				kill();
				mark.kill().await?;
				let timed_out = status.is_err();
				let code = match status {
					Err(_) => 124,
					Ok(status) => {
						let status = status?;
						status.code().unwrap_or_else(|| 128 + status.signal().expect("the command ended"))
					}
				};
				Ok::<_, io::Error>((code, timed_out, duration))
			};
			Ok::<_, Failure>(tokio::try_join!(wait, self.capture(read))?)
		};
		let outcome = tokio::select! {
			biased;
			end = &mut lost => Err(end),
			result = execute => Ok(result),
		};
		self.lease.no_program().await;
		if !matches!(outcome, Ok(Ok(_))) {
			kill();
			mark.kill().await?;
		}
		child.wait().await?;
		machine.folder.done_process(&mark)?;

		let result = match outcome {
			Err(end) => return Ok(end),
			Ok(result) => result?,
		};
		let ((code, timed_out, duration), (hash, bytes)) = result;
		let values = &mut output["values"];
		values["exit_code"] = code.into();
		values["timed_out"] = timed_out.into();
		values["duration_ms"] = json!(duration.as_millis());
		values["output_sha256"] = hash.into();
		values["output_bytes"] = bytes.into();
		let finish = async {
			self.send_lines().await;
			if wrong_values(&self.item.expected_values, Some(&output)).is_empty() {
				let summary = format!("{name}: exit {code} after {} s", duration.as_secs());
				let result = Submission { summary, output: Some(output) };
				let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
				match self.call(Call::Submit(submit)).await? {
					Sent::Done => return Ok(End::Told),
					Sent::Over => return Ok(End::Over),
					Sent::Refused(_) => {}
				}
			}
			self.refuse_check("not_a_check", "The command report does not provide the expected values.").await
		};
		tokio::select! {
			biased;
			end = &mut lost => Ok(end),
			result = finish => result,
		}
	}

	async fn capture(&mut self, mut read: pipe::Receiver) -> io::Result<(String, u64)> {
		let (mut hash, mut bytes) = (Sha256::new(), 0);
		let mut buffer = [0; 16384];
		let mut line = Vec::new();
		let mut flush = tokio::time::interval(Duration::from_secs(1));
		loop {
			let n = tokio::select! {
				_ = flush.tick(), if !self.lines.is_empty() => {
					self.send_lines().await;
					continue;
				}
				n = read.read(&mut buffer) => n?,
			};
			if n == 0 {
				self.line(LogKind::Notice, &String::from_utf8_lossy(&line), None);
				break;
			}
			hash.update(&buffer[..n]);
			bytes += n as u64;
			for piece in buffer[..n].split_inclusive(|c| *c == b'\n') {
				let rest = (4 * LONGEST_TEXT).saturating_sub(line.len());
				line.extend_from_slice(&piece[..piece.len().min(rest)]);
				if piece.ends_with(b"\n") {
					self.line(LogKind::Notice, &String::from_utf8_lossy(&line), None);
					line.clear();
				}
			}
		}
		Ok((hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect(), bytes))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_a_check_with_unambiguous_variables_fits() {
		let with = |n| (0..n).map(|i| (format!("{i:032}"), json!("é".repeat(1000)))).collect::<serde_json::Map<_, _>>();
		let input = json!({"check": {"run": "check", "with": with(20)}, "run": "ignored"});
		assert_eq!(Check::read(&input).unwrap().variables.len(), 20);
		for bad in [
			json!(null),
			json!({"run": "wrong name"}),
			json!({"run": "ok", "args": []}),
			json!({"run": "ok", "commit": null}),
			json!({"run": "ok", "with": null}),
			json!({"run": "ok", "with": with(21)}),
			json!({"run": "ok", "with": {"a": "a", "A": "b"}}),
			json!({"run": "ok", "with": {"bad-name": 1}}),
			json!({"run": "ok", "with": {"a": "é".repeat(1001)}}),
			json!({"run": "ok", "with": {"a": "a\0b"}}),
			json!({"run": "ok", "with": {"a": {}}}),
		] {
			assert!(Check::read(&json!({"check": bad})).is_none(), "{bad}");
		}
	}
}
