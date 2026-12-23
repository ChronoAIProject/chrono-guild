//! Codex through its app server, because only that takes a text in the middle of a turn.

use std::collections::VecDeque;

use guild_client::contract::{common::Usage, work::LogKind};
use serde_json::{Value, json};
use tokio::{
	io::{AsyncWriteExt, BufReader, Lines},
	process::{ChildStdin, ChildStdout, Command},
	sync::mpsc,
};

use super::{Said, Start, program};
use crate::settings::Access;

pub fn command(start: &Start) -> Command {
	let mut command = program(&start.programs.codex);
	command.arg("app-server");
	command
}

/// How the session begins.
pub struct Begin {
	session: Option<String>,
	settings: Value,
}

impl Begin {
	pub fn new(start: &Start) -> Self {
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
			"config": { "projects": { folder.to_string_lossy(): { "trust_level": "untrusted" } }, "mcp_servers": { "guild": {
				"url": start.tools.url,
				"http_headers": { "Authorization": format!("Bearer {}", start.tools.token) },
				"default_tools_approval_mode": "approve",
				"tool_timeout_sec": 120,
			} } },
		});
		Self { session: start.session.clone(), settings }
	}
}

/// What an answer from the server is about.
#[derive(Clone, Copy, PartialEq)]
enum Asked {
	Initialize,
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
	};
	let client = json!({ "clientInfo": { "name": "guild-runner", "version": env!("CARGO_PKG_VERSION") } });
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
				let mut settings = self.begin.settings.clone();
				match self.begin.session.take() {
					Some(session) => {
						settings["threadId"] = session.into();
						self.ask(Asked::Resume, "thread/resume", settings).await
					}
					None => self.ask(Asked::Start, "thread/start", settings).await,
				}
			}
			// The session is gone, for example because another machine had it.
			(Asked::Resume, Some(_)) => {
				let settings = self.begin.settings.clone();
				self.ask(Asked::Start, "thread/start", settings).await
			}
			(Asked::Resume | Asked::Start, None) => {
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
			(Asked::Initialize | Asked::Start | Asked::Turn(_), Some(error)) => {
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
				let total = &params["tokenUsage"]["total"];
				let count = |name| total[name].as_u64().unwrap_or_default();
				let (input_tokens, output_tokens) = (count("inputTokens"), count("outputTokens"));
				said.push(Said::Used(Usage { input_tokens, output_tokens, spend_micros: 0 }));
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
