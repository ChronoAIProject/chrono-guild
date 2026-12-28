//! Codex through its app server, because only that takes a text in the middle of a turn.

use std::{
	collections::{BTreeSet, VecDeque},
	fs, io,
	os::unix::fs::symlink,
	path::{Path, PathBuf},
};

use guild_client::contract::{common::Usage, work::LogKind};
use serde_json::{Value, json};
use tokio::{
	io::{AsyncWriteExt, BufReader, Lines},
	process::{ChildStdin, ChildStdout, Command},
	sync::mpsc,
};

use super::{Said, Start, program, skills, theirs};
use crate::{
	settings::{Access, Failure},
	state,
};

pub fn command(start: &Start) -> Result<Command, Failure> {
	let mut command = program(&start.programs.codex);
	command.arg("app-server");
	// Its sandbox lets commands write to `TMPDIR`, which is the agent's own, and otherwise also to this folder of
	// everybody.
	command.args(["-c", "sandbox_workspace_write.exclude_slash_tmp=true"]);
	if !start.agent.personal_settings {
		let home = start.known.codex(start.id);
		prepare(&home, &sign_in())?;
		command.env("CODEX_HOME", home);
		// The first two come with the user's account. The third would also list skills that appear in the folder
		// while the agent works, and it says only their names. So `choose_skills` lists those of the agent.
		for off in ["features.apps", "features.plugins", "skills.include_instructions"] {
			command.arg("-c").arg(format!("{off}=false"));
		}
	}
	Ok(command)
}

/// Where the user is signed in.
fn sign_in() -> PathBuf {
	theirs("CODEX_HOME", ".codex").join("auth.json")
}

/// Codex reads everything personal from its home, so the agent has one of its own. Only the sign-in is the user's.
/// Codex stores a renewed one where the link points, so the user stays signed in too.
fn prepare(home: &Path, sign_in: &Path) -> io::Result<()> {
	state::private(home)?;
	let link = home.join("auth.json");
	match fs::read_link(&link) {
		Ok(to) if to == sign_in => return Ok(()),
		Ok(_) => state::remove(&link)?,
		Err(error) if error.kind() == io::ErrorKind::NotFound => {}
		// No link, so the agent has a sign-in of its own.
		Err(error) if error.kind() == io::ErrorKind::InvalidInput => return Ok(()),
		Err(error) => return Err(error),
	}
	match symlink(sign_in, &link) {
		// Another run of the agent was faster.
		Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
		done => done,
	}
}

pub fn brings_in() -> String {
	format!(
		"Codex gets your personal settings from {}: AGENTS.md, config.toml with its MCP servers, rules, skills, agents, \
		 plugins, hooks and memories. It also gets your skills in ~/.agents and the apps of your ChatGPT account",
		theirs("CODEX_HOME", ".codex").display()
	)
}

pub fn no_sign_in() -> Option<String> {
	let file = sign_in();
	(!file.exists()).then(|| {
		format!(
			"Codex finds no sign-in in {}. If you use `codex login`, let Codex keep it in this file, with \
			 `cli_auth_credentials_store = \"file\"`",
			file.display()
		)
	})
}

/// How the session begins.
pub struct Begin {
	session: Option<String>,
	/// The last sum that Codex named for it before this process.
	session_used: Option<Usage>,
	knows_sum: bool,
	settings: Value,
	/// Whether the skills of the user count.
	personal: bool,
	/// Where the settings say that the agent has skills of its own.
	root: Option<PathBuf>,
	/// The folder of each one.
	own: BTreeSet<PathBuf>,
}

impl Begin {
	pub fn new(start: &Start) -> Result<Self, Failure> {
		// The files in the folder can come from another agent, and Codex trusts a folder that it may change.
		// Settings in there could then start programs.
		let folder = start.folder.canonicalize().unwrap_or(start.folder.into());
		let settings = json!({
			"cwd": start.folder,
			"model": start.agent.model,
			"approvalPolicy": "never",
			"sandbox": match start.agent.access {
				Access::Read => "read-only",
				Access::Edit => "workspace-write",
				Access::Full => "danger-full-access",
			},
			"developerInstructions": start.instructions,
			// The path leaves servers in `arguments` as they are.
			"config": { "projects": { folder.to_string_lossy(): { "trust_level": "untrusted" } }, "mcp_servers.guild": {
				"url": start.tools.url,
				"http_headers": { "Authorization": format!("Bearer {}", start.tools.token) },
				"default_tools_approval_mode": "approve",
				"tool_timeout_sec": 120,
			} },
		});
		let own = skills(start.agent)?.into_values().collect();
		Ok(Self {
			session: start.session.clone(),
			session_used: start.session_used,
			knows_sum: start.knows_sum,
			settings,
			personal: start.agent.personal_settings,
			root: start.agent.skills.clone(),
			own,
		})
	}

	/// Whether a file that Codex names belongs to one of the agent's own skills.
	fn is_own(&self, skill: &Value) -> bool {
		let file = skill["path"].as_str().and_then(|path| Path::new(path).canonicalize().ok());
		file.as_deref().and_then(Path::parent).is_some_and(|folder| self.own.contains(folder))
	}

	/// Codex loads skills from the folder although it does not trust it, and from the user's `~/.agents` whatever its
	/// home is. A text that names one of them would bring it in.
	fn choose_skills(&mut self, listed: &Value) {
		let each = |what| listed["data"].as_array().into_iter().flatten().filter_map(move |of| of[what].as_array());
		for error in each("errors").flatten().filter(|error| self.is_own(error)) {
			tracing::warn!(path = %error["path"], why = %error["message"], "Codex cannot read this skill");
		}
		let (own, others): (Vec<_>, Vec<_>) = each("skills").flatten().partition(|skill| self.is_own(skill));
		let off = others.into_iter().filter(|skill| match skill["scope"].as_str() {
			Some("system" | "admin") => false,
			Some("user") => !self.personal,
			_ => true,
		});
		let off: Vec<_> = off.map(|skill| json!({ "path": skill["path"], "enabled": false })).collect();
		if !own.is_empty() {
			let mut told = self.settings["developerInstructions"].as_str().unwrap_or_default().to_owned();
			told += "\n\nYou have these skills. If what you do fits the description of one, read its file completely \
				before you begin, and do what it says. Paths in it start at its folder.\n";
			for skill in own {
				let [name, about, path] =
					["name", "description", "path"].map(|of| skill[of].as_str().unwrap_or_default());
				let about: Vec<_> = about.split_whitespace().collect();
				told += &format!("\n- `{name}`: {} The file is {path}", about.join(" "));
			}
			self.settings["developerInstructions"] = told.into();
		}
		self.settings["config"]["skills.config"] = off.into();
	}
}

/// What an answer from the server is about.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
	Initialize,
	/// To take the agent's own skills.
	Take,
	Skills,
	Resume,
	Start,
	/// With so many texts.
	Turn(usize),
	Steer,
}

struct Server {
	input: ChildStdin,
	begin: Begin,
	asked: Vec<Asked>,
	thread: Option<String>,
	turn: Option<String>,
	/// A turn was asked for and has not begun.
	starting: bool,
	/// Texts that the server has not taken.
	waiting: VecDeque<String>,
	steering: Option<String>,
	took: usize,
	last: String,
	/// What the session had used before this process, once Codex has named a sum.
	before: Option<Usage>,
}

pub async fn drive(
	input: ChildStdin,
	mut output: Lines<BufReader<ChildStdout>>,
	mut texts: mpsc::UnboundedReceiver<String>,
	say: mpsc::Sender<Said>,
	begin: Begin,
) {
	let mut server = Server {
		input,
		begin,
		asked: vec![],
		thread: None,
		turn: None,
		starting: false,
		waiting: VecDeque::new(),
		steering: None,
		took: 0,
		last: String::new(),
		before: None,
	};
	let client = json!({ "clientInfo": { "name": "guild-runner", "version": env!("CARGO_PKG_VERSION") } });
	let mut going = server.ask(Asked::Initialize, "initialize", client).await;
	// Whether the last line was whole. The end of the program can cut it off.
	let mut whole = true;
	while going.is_some() {
		tokio::select! {
			// After the last text, the output is still read to its end.
			Some(text) = texts.recv() => {
				server.waiting.push_back(text);
				going = server.go_on().await;
			}
			line = output.next_line() => {
				let Ok(line) = line else { return };
				let Some(line) = line else {
					// In the middle of a turn, Codex can have counted a request that it did not say any more.
					if whole && server.turn.is_none() && !server.starting {
						let _ = say.send(Said::All).await;
					}
					return;
				};
				let message = serde_json::from_str(&line);
				whole = message.is_ok();
				let Ok(message) = message else { continue };
				let mut said = vec![];
				going = server.read(message, &mut said).await;
				for said in said {
					if say.send(said).await.is_err() {
						return;
					}
				}
			}
		}
	}
}

impl Server {
	async fn write(&mut self, message: Value) -> Option<()> {
		self.input.write_all(format!("{message}\n").as_bytes()).await.ok()
	}

	async fn ask(&mut self, what: Asked, method: &str, params: Value) -> Option<()> {
		self.asked.push(what);
		self.write(json!({ "id": self.asked.len() - 1, "method": method, "params": params })).await
	}

	async fn list_skills(&mut self) -> Option<()> {
		let here = json!({ "cwds": [self.begin.settings["cwd"]] });
		self.ask(Asked::Skills, "skills/list", here).await
	}

	/// The runner reads only the id from the answer, so Codex need not load the history of the session into it. Codex
	/// can then also leave out what the session has used.
	async fn resume(&mut self, session: String, without_history: bool) -> Option<()> {
		let mut settings = self.begin.settings.clone();
		settings["threadId"] = session.into();
		if without_history {
			settings["excludeTurns"] = true.into();
		}
		self.ask(Asked::Resume, "thread/resume", settings).await
	}

	/// Hands over what waits, to the turn that is running or to a new one.
	async fn go_on(&mut self) -> Option<()> {
		let Some(thread) = self.thread.clone() else { return Some(()) };
		if self.starting || self.steering.is_some() || self.waiting.is_empty() {
			return Some(());
		}
		let input = |text: &str| json!({ "type": "text", "text": text });
		if let Some(turn) = self.turn.clone() {
			let text = self.waiting.pop_front().expect("it is not empty");
			let params = json!({ "threadId": thread, "expectedTurnId": turn, "input": [input(&text)] });
			self.steering = Some(text);
			return self.ask(Asked::Steer, "turn/steer", params).await;
		}
		let texts: Vec<_> = self.waiting.drain(..).collect();
		self.starting = true;
		let params = json!({ "threadId": thread, "input": texts.iter().map(|text| input(text)).collect::<Vec<_>>() });
		self.ask(Asked::Turn(texts.len()), "turn/start", params).await
	}

	async fn read(&mut self, message: Value, said: &mut Vec<Said>) -> Option<()> {
		match (message["method"].as_str(), message.get("id")) {
			(Some(method), Some(id)) => {
				// It asks for a permission, and nobody is here to give one.
				let answer = match method {
					"item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
						json!({ "id": id, "result": { "decision": "decline" } })
					}
					_ => json!({ "id": id, "error": { "code": -32601, "message": "nobody is here to answer" } }),
				};
				self.write(answer).await
			}
			(Some(method), None) => self.notice(method, &message["params"], said).await,
			(None, _) => {
				let asked = message["id"].as_u64().and_then(|id| self.asked.get(id as usize).copied());
				self.answer(asked?, &message, said).await
			}
		}
	}

	async fn answer(&mut self, asked: Asked, message: &Value, said: &mut Vec<Said>) -> Option<()> {
		let error = message.get("error").map(|error| error["message"].as_str().unwrap_or("it failed").to_owned());
		match (asked, error) {
			(Asked::Initialize, None) => {
				self.write(json!({ "method": "initialized" })).await?;
				match &self.begin.root {
					Some(root) => {
						let roots = json!({ "extraRoots": [root] });
						self.ask(Asked::Take, "skills/extraRoots/set", roots).await
					}
					None => self.list_skills().await,
				}
			}
			(Asked::Take, None) => self.list_skills().await,
			(Asked::Take, Some(error)) => {
				let error: String = error.chars().take(100).collect();
				let why = format!("This Codex takes no folder with skills. A newer one may do it. It says: {error}");
				said.push(Said::Turn(Err(why)));
				None
			}
			(Asked::Skills, None) => {
				self.begin.choose_skills(&message["result"]);
				match self.begin.session.clone() {
					// If the runner does not know the sum for certain, this once Codex has to say it.
					Some(session) => self.resume(session, self.begin.knows_sum).await,
					None => self.ask(Asked::Start, "thread/start", self.begin.settings.clone()).await,
				}
			}
			// An older Codex may refuse what it does not know. The session is taken, so this happens once.
			(Asked::Resume, Some(error)) if error.contains("excludeTurns") && self.begin.session.is_some() => {
				let session = self.begin.session.take()?;
				self.resume(session, false).await
			}
			(Asked::Resume | Asked::Start, None) => {
				let thread = message["result"]["thread"]["id"].as_str()?.to_owned();
				if asked == Asked::Start {
					said.push(Said::New);
				}
				said.push(Said::Session(thread.clone()));
				self.thread = Some(thread);
				self.go_on().await
			}
			(Asked::Turn(texts), None) => {
				self.starting = false;
				self.turn = message["result"]["turn"]["id"].as_str().map(Into::into);
				self.took += texts;
				said.push(Said::Took(self.took));
				self.go_on().await
			}
			(Asked::Steer, None) => {
				self.steering = None;
				self.took += 1;
				said.push(Said::Took(self.took));
				self.go_on().await
			}
			(Asked::Steer, Some(_)) => {
				// The turn was over by then. The text starts the next one.
				self.waiting.extend(self.steering.take());
				self.waiting.rotate_right(1);
				if self.turn.is_none() { self.go_on().await } else { Some(()) }
			}
			(Asked::Initialize | Asked::Skills | Asked::Resume | Asked::Start | Asked::Turn(_), Some(error)) => {
				said.push(Said::Turn(Err(error)));
				None
			}
		}
	}

	async fn notice(&mut self, method: &str, params: &Value, said: &mut Vec<Said>) -> Option<()> {
		// Agents that Codex starts itself have threads of their own.
		if params["threadId"].as_str().is_some_and(|thread| Some(thread) != self.thread.as_deref()) {
			return Some(());
		}
		match method {
			"thread/tokenUsage/updated" => {
				let count = |what: &str, name: &str| params["tokenUsage"][what][name].as_u64().unwrap_or_default();
				let used = |what| Usage {
					input_tokens: count(what, "inputTokens"),
					output_tokens: count(what, "outputTokens"),
					spend_micros: 0,
				};
				// It is the sum over the session. What is above the sum that the runner knows belongs to this run, also
				// if the runner died before it read that. If it knows none, Codex says the old sum before any turn.
				let (total, last) = (used("total"), used("last"));
				let of_an_earlier_turn = params["turnId"].as_str() != self.turn.as_deref();
				let old = if of_an_earlier_turn { total } else { less(total, last) };
				let first = self.begin.session_used.unwrap_or(old);
				let process = less(total, *self.before.get_or_insert(first));
				said.push(Said::Used { process, session: Some(total) });
			}
			"item/started" | "item/completed" => {
				if params["item"]["type"] == "agentMessage" && method == "item/completed" {
					self.last = params["item"]["text"].as_str().unwrap_or_default().into();
				}
				said.extend(line(&params["item"], method == "item/completed"));
			}
			"error" => {
				let text = params["error"]["message"].as_str().unwrap_or("Codex reported an error").to_owned();
				said.push(Said::Line { kind: LogKind::Error, text, tool: None });
			}
			"turn/completed" => {
				self.turn = None;
				let turn = &params["turn"];
				let error = turn["error"]["message"].as_str();
				said.push(Said::Turn(match (turn["status"].as_str(), error) {
					(Some("completed"), _) => Ok(std::mem::take(&mut self.last)),
					(status, error) => Err(error.or(status).unwrap_or("the turn failed").into()),
				}));
				return self.go_on().await;
			}
			_ => {}
		}
		Some(())
	}
}

fn less(all: Usage, part: Usage) -> Usage {
	Usage {
		input_tokens: all.input_tokens.saturating_sub(part.input_tokens),
		output_tokens: all.output_tokens.saturating_sub(part.output_tokens),
		spend_micros: 0,
	}
}

fn line(item: &Value, completed: bool) -> Option<Said> {
	let text = |name: &str| item[name].as_str().unwrap_or_default().to_owned();
	let failed = item["status"] == "failed" || item["status"] == "declined";
	let result = if failed { LogKind::Error } else { LogKind::ToolResult };
	let (kind, text, tool) = match (item["type"].as_str()?, completed) {
		("agentMessage", true) => (LogKind::Message, text("text"), None),
		("commandExecution", false) => (LogKind::ToolCall, text("command"), Some("command".into())),
		("commandExecution", true) => (result, text("aggregatedOutput"), Some("command".into())),
		("fileChange", true) => {
			let paths = item["changes"].as_array().into_iter().flatten().filter_map(|change| change["path"].as_str());
			(result, paths.collect::<Vec<_>>().join("\n"), Some("change files".into()))
		}
		("mcpToolCall", false) => (LogKind::ToolCall, item["arguments"].to_string(), Some(text("tool"))),
		("mcpToolCall", true) => {
			let answer = if item["error"].is_null() { &item["result"] } else { &item["error"] };
			(result, answer.to_string(), Some(text("tool")))
		}
		("webSearch", true) => (LogKind::ToolCall, text("query"), Some("web search".into())),
		_ => return None,
	};
	Some(Said::Line { kind, text, tool })
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_agent_gets_the_sign_in_of_the_user_unless_it_has_its_own() {
		let folder = std::env::temp_dir().join(format!("guild-runner-{}", crate::guild::random()));
		let (home, first, second) = (folder.join("a/b"), folder.join("first"), folder.join("second"));
		let link = home.join("auth.json");
		for sign_in in [&first, &first, &second] {
			prepare(&home, sign_in).unwrap();
			assert_eq!(&fs::read_link(&link).unwrap(), sign_in);
		}
		fs::remove_file(&link).unwrap();
		fs::write(&link, "its own").unwrap();
		prepare(&home, &first).unwrap();
		assert_eq!(fs::read_to_string(&link).unwrap(), "its own");
		fs::remove_dir_all(folder).unwrap();
	}
}
