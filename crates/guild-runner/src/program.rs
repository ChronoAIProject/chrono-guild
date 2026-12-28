//! Codex and Claude Code, seen in the same way.

mod claude;
mod codex;

pub use claude::allowed;

use std::{
	collections::BTreeMap,
	fs,
	io::Write,
	os::unix::fs::OpenOptionsExt,
	path::{Path, PathBuf},
	process::Stdio,
};

use guild_client::contract::{common::Usage, ids::AgentId, work::LogKind};
use tokio::{
	io::{AsyncBufReadExt, BufReader, Lines},
	process::{Child, ChildStdout, Command},
	sync::mpsc,
};

use crate::{
	guild::random,
	process::{Mark, TAG},
	settings::{self, Failure, Programs},
	state,
	tools::Place,
};

pub struct Start<'a> {
	pub programs: &'a Programs,
	/// Knows every program that runs, so that none survives a crash.
	pub known: &'a state::Folder,
	pub id: &'a AgentId,
	pub agent: &'a settings::Agent,
	pub folder: &'a Path,
	/// These come from this machine, and nothing in them comes from Guild.
	pub instructions: &'a str,
	pub tools: Place,
	/// Goes on with an earlier session.
	pub session: Option<String>,
	/// The last sum that the program named for it.
	pub session_used: Option<Usage>,
	/// Whether the session has used no more than that. After a crash it can have.
	pub knows_sum: bool,
}

#[derive(Debug, PartialEq)]
pub enum Said {
	Session(String),
	Line {
		kind: LogKind,
		text: String,
		tool: Option<String>,
	},
	/// The session that follows is new, so it has used nothing. Only Codex has this too.
	New,
	/// By this process so far, and by the whole session if the program names that. They come together, because a run
	/// that goes on after a crash needs both from the same moment.
	Used {
		process: Usage,
		session: Option<Usage>,
	},
	/// The program has this many of the texts that it was sent.
	Took(usize),
	/// The end of a turn, with the last thing that the agent said, or with what went wrong.
	Turn(Result<String, String>),
	/// Its output has ended outside a turn, and all of it was read. Only Codex has this, because only it names a sum
	/// over the session.
	All,
}

/// The folder with what one program is started with. No sandbox lets an agent change it, except for the folder inside
/// it for the temporary files of the program.
pub struct Own(PathBuf);

impl Own {
	fn new(known: &state::Folder, tag: &str) -> Result<Self, Failure> {
		let own = Self(known.start(tag));
		state::private(&own.temporary())?;
		Ok(own)
	}

	fn temporary(&self) -> PathBuf {
		self.0.join("tmp")
	}

	/// Everyone on this machine can read the arguments of a program, so what is private goes through a file.
	fn put(&self, name: &str, text: &str) -> Result<PathBuf, Failure> {
		let path = self.0.join(name);
		fs::File::options().write(true).create_new(true).mode(0o600).open(&path)?.write_all(text.as_bytes())?;
		Ok(path)
	}
}

impl Drop for Own {
	fn drop(&mut self) {
		state::drop_all(&self.0);
	}
}

/// A program that runs. If it is dropped, its first process ends and the rest may not, so call `end`.
pub struct Program {
	child: Child,
	own: Own,
	known: state::Folder,
	pub mark: Mark,
	/// A text reaches the turn that is running, or starts one.
	pub tell: mpsc::UnboundedSender<String>,
	/// Closes when the program has ended.
	pub said: mpsc::Receiver<Said>,
}

impl Program {
	pub async fn start(start: Start<'_>) -> Result<Self, Failure> {
		let tag = random();
		let own = Own::new(start.known, &tag)?;
		let begin = codex::Begin::new(&start)?;
		let mut command = match start.agent.program {
			settings::Program::Claude => claude::command(&start, &own)?,
			settings::Program::Codex => codex::command(&start)?,
		};
		// An agent can change every file in the folder that this names, so it is never a shared one.
		command.env("TMPDIR", own.temporary()).env(TAG, &tag);
		command.args(&start.agent.sign_in_arguments).args(&start.agent.arguments);
		command.current_dir(start.folder).kill_on_drop(true);
		command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
		// On the disk before it starts. If this program dies now, the next one must know what to end.
		let mut mark = Mark::new(start.folder, tag)?;
		start.known.put_process(&mark)?;
		let mut child = match command.spawn() {
			Ok(child) => child,
			Err(error) => {
				start.known.done_process(&mark)?;
				return Err(format!("{:?}: {error}", command.as_std().get_program()).into());
			}
		};
		if let Err(error) = mark.is(&child).await {
			mark.kill().await?;
			start.known.done_process(&mark)?;
			return Err(error.into());
		}
		start.known.put_process(&mark)?;
		let (tell, texts) = mpsc::unbounded_channel();
		let (say, said) = mpsc::channel(256);
		let input = child.stdin.take().expect("it was asked for");
		let output = lines(child.stdout.take().expect("it was asked for"));
		let mut errors = BufReader::new(child.stderr.take().expect("it was asked for")).lines();
		let to_log = say.clone();
		tokio::spawn(async move {
			while let Ok(Some(text)) = errors.next_line().await {
				let _ = to_log.send(Said::Line { kind: LogKind::Notice, text, tool: None }).await;
			}
		});
		match start.agent.program {
			settings::Program::Claude => drop(tokio::spawn(claude::drive(input, output, texts, say))),
			settings::Program::Codex => drop(tokio::spawn(codex::drive(input, output, texts, say, begin))),
		}
		Ok(Self { child, own, known: start.known.clone(), mark, tell, said })
	}

	/// Ends the program and everything that it started. Returns what it said that nobody has read yet.
	pub async fn end(mut self) -> mpsc::Receiver<Said> {
		let ended = self.mark.kill().await;
		let _ = self.child.start_kill();
		let _ = self.child.wait().await;
		if let Err(error) = ended.and_then(|()| self.known.done_process(&self.mark)) {
			tracing::warn!(%error, "some processes of a program may still run");
		}
		// The agent may have left many files.
		let _ = tokio::task::spawn_blocking(move || drop(self.own)).await;
		self.said
	}
}

/// What a person should know about an agent before it starts.
pub fn notes(agent: &settings::Agent) -> Result<Vec<String>, Failure> {
	let sign_in = match (agent.program, agent.personal_settings) {
		(settings::Program::Claude, true) => Some(claude::brings_in()),
		(settings::Program::Codex, true) => Some(codex::brings_in()),
		(settings::Program::Codex, false) => codex::no_sign_in(),
		(settings::Program::Claude, false) => None,
	};
	let mut notes: Vec<_> = sign_in.into_iter().collect();
	if let Some(folder) = &agent.skills {
		let names: Vec<_> = skills(agent)?.into_keys().map(|name| format!("`{name}`")).collect();
		notes.push(match &*names {
			[] => format!("It finds no skill in {}. Each one needs a folder with a `SKILL.md`", folder.display()),
			names => format!("Its skills are {}", names.join(", ")),
		});
	}
	Ok(notes)
}

/// The names of the agent's own skills, and where each one really is. Whoever keeps them may change them between two
/// starts.
fn skills(agent: &settings::Agent) -> Result<BTreeMap<String, PathBuf>, Failure> {
	let Some(folder) = &agent.skills else { return Ok(BTreeMap::new()) };
	let entries = fs::read_dir(folder).map_err(|error| format!("{}: {error}", folder.display()))?;
	let mut found = BTreeMap::new();
	for entry in entries {
		let entry = entry?;
		if entry.path().join("SKILL.md").is_file() {
			found.insert(entry.file_name().to_string_lossy().into(), entry.path().canonicalize()?);
		}
	}
	Ok(found)
}

/// The folder in which a program keeps the settings of the user.
fn theirs(variable: &str, usual: &str) -> PathBuf {
	let named = std::env::var_os(variable).filter(|path| !path.is_empty()).map(PathBuf::from);
	let path = named.unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(usual));
	std::path::absolute(&path).unwrap_or(path)
}

fn lines(output: ChildStdout) -> Lines<BufReader<ChildStdout>> {
	BufReader::with_capacity(1 << 16, output).lines()
}

fn program(path: &Path) -> Command {
	let mut command = Command::new(path);
	// An agent that started this runner must not lend its own session to another one.
	for name in [
		"CLAUDECODE",
		"CLAUDE_CODE_CHILD_NOTES_DIR",
		"CLAUDE_CODE_CHILD_SESSION",
		"CLAUDE_CODE_ENTRYPOINT",
		"CLAUDE_CODE_MESSAGING_SOCKET",
		"CLAUDE_CODE_MESSAGING_TOKEN",
		"CLAUDE_CODE_SESSION_ID",
	] {
		command.env_remove(name);
	}
	// The person can hand these to `token_command` alone.
	for (name, _) in std::env::vars_os().filter(|(name, _)| name.as_encoded_bytes().starts_with(b"GUILD_")) {
		command.env_remove(name);
	}
	command
}
