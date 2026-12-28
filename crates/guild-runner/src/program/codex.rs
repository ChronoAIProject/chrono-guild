//! Codex through its app server, because only that takes a text in the middle of a turn.

use std::{
	collections::{BTreeMap, BTreeSet, VecDeque},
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

use super::{Own, Said, Start, hidden, program, skills, theirs};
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

/// The name of what the runner allows a session, among those in the settings of Codex.
const LIMITS: &str = "guild-runner";
/// The first Codex that takes limits by their name.
const TAKES_LIMITS: (u32, u32) = (0, 134);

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
	/// What it has used, as far as the runner knows. Codex says it too, but not for each session.
	used: Option<Usage>,
	settings: Value,
	/// Whether the skills of the user count.
	personal: bool,
	/// Where the settings say that the agent has skills of its own.
	root: Option<PathBuf>,
	/// The folder of each one.
	own: BTreeSet<PathBuf>,
	access: Access,
	/// What commands cannot read, if they do not have all that the user has.
	hidden: Option<BTreeSet<PathBuf>>,
	/// Whether the settings ask for it. Otherwise the sign-ins are hidden only if this Codex can do it.
	must_hide: bool,
}

/// Commands need neither of the two sign-ins.
fn hide(start: &Start, own: &Own) -> Result<Option<BTreeSet<PathBuf>>, Failure> {
	let personal = start.agent.personal_settings;
	// While something is hidden, Codex lets no command out of its sandbox, also none that the user's rules allow.
	if start.agent.access == Access::Full || personal && start.agent.hidden.is_empty() {
		return Ok(None);
	}
	let usual = sign_in();
	let home = if personal { theirs("CODEX_HOME", ".codex") } else { start.known.codex(start.id) };
	let mut hidden = vec![start.known.sign_in(), home.join("auth.json")];
	// It has more of the user in it, and an agent with a home of its own needs nothing from there.
	hidden.extend(usual.parent().filter(|_| !personal).map(Into::into));
	hidden.retain(|path| path.exists());
	hidden.extend_from_slice(&start.agent.hidden);
	let mut needed = vec![start.folder.into(), own.temporary(), home];
	needed.extend([&start.agent.repository, &start.agent.skills].into_iter().flatten().cloned());
	hidden::beside(&hidden, &needed, &start.programs.codex).map(Some)
}

impl Begin {
	pub fn new(start: &Start, own: &Own) -> Result<Self, Failure> {
		// The files in the folder can come from another agent, and Codex trusts a folder that it may change.
		// Settings in there could then start programs.
		let folder = start.folder.canonicalize().unwrap_or(start.folder.into());
		let settings = json!({
			"cwd": start.folder,
			"model": start.agent.model,
			"approvalPolicy": "never",
			"developerInstructions": start.instructions,
			// The path leaves servers in `arguments` as they are.
			"config": { "projects": { folder.to_string_lossy(): { "trust_level": "untrusted" } }, "mcp_servers.guild": {
				"url": start.tools.url,
				"http_headers": { "Authorization": format!("Bearer {}", start.tools.token) },
				"default_tools_approval_mode": "approve",
				"tool_timeout_sec": 120,
			} },
		});
		let hidden = hide(start, own)?;
		let own = skills(start.agent)?.into_values().collect();
		Ok(Self {
			session: start.session.clone(),
			used: start.session_used,
			settings,
			personal: start.agent.personal_settings,
			root: start.agent.skills.clone(),
			own,
			access: start.agent.access,
			hidden,
			must_hide: !start.agent.hidden.is_empty(),
		})
	}

	/// Chooses the sandbox. `about` is what Codex says about itself, such as `guild-runner/0.180.0 (Mac OS)`.
	fn choose_sandbox(&mut self, about: &Value) -> Result<(), String> {
		let version = about["userAgent"].as_str().and_then(|text| text.split_once('/')).map(|(_, rest)| rest);
		let mut numbers = version.unwrap_or_default().split('.').map_while(|part| part.parse().ok());
		let old = numbers.next().zip(numbers.next()).is_some_and(|version| version < TAKES_LIMITS);
		let (first, second) = TAKES_LIMITS;
		if self.hidden.is_some() {
			if !old {
				self.settings["permissions"] = LIMITS.into();
				return Ok(());
			}
			if self.must_hide {
				return Err(format!("This Codex cannot hide files. Version {first}.{second} and later can"));
			}
			tracing::warn!("this Codex lets agents read your sign-ins. Version {first}.{second} and later hides them");
		}
		let sandbox = match self.access {
			Access::Read => "read-only",
			Access::Edit => "workspace-write",
			Access::Full => "danger-full-access",
		};
		self.settings["sandbox"] = sandbox.into();
		Ok(())
	}

	/// Whether the session has limits with a name.
	fn is_limited(&self) -> bool {
		self.settings["permissions"] == LIMITS
	}

	/// Without `sandbox`, Codex does not look at what the settings say about it, so they are taken over here.
	fn limit(&mut self, theirs: &Value) {
		let mut files: BTreeMap<_, _> =
			self.hidden.iter().flatten().map(|path| (path.to_string_lossy(), "deny")).collect();
		let limits = if self.access == Access::Edit {
			// This folder belongs to everybody.
			files.insert(":slash_tmp".into(), "read");
			if theirs["exclude_tmpdir_env_var"] == true {
				files.insert(":tmpdir".into(), "read");
			}
			let more = theirs["writable_roots"].as_array().into_iter().flatten().filter_map(Value::as_str);
			json!({
				"extends": ":workspace",
				"filesystem": files,
				"workspace_roots": more.map(|path| (path, true)).collect::<BTreeMap<_, _>>(),
				"network": { "enabled": theirs["network_access"] == true },
			})
		} else {
			json!({ "extends": ":read-only", "filesystem": files })
		};
		self.settings["config"][format!("permissions.{LIMITS}")] = limits;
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
	/// The settings of Codex, for what they say about its sandbox.
	Settings,
	/// To begin a session, or to go on with one.
	Open,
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
	// Codex counts limits with a name among its experiments.
	let client = json!({
		"clientInfo": { "name": "guild-runner", "version": env!("CARGO_PKG_VERSION") },
		"capabilities": { "experimentalApi": true },
	});
	let mut going = server.ask(Asked::Initialize, "initialize", client).await;
	while going.is_some() {
		tokio::select! {
			text = texts.recv() => {
				let Some(text) = text else { return };
				server.waiting.push_back(text);
				going = server.go_on().await;
			}
			line = output.next_line() => {
				let Ok(Some(line)) = line else { return };
				let Ok(message) = serde_json::from_str(&line) else { continue };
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

	/// Nobody reads the history that Codex would put into its answer, and it can be long. But without it, Codex does not
	/// say what an older session has used, so the runner has to know.
	async fn open(&mut self) -> Option<()> {
		let mut settings = self.begin.settings.clone();
		let Some(session) = &self.begin.session else {
			return self.ask(Asked::Open, "thread/start", settings).await;
		};
		settings["threadId"] = session.as_str().into();
		if self.begin.used.is_some() {
			settings["excludeTurns"] = true.into();
		}
		self.ask(Asked::Open, "thread/resume", settings).await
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
				if let Err(why) = self.begin.choose_sandbox(&message["result"]) {
					said.push(Said::Turn(Err(why)));
					return None;
				}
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
				if self.begin.is_limited() {
					return self
						.ask(Asked::Settings, "config/read", json!({ "cwd": self.begin.settings["cwd"] }))
						.await;
				}
				self.open().await
			}
			(Asked::Settings, None) => {
				self.begin.limit(&message["result"]["config"]["sandbox_workspace_write"]);
				self.open().await
			}
			(Asked::Open, None) => {
				if self.begin.is_limited() && message["result"]["activePermissionProfile"]["id"] != LIMITS {
					said.push(Said::Turn(Err("Codex did not take the limits for this agent".into())));
					return None;
				}
				let thread = message["result"]["thread"]["id"].as_str()?.to_owned();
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
			(Asked::Initialize | Asked::Skills | Asked::Settings | Asked::Open | Asked::Turn(_), Some(error)) => {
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
				// It is the sum over the session. Codex also says it when it goes on with one, before any turn, but not for
				// a session of an older Codex without its history. And it says it once more when a limit stops a turn.
				let (total, last) = (used("total"), used("last"));
				let of_an_earlier_turn = params["turnId"].as_str() != self.turn.as_deref();
				let known = self.begin.used.unwrap_or(less(total, last));
				let first = if of_an_earlier_turn { total } else { known };
				said.push(Said::Used(less(total, *self.before.get_or_insert(first))));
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

	#[test]
	fn a_codex_that_cannot_hide_files_is_refused_only_if_it_has_to() {
		let chosen = |version: &str, access, hides: bool, must_hide| {
			let mut begin = Begin {
				session: None,
				used: None,
				settings: json!({}),
				personal: false,
				root: None,
				own: BTreeSet::new(),
				access,
				hidden: hides.then(BTreeSet::new),
				must_hide,
			};
			let about = json!({ "userAgent": format!("guild-runner/{version} (Mac OS 27.2.1; arm64)") });
			begin.choose_sandbox(&about).map(|()| begin.settings)
		};
		let sandbox = |name: &str| Ok(json!({ "sandbox": name }));
		for new in ["0.134.0", "0.180.0-alpha.1", "1.0.0", "of-a-name-that-nobody-knows"] {
			for must_hide in [false, true] {
				assert_eq!(chosen(new, Access::Read, true, must_hide), Ok(json!({ "permissions": LIMITS })), "{new}");
			}
			assert_eq!(chosen(new, Access::Edit, false, false), sandbox("workspace-write"), "{new}");
		}
		for old in ["0.133.9", "0.99.0"] {
			assert_eq!(chosen(old, Access::Read, true, false), sandbox("read-only"), "{old}");
			assert!(chosen(old, Access::Read, true, true).unwrap_err().contains("0.134"), "{old}");
			assert_eq!(chosen(old, Access::Full, false, false), sandbox("danger-full-access"), "{old}");
		}
	}
}
