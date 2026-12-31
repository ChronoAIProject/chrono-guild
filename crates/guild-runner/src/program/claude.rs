//! Claude Code without a screen. It reads and writes one JSON message on each line.

use std::{os::unix::fs::symlink, path::Path};

use guild_client::contract::{
	common::{Usage, plus},
	work::LogKind,
};
use serde_json::{Value, json};
use tokio::{
	io::{AsyncWriteExt, BufReader, Lines},
	process::{ChildStdin, ChildStdout, Command},
	sync::mpsc,
};

use super::{Own, Said, Start, program, skills, theirs};
use crate::{
	settings::{Access, Agent, Failure},
	state,
};

pub fn command(start: &Start, own: &Own) -> Result<Command, Failure> {
	let mut command = program(&start.programs.claude);
	command.args(["--print", "--verbose", "--input-format", "stream-json", "--output-format", "stream-json"]);
	// It repeats a text when the agent gets it, which can be in the middle of a turn.
	command.arg("--replay-user-messages");
	let guild = json!({ "mcpServers": { "guild": {
		"type": "http",
		"url": start.tools.url,
		"headers": { "Authorization": format!("Bearer {}", start.tools.token) },
	} } });
	command.arg("--mcp-config").arg(own.put("servers.json", &guild.to_string())?);
	command.args(["--allowedTools", "mcp__guild"]);
	bring_skills(&mut command, start.agent, &own.0.join("agent"))?;
	// Never those of the folder, because its files can come from another agent. They could allow more and start
	// programs.
	command.args([
		"--setting-sources",
		if start.agent.personal_settings.unwrap_or_default() { "user" } else { "" },
		"--strict-mcp-config",
	]);
	if !start.agent.personal_settings.unwrap_or_default() {
		// It belongs to no source. An agent would read and change what the user's own sessions in this repository
		// remember.
		command.env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1");
	}
	command.args(["--permission-prompts", "none", "--permission-mode"]);
	command.arg(match start.agent.access {
		Access::Read => "default",
		Access::Edit => "acceptEdits",
		Access::Full => "bypassPermissions",
	});
	command.arg("--append-system-prompt-file").arg(own.put("instructions", start.instructions)?);
	if let Some(model) = &start.agent.model {
		command.arg("--model").arg(model);
	}
	if let Some(session) = &start.session {
		command.arg("--resume").arg(session);
	}
	Ok(command)
}

/// Claude Code takes skills from the folder of a plugin. It also starts hooks and servers that it finds there, so this
/// one has links to the skills and nothing else. The agent may read what a skill comes with. A skill that allows
/// commands by itself needs a permission that only `arguments` can give.
fn bring_skills(command: &mut Command, agent: &Agent, plugin: &Path) -> Result<(), Failure> {
	let skills = skills(agent)?;
	if skills.is_empty() {
		return Ok(());
	}
	let links = plugin.join("skills");
	state::private(&links)?;
	command.arg(may_read(plugin));
	for (name, folder) in skills {
		symlink(&folder, links.join(name))?;
		command.arg(may_read(&folder));
	}
	command.arg("--plugin-dir").arg(plugin);
	Ok(())
}

/// A rule for everything in a folder. Two slashes begin a full path.
fn may_read(folder: &Path) -> String {
	let mut rule = "Read(/".to_owned();
	for letter in folder.to_string_lossy().chars() {
		if "\\*?[]".contains(letter) {
			rule.push('\\');
		}
		rule.push(letter);
	}
	rule + "/**)"
}

/// The rules in an agent's `arguments` that let Claude Code do something without a question.
pub fn allowed(arguments: &[String]) -> Vec<&str> {
	let (mut rules, mut listed) = (vec![], false);
	for argument in arguments {
		if argument.starts_with('-') {
			let (name, first) =
				argument.split_once('=').map_or((&**argument, None), |(name, first)| (name, Some(first)));
			listed = ["--allowedTools", "--allowed-tools"].contains(&name);
			rules.extend(first.filter(|_| listed));
		} else if listed {
			rules.push(argument);
		}
	}
	rules
}

pub fn brings_in() -> String {
	format!(
		"Claude Code gets your personal settings from {}: CLAUDE.md, rules, skills, commands, agents, plugins, hooks, \
		 output style, `env`, permission rules, and what it remembers of your own sessions",
		theirs("CLAUDE_CONFIG_DIR", ".claude").display()
	)
}

pub async fn drive(
	mut input: ChildStdin,
	mut output: Lines<BufReader<ChildStdout>>,
	mut texts: mpsc::UnboundedReceiver<String>,
	say: mpsc::Sender<Said>,
	checking: bool,
) {
	if checking {
		let init = json!({"type":"control_request","request_id":"check","request":{"subtype":"initialize"}});
		if input.write_all(format!("{init}\n").as_bytes()).await.is_err() {
			return;
		}
	}
	let mut heard = Heard::default();
	loop {
		tokio::select! {
			text = texts.recv() => {
				let Some(text) = text else { return };
				let message = json!({
					"type": "user",
					"message": { "role": "user", "content": [{ "type": "text", "text": text }] },
				});
				if input.write_all(format!("{message}\n").as_bytes()).await.is_err() {
					return;
				}
			}
			line = output.next_line() => {
				let Ok(Some(line)) = line else { return };
				let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
				if checking && message["type"] == "control_response" && message["response"]["request_id"] == "check" {
					if message["response"]["subtype"] == "success" {
						let _ = say.send(Said::Ready).await;
					}
					return;
				}
				for said in heard.read(&message) {
					if say.send(said).await.is_err() {
						return;
					}
				}
			}
		}
	}
}

#[derive(Default)]
struct Heard {
	took: usize,
	used: Usage,
}

impl Heard {
	fn read(&mut self, message: &Value) -> Vec<Said> {
		match message["type"].as_str() {
			Some("system") if message["subtype"] == "init" => {
				message["session_id"].as_str().map(|id| Said::Session(id.into())).into_iter().collect()
			}
			Some("user") if message["isReplay"] == true => {
				self.took += 1;
				vec![Said::Took(self.took)]
			}
			Some("assistant" | "user") => parts(message).filter_map(line).collect(),
			Some("result") => {
				let usage = &message["usage"];
				let count = |names: &[&str]| names.iter().filter_map(|name| usage[name].as_u64()).fold(0, plus);
				let input = count(&["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]);
				self.used.input_tokens = plus(self.used.input_tokens, input);
				self.used.output_tokens = plus(self.used.output_tokens, count(&["output_tokens"]));
				// This one is already the sum over all turns of the process.
				let spent = message["total_cost_usd"].as_f64().unwrap_or_default();
				self.used.spend_micros = (spent * 1e6).round() as u64;
				let text = message["result"].as_str().unwrap_or_default().to_owned();
				let ended = if message["is_error"] == true || message["subtype"] != "success" {
					let kind = message["subtype"].as_str().unwrap_or("error");
					Err(if text.is_empty() { kind.into() } else { text })
				} else {
					Ok(text)
				};
				vec![Said::Used(self.used), Said::Turn(ended)]
			}
			_ => vec![],
		}
	}
}

fn parts(message: &Value) -> impl Iterator<Item = &Value> {
	message["message"]["content"].as_array().into_iter().flatten()
}

fn line(part: &Value) -> Option<Said> {
	let (kind, text, tool) = match part["type"].as_str()? {
		"text" => (LogKind::Message, part["text"].as_str()?.to_owned(), None),
		"tool_use" => (LogKind::ToolCall, part["input"].to_string(), part["name"].as_str().map(Into::into)),
		"tool_result" => {
			let content = &part["content"];
			let texts = content.as_array().into_iter().flatten().filter_map(|part| part["text"].as_str());
			let text = content.as_str().map_or_else(|| texts.collect::<Vec<_>>().join("\n"), Into::into);
			let kind = if part["is_error"] == true { LogKind::Error } else { LogKind::ToolResult };
			(kind, text, None)
		}
		_ => return None,
	};
	Some(Said::Line { kind, text, tool })
}
