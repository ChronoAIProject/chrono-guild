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
	time::Duration,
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
	prompt::{Job, Voice},
	settings::{self, Failure, Programs},
	state,
	tools::Open,
	work::Machine,
	worktree::Worktree,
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
	pub tools: &'a Open,
	/// Goes on with an earlier session.
	pub session: Option<String>,
	/// What that session has used, if somebody knows.
	pub session_used: Option<Usage>,
}

#[derive(Debug, PartialEq)]
pub enum Said {
	Ready,
	Session(String),
	Line {
		kind: LogKind,
		text: String,
		tool: Option<String>,
	},
	/// By this process so far.
	Used(Usage),
	/// The program has this many of the texts that it was sent.
	Took(usize),
	/// The end of a turn, with the last thing that the agent said, or with what went wrong.
	Turn(Result<String, String>),
}

/// The folder with what one program is started with. No sandbox lets an agent change it, except for the folder inside
/// it for the temporary files of the program.
pub struct Own(PathBuf);

impl Own {
	pub(crate) fn new(known: &state::Folder, tag: &str) -> Result<Self, Failure> {
		let own = Self(known.start(tag));
		state::private(&own.temporary())?;
		Ok(own)
	}

	fn temporary(&self) -> PathBuf {
		self.0.join("tmp")
	}

	/// Everyone on this machine can read the arguments of a program, so what is private goes through a file.
	pub(crate) fn put(&self, name: &str, text: &str) -> Result<PathBuf, Failure> {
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
			settings::Program::Commands => return Err("a commands agent has no model session".into()),
		};
		// An agent can change every file in the folder that this names, so it is never a shared one.
		command.env("TMPDIR", own.temporary()).env(TAG, &tag);
		command.args(start.agent.sign_in_arguments.as_deref().unwrap_or_default());
		command.args(start.agent.arguments.as_deref().unwrap_or_default());
		command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
		let (mut child, mark) = Mark::start(command, start.known, start.folder, tag, false).await?;
		let (tell, texts) = mpsc::unbounded_channel();
		let (say, said) = mpsc::channel(256);
		let input = child.stdin.take().expect("it was asked for");
		let output = lines(child.stdout.take().expect("it was asked for"));
		let mut errors = BufReader::new(child.stderr.take().expect("it was asked for")).split(b'\n');
		let to_log = say.clone();
		tokio::spawn(async move {
			while let Ok(Some(bytes)) = errors.next_segment().await {
				let text = String::from_utf8_lossy(&bytes).into_owned();
				let _ = to_log.send(Said::Line { kind: LogKind::Notice, text, tool: None }).await;
			}
		});
		match start.agent.program {
			settings::Program::Claude => {
				drop(tokio::spawn(claude::drive(input, output, texts, say, start.tools.checking)))
			}
			settings::Program::Codex => drop(tokio::spawn(codex::drive(input, output, texts, say, begin))),
			settings::Program::Commands => unreachable!(),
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

/// Checks initialization in a fresh worktree. Only a real run can confirm that a turn begins.
pub async fn check(machine: &Machine, id: &AgentId, agent: &settings::Agent, until: impl Future<Output = ()>) -> bool {
	let tree = Worktree::new(machine.folder.check(), agent.repository.as_deref(), id.as_str());
	let tools = machine.tools.open(None);
	let instructions = Voice::new().instructions(agent, Job::Work);
	let start = Start {
		programs: &machine.settings.programs,
		known: &machine.folder,
		id,
		agent,
		folder: &tree.path,
		instructions: &instructions,
		tools: &tools,
		session: None,
		session_used: None,
	};
	let ready = match tree.look(&agent.base, None).await {
		Ok(_) => check_start(start, until).await,
		Err(error) => {
			tracing::warn!(%error, "the folder for the check could not be opened");
			false
		}
	};
	if let Err(error) = tree.forget().await {
		tracing::warn!(%error, "the folder for the check stays");
	}
	ready
}

async fn check_start(start: Start<'_>, until: impl Future<Output = ()>) -> bool {
	let kind = start.agent.program;
	let Ok(mut program) = Program::start(start).await else { return false };
	let ready = async {
		while let Some(said) = program.said.recv().await {
			match said {
				Said::Ready => return true,
				Said::Session(_) if kind == settings::Program::Codex => return true,
				Said::Turn(_) => return false,
				_ => {}
			}
		}
		false
	};
	let started = tokio::select! {
		() = until => false,
		result = tokio::time::timeout(Duration::from_secs(30), ready) => result.unwrap_or(false),
	};
	program.end().await;
	started
}

/// What a person should know about an agent before it starts.
pub fn notes(agent: &settings::Agent) -> Result<Vec<String>, Failure> {
	let sign_in = match (agent.program, agent.personal_settings.unwrap_or_default()) {
		(settings::Program::Commands, _) => {
			let executable = |command: &settings::Command| {
				let word = &command.run[0];
				let folder = match (&command.folder, command.checkout) {
					// An empty folder gets its files from the repository at the first checkout.
					(Some(path), settings::Checkout::Runner)
						if path.read_dir().is_ok_and(|mut d| d.next().is_none()) =>
					{
						agent.repository.as_ref()
					}
					(Some(path), _) => Some(path),
					(None, settings::Checkout::Runner) => agent.repository.as_ref(),
					(None, settings::Checkout::Command) => None,
				};
				let file = |path: &Path| {
					let path = if path.is_absolute() {
						path.to_owned()
					} else if let Some(folder) = folder {
						folder.join(path)
					} else {
						// A fresh empty folder, whatever the runner's current folder contains.
						return false;
					};
					path.is_file() && rustix::fs::access(&path, rustix::fs::Access::EXEC_OK).is_ok()
				};
				if word.contains('/') {
					return file(Path::new(word));
				}
				std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|dir| file(&dir.join(word)))
			};
			return Ok(agent
				.commands
				.iter()
				.map(|(name, command)| {
					let word = &command.run[0];
					if executable(command) {
						format!("Command `{name}` runs `{word}`")
					} else {
						format!("Command `{name}`: `{word}` is not an executable file")
					}
				})
				.collect());
		}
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
	without_guild(&mut command);
	command
}

pub fn without_guild(command: &mut Command) {
	// The person can hand these to `token_command` alone.
	for (name, _) in std::env::vars_os().filter(|(name, _)| name.as_encoded_bytes().starts_with(b"GUILD_")) {
		command.env_remove(name);
	}
}
