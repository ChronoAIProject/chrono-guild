use std::{
	collections::BTreeMap,
	fs::File,
	io,
	os::unix::{fs::FileExt, process::ExitStatusExt},
	path::Path,
	process::Stdio,
	time::Duration,
};

use guild_client::{
	contract::{
		confirmation::body_digest,
		contracts::MAX_CHECK_REPORT_BYTES,
		values::{ExpectedValue, ValueType, commit_id, wrong_values_for_agent},
		work::*,
	},
	outbox::Call,
};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use tokio::{
	io::AsyncReadExt,
	net::unix::pipe,
	process::Command,
	sync::{mpsc, oneshot, watch},
	time::Instant,
};

use super::{End, LONGEST_TEXT, MOST_LINES, Sent, Working, over, stop};
use crate::{
	guild::random,
	process::{COMMAND_TAG, Mark},
	program::{Own, without_guild},
	settings::{Checkout, Failure, command_name},
	worktree::{FetchFailed, Worktree, WrongFolder},
};

const READ_SIZE: usize = 16 * 1024;

fn read_report(file: &File) -> Option<String> {
	let size = usize::try_from(file.metadata().ok()?.len()).ok()?;
	if !(1..=MAX_CHECK_REPORT_BYTES).contains(&size) {
		return None;
	}
	let mut bytes = vec![0; size];
	file.read_exact_at(&mut bytes, 0).ok()?;
	let text = std::str::from_utf8(&bytes).ok()?;
	// Decide this before secrets go: their placeholder is never blank.
	if text.trim().is_empty() {
		return None;
	}
	let mut text = crate::secrets::remove(text);
	text.truncate(text.floor_char_boundary(MAX_CHECK_REPORT_BYTES));
	Some(text)
}

struct Check {
	name: String,
	commit: Option<String>,
	variables: BTreeMap<String, String>,
}

impl Check {
	fn read(input: &RawValue) -> Option<Self> {
		// Require objects at both levels. A derived struct would also accept a positional array.
		type Object<'a> = BTreeMap<String, &'a RawValue>;
		let input: Object = serde_json::from_str(input.get()).ok()?;
		let mut check: Object = serde_json::from_str(input.get("check")?.get()).ok()?;
		let string = |value: &RawValue| serde_json::from_str::<String>(value.get());
		let name = string(check.remove("run")?).ok()?;
		let commit = check.remove("commit").map(string).transpose().ok()?;
		let with: Object = match check.remove("with") {
			Some(value) => serde_json::from_str(value.get()).ok()?,
			None => Object::new(),
		};
		if !check.is_empty()
			|| !command_name(&name)
			|| commit.as_deref().is_some_and(|id| !commit_id(id))
			|| with.len() > 20
		{
			return None;
		}
		let mut variables = BTreeMap::new();
		for (key, value) in with {
			if key.len() > 64
				|| !key.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
				|| !key.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
			{
				return None;
			}
			// RawValue has already checked the JSON grammar. Keep the exact bytes of numbers and booleans.
			let raw = value.get();
			let text = match raw.as_bytes()[0] {
				b'"' => {
					let text = string(value).ok()?;
					if text.chars().count() > 1000 || text.contains('\0') {
						return None;
					}
					text
				}
				b'-' | b'0'..=b'9' | b't' | b'f' => raw.to_owned(),
				_ => return None,
			};
			variables.insert(format!("CHECK_WITH_{}", key.to_ascii_uppercase()), text);
		}
		Some(Self { name, commit, variables })
	}

	/// Values known before the program starts, if the command can meet the list at all.
	fn report(&self, argv: &[String], expected: &[ExpectedValue], can_checkout: bool) -> Option<Value> {
		let mut words = argv.join("\0");
		words.push('\0');
		let output = json!({ "values": { "command": self.name, "argv_sha256": body_digest(words.as_bytes()) } });
		let possible = |value: &ExpectedValue| match value.name.as_str() {
			"exit_code" | "duration_ms" | "output_bytes" => {
				matches!(value.kind, ValueType::Number | ValueType::Unknown(_))
			}
			// An optional value of another kind was possible before commands could write a report.
			"report" if matches!(value.kind, ValueType::Text | ValueType::Unknown(_)) => true,
			"timed_out" => matches!(value.kind, ValueType::Boolean | ValueType::Unknown(_)),
			"commit" if can_checkout => match value.kind {
				ValueType::Text | ValueType::Commit | ValueType::Unknown(_) => true,
				ValueType::Choice => value.choices.iter().any(|id| commit_id(id)),
				_ => false,
			},
			"output_sha256" => match value.kind {
				ValueType::Text | ValueType::Commit | ValueType::Unknown(_) => true,
				ValueType::Choice => value.choices.iter().any(|choice| choice.len() == 64 && commit_id(choice)),
				_ => false,
			},
			_ => wrong_values_for_agent(std::slice::from_ref(value), Some(&output)).is_empty(),
		};
		expected.iter().all(possible).then_some(output)
	}

	fn process(self, argv: &[String], target: Option<&str>, settings: &Path, folder: &Path, tag: &str) -> Command {
		let mut process = Command::new(&argv[0]);
		without_guild(&mut process);
		for (key, value) in std::env::vars_os() {
			if key.as_encoded_bytes().starts_with(b"CHECK_WITH_")
				|| crate::secrets::private_variable(&key, &value, settings, folder)
			{
				process.env_remove(key);
			}
		}
		process.env("GIT_NO_REPLACE_OBJECTS", "1");
		process.env(COMMAND_TAG, tag).envs(self.variables);
		if let Some(id) = target {
			process.env("CHECK_COMMIT", id);
		} else {
			process.env_remove("CHECK_COMMIT");
		}
		process.args(&argv[1..]).stdin(Stdio::null());
		process
	}
}

/// Lock the directory itself so aliases share the lock without adding files to the owner's folder.
async fn lock_folder(folder: Option<&Path>) -> io::Result<Option<File>> {
	let Some(folder) = folder else { return Ok(None) };
	let file = File::open(folder)?;
	loop {
		match file.try_lock() {
			Ok(()) => return Ok(Some(file)),
			Err(std::fs::TryLockError::Error(error)) => return Err(error),
			Err(std::fs::TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(100)).await,
		}
	}
}

impl Working<'_> {
	async fn fail_check(&mut self, code: &str, message: &str, retryable: bool) -> Result<End, Failure> {
		let failure = guild_client::contract::work::Failure { code: code.into(), message: message.into() };
		let fail = Fail { failure, retryable, usage: None };
		self.machine.results.keep(&self.run, Call::Fail(fail)).await?;
		Ok(End::Told)
	}

	pub(super) async fn command(&mut self, ended: &watch::Sender<bool>) -> Result<End, Failure> {
		let Some(check) = self.run.raw_input.as_deref().and_then(Check::read) else {
			return self.fail_check("not_a_check", "This agent needs a valid input.check.", false).await;
		};
		let Some((name, command)) = self.agent.commands.get_key_value(&check.name) else {
			return self.fail_check("unknown_command", "This agent has no such command.", false).await;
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
		let lock = tokio::select! {
			biased;
			end = &mut lost => return Ok(end),
			lock = lock_folder(command.folder.as_deref()) => lock?,
		};
		let path = command.folder.as_ref().unwrap_or(&self.worktree.path);
		let own_checkout = command.checkout == Checkout::Command;
		let repository = self.agent.repository.as_deref();
		if !own_checkout && check.commit.is_some() && repository.is_none() {
			return self.fail_check("not_a_check", "A commit needs a repository.", false).await;
		}
		let Some(mut output) =
			check.report(&command.run, &self.item.expected_values, own_checkout || repository.is_some())
		else {
			return self.fail_check("not_a_check", "The command cannot provide the expected values.", false).await;
		};
		let tree = Worktree::new(path.clone(), repository, self.item.id.as_str());
		let target = tokio::select! {
			biased;
			end = &mut lost => return Ok(end),
			result = tree.target(&self.agent.base, check.commit.as_deref(), command.checkout) => result,
		};
		let target = match target {
			Err(error) if error.is::<FetchFailed>() => {
				return self.fail_check("fetch_failed", "Git could not fetch from the remote.", true).await;
			}
			result => result?,
		};
		if check.commit.is_some() && target.is_none() {
			return self.fail_check("commit_not_found", "The repository has no such commit.", false).await;
		}
		let copy = if own_checkout {
			if command.folder.is_none() {
				// The command owns any Git metadata it creates in this temporary folder.
				self.worktree = Worktree::new(tree.path.clone(), None, self.item.id.as_str());
				tokio::fs::create_dir_all(&tree.path).await?;
			}
			None
		} else {
			match tree.checkout(target.as_deref(), command.folder.is_some()).await {
				Err(error) if error.is::<WrongFolder>() => {
					return self.fail_check("program_failed", &error.to_string(), false).await;
				}
				result => result?,
			}
		};
		tokio::select! {
			biased;
			end = &mut lost => return Ok(end),
			() = std::future::ready(()) => {}
		}

		let tag = random();
		let mut process = check.process(&command.run, target.as_deref(), &machine.settings.path, &tree.path, &tag);
		let own = Own::new(&machine.folder, &tag)?;
		let path = own.put("report", "")?;
		let report = File::open(&path)?;
		process.env("CHECK_REPORT_FILE", path);
		let (write, read) = pipe::pipe()?;
		let write = write.into_blocking_fd()?;
		process.stdout(write.try_clone()?).stderr(write);

		let start = Instant::now();
		let deadline = start + Duration::from_secs(command.timeout_seconds);
		let (mut child, mark) =
			Mark::start(process, &machine.folder, &tree.path, tag, command.folder.is_some()).await?;
		let mut group = child.id().and_then(|id| Pid::from_raw(id as i32));
		let mut kill = || {
			if let Some(group) = group.take() {
				let _ = kill_process_group(group, Signal::KILL);
			}
		};
		// Even a buffer of nothing but newlines fits before the sender gets a turn.
		let (lines, mut pending) = mpsc::channel(READ_SIZE);
		let mut captured = Output::default();
		let execute = async {
			self.lease.program(mark.clone()).await?;
			let (killed, finished) = oneshot::channel();
			let wait = async {
				let status = tokio::time::timeout_at(deadline, child.wait()).await;
				let duration = start.elapsed();
				kill();
				let _ = killed.send(());
				mark.kill().await?;
				let code = match status {
					Err(_) => None,
					Ok(status) => {
						let status = status?;
						Some(status.code().unwrap_or_else(|| 128 + status.signal().expect("the command ended")) as u32)
					}
				};
				Ok::<_, io::Error>((code, duration))
			};
			let drive = async { tokio::try_join!(wait, captured.read(read, lines, finished)) };
			// The reader never waits for the log. Cancel a slow send when the command and pipe finish.
			let result = tokio::select! {
				result = drive => result?,
				() = self.log_lines(&mut pending) => unreachable!(),
			};
			while let Ok(line) = pending.try_recv() {
				if self.lines.len() == MOST_LINES {
					captured.truncated = true;
					break;
				}
				self.line(LogKind::Notice, &line, None);
			}
			Ok::<_, Failure>(result)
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
		// A child which changed user may be beyond the reach of the signal too. Tokio reaps it later.
		if let Ok(status) = tokio::time::timeout(Duration::from_secs(1), child.wait()).await {
			status?;
		}
		machine.folder.done_process(&mark)?;

		let result = match outcome {
			Err(end) => return Ok(end),
			Ok(result) => result?,
		};
		let ((status, duration), drained) = result;
		if let Some(text) = read_report(&report) {
			output["values"]["report"] = text.into();
		}
		drop(own);
		let commit = tree.head(copy.as_ref()).await.unwrap_or_else(|_| {
			self.queue(LogKind::Notice, "The runner could not read HEAD after the command ended.".into(), None);
			None
		});
		drop(lock);
		if captured.truncated {
			let notice = "The rest of the output is not in this log. The report counts all of it.";
			self.queue(LogKind::Notice, notice.into(), None);
		}
		let code = captured.complete(&mut output, status.filter(|_| drained), duration, commit);
		let finish = async {
			self.send_lines().await;
			if wrong_values_for_agent(&self.item.expected_values, Some(&output)).is_empty() {
				let summary = format!("{name}: exit {code} after {} s", duration.as_secs());
				let result = Submission { summary, output: Some(output) };
				let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
				match self.call(Call::Submit(submit)).await? {
					Sent::Done => return Ok(End::Told),
					Sent::Over => return Ok(End::Over),
					Sent::Refused(_) => {}
				}
			}
			self.fail_check("not_a_check", "The command report does not provide the expected values.", false).await
		};
		tokio::select! {
			biased;
			end = &mut lost => Ok(end),
			result = finish => result,
		}
	}

	async fn log_lines(&mut self, pending: &mut mpsc::Receiver<String>) {
		let mut flush = tokio::time::interval(Duration::from_secs(1));
		loop {
			tokio::select! {
				_ = flush.tick(), if !self.lines.is_empty() => self.send_lines().await,
				Some(line) = pending.recv(), if self.lines.len() < MOST_LINES => self.line(LogKind::Notice, &line, None),
				else => std::future::pending().await,
			}
		}
	}
}

#[derive(Default)]
struct Output {
	hash: Sha256,
	bytes: u64,
	truncated: bool,
}

impl Output {
	fn complete(self, output: &mut Value, status: Option<u32>, duration: Duration, commit: Option<String>) -> u32 {
		let timed_out = status.is_none();
		let code = status.unwrap_or(124);
		let hash: String = self.hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
		let values = &mut output["values"];
		values["exit_code"] = code.into();
		values["timed_out"] = timed_out.into();
		values["duration_ms"] = json!(duration.as_millis());
		values["output_sha256"] = hash.into();
		values["output_bytes"] = self.bytes.into();
		if let Some(commit) = commit {
			values["commit"] = commit.into();
		}
		code
	}

	/// False if another process still holds the pipe after the group has been killed.
	async fn read(
		&mut self,
		mut read: pipe::Receiver,
		lines: mpsc::Sender<String>,
		killed: oneshot::Receiver<()>,
	) -> io::Result<bool> {
		let mut buffer = [0; READ_SIZE];
		let mut line = Vec::new();
		let send = |line: &[u8], truncated: &mut bool| {
			// A gap might hide the beginning of a private key. Stop logging after the first dropped line.
			if !*truncated && !line.is_empty() {
				*truncated = lines.try_send(String::from_utf8_lossy(line).into_owned()).is_err();
			}
		};
		let close = async {
			let _ = killed.await;
			tokio::time::sleep(Duration::from_secs(1)).await;
		};
		tokio::pin!(close);
		loop {
			let n = tokio::select! {
				biased;
				() = &mut close => return Ok(false),
				n = read.read(&mut buffer) => n?,
			};
			if n == 0 {
				send(&line, &mut self.truncated);
				return Ok(true);
			}
			self.hash.update(&buffer[..n]);
			self.bytes += n as u64;
			if !self.truncated {
				for piece in buffer[..n].split_inclusive(|c| *c == b'\n') {
					let rest = (4 * LONGEST_TEXT).saturating_sub(line.len());
					line.extend_from_slice(&piece[..piece.len().min(rest)]);
					if piece.ends_with(b"\n") {
						send(&line, &mut self.truncated);
						line.clear();
					}
				}
			}
			tokio::task::yield_now().await;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn a_full_log_still_counts_every_byte() {
		use tokio::io::AsyncWriteExt;

		let (mut write, read) = pipe::pipe().unwrap();
		let (lines, mut pending) = mpsc::channel(1);
		let (_kill, killed) = oneshot::channel();
		let bytes = b"first\nlost\nlast\xff";
		write.write_all(bytes).await.unwrap();
		drop(write);
		let mut captured = Output::default();
		assert!(captured.read(read, lines, killed).await.unwrap());
		assert!(captured.truncated);
		assert_eq!(pending.recv().await.unwrap(), "first\n");
		assert!(pending.recv().await.is_none());
		let mut output = json!({"values":{}});
		captured.complete(&mut output, Some(0), Duration::ZERO, None);
		assert_eq!(output["values"]["output_bytes"], bytes.len());
		assert_eq!(output["values"]["output_sha256"], body_digest(bytes));
	}

	#[test]
	fn the_report_keeps_the_whole_exit_code() {
		let mut output = json!({"values":{}});
		Output::default().complete(&mut output, Some(u32::MAX), Duration::ZERO, None);
		assert_eq!(output["values"]["exit_code"], 4294967295_u64);
		assert_eq!(output["values"]["timed_out"], false);
	}

	#[test]
	fn a_blank_report_is_no_report() {
		let read = |text: &str| {
			let path = std::env::temp_dir().join(random());
			std::fs::write(&path, text).unwrap();
			let file = File::open(&path).unwrap();
			std::fs::remove_file(path).unwrap();
			read_report(&file)
		};
		for blank in ["", " ", "        ", "\n\t \r\n", "\u{2003}"] {
			assert_eq!(read(blank), None, "{blank:?}");
		}
		assert_eq!(read(" Checked both examples\n").as_deref(), Some(" Checked both examples\n"));
	}

	#[test]
	fn an_older_optional_value_named_report_stops_no_command() {
		let check = Check { name: "test".into(), commit: None, variables: BTreeMap::new() };
		let possible = |kind: &str, required: bool| {
			let value = json!({"name": "report", "type": kind, "required": required, "choices": ["a", "b"]});
			let value = serde_json::from_value::<ExpectedValue>(value).unwrap();
			check.report(&["true".into()], &[value], false).is_some()
		};
		for kind in ["number", "boolean", "choice"] {
			assert!(possible(kind, false), "{kind}");
			assert!(!possible(kind, true), "{kind}");
		}
		assert!(possible("text", false) && possible("text", true));
	}

	#[test]
	fn a_check_keeps_a_long_id_and_every_digit() {
		let (commit, n) = ("a".repeat(64), "9".repeat(400));
		let body = format!(r#"{{"check":{{"run":"test","commit":"{commit}","with":{{"n":{n}}}}}}}"#);
		let check = Check::read(serde_json::from_str(&body).unwrap()).unwrap();
		assert_eq!(check.commit, Some(commit));
		assert_eq!(check.variables["CHECK_WITH_N"], n);
	}

	#[test]
	fn only_a_check_with_unambiguous_variables_fits() {
		let read = |value: &Value| Check::read(&serde_json::value::to_raw_value(value).unwrap());
		// Serde also accepts structs as sequences. Neither object may be an array.
		assert!(read(&json!([{"run":"ok"}])).is_none());
		assert!(read(&json!({"check":["ok"]})).is_none());
		let with =
			|n| (0..n).map(|i| (format!("v{i:063}"), json!("é".repeat(1000)))).collect::<serde_json::Map<_, _>>();
		let input = json!({"check": {"run": "check", "with": with(20)}, "run": "ignored"});
		assert_eq!(read(&input).unwrap().variables.len(), 20);
		for bad in [
			json!(null),
			json!({"run": "wrong name"}),
			json!({"run": "ok", "args": []}),
			json!({"run": "ok", "commit": null}),
			json!({"run": "ok", "with": null}),
			json!({"run": "ok", "with": with(21)}),
			json!({"run": "ok", "with": {"a": "a", "A": "b"}}),
			json!({"run": "ok", "with": {"bad-name": 1}}),
			json!({"run": "ok", "with": {"Upper": 1}}),
			json!({"run": "ok", "with": {"_": 1}}),
			json!({"run": "ok", "with": {"1a": 1}}),
			json!({"run": "ok", "with": {"a".repeat(65): 1}}),
			json!({"run": "ok", "commit": "A".repeat(40)}),
			json!({"run": "ok", "commit": "a".repeat(39)}),
			json!({"run": "ok", "with": {"a": "é".repeat(1001)}}),
			json!({"run": "ok", "with": {"a": "a\0b"}}),
			json!({"run": "ok", "with": {"a": {}}}),
		] {
			assert!(read(&json!({"check": bad})).is_none(), "{bad}");
		}
	}
}
