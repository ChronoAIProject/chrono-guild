//! A stand-in for the models of Claude Code and Codex. It tells each agent to run some commands and then to finish.

use std::sync::{Arc, Mutex};

use axum::{Json, Router, extract::State, http::HeaderMap, response::IntoResponse, routing};
use serde_json::{Value, json};

use super::Outcome;

/// One question, as text, and the key or token that came with it.
#[derive(Clone)]
pub struct Question {
	pub key: String,
	pub body: String,
}

#[derive(Clone)]
pub struct Model {
	pub url: String,
	commands: &'static [&'static str],
	questions: Arc<Mutex<Vec<Question>>>,
}

enum Say {
	Run(&'static str),
	Finish,
	Done,
}

impl Model {
	pub async fn start(commands: &'static [&'static str]) -> Outcome<Self> {
		let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
		let url = format!("http://{}", listener.local_addr()?);
		let model = Self { url, commands, questions: Arc::default() };
		let routes = Router::new()
			.route("/v1/messages", routing::post(claude))
			.route("/v1/responses", routing::post(codex))
			.layer(axum::extract::DefaultBodyLimit::disable())
			.with_state(model.clone());
		tokio::spawn(async move { axum::serve(listener, routes).await });
		Ok(model)
	}

	pub fn questions(&self) -> Vec<Question> {
		self.questions.lock().unwrap().clone()
	}

	/// `done` says how many calls have an answer.
	fn answer(&self, headers: &HeaderMap, body: &Value, shell: &str, done: usize) -> Say {
		let key = headers.get("authorization").and_then(|value| value.to_str().ok()).unwrap_or_default();
		let key = key.trim_start_matches("Bearer ").to_owned();
		self.questions.lock().unwrap().push(Question { key, body: body.to_string() });
		// Both programs also ask for other things, such as a title.
		if !list(&body["tools"]).any(|tool| tool["name"] == shell) {
			return Say::Done;
		}
		match self.commands.get(done) {
			Some(command) => Say::Run(command),
			None if done == self.commands.len() => Say::Finish,
			None => Say::Done,
		}
	}
}

fn events(all: Vec<Value>) -> impl IntoResponse {
	let line = |event: Value| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap());
	([("content-type", "text/event-stream")], all.into_iter().map(line).collect::<String>())
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
	value.as_array().into_iter().flatten()
}

async fn claude(State(model): State<Model>, headers: HeaderMap, Json(body): Json<Value>) -> impl IntoResponse {
	let parts = list(&body["messages"]).flat_map(|message| list(&message["content"]));
	let done = parts.filter(|part| part["type"] == "tool_result").count();
	let call = |name: &str, input: Value| {
		let block = json!({ "type": "tool_use", "id": format!("toolu_{done}"), "name": name, "input": {} });
		(block, json!({ "type": "input_json_delta", "partial_json": input.to_string() }), "tool_use")
	};
	let (block, delta, why) = match model.answer(&headers, &body, "Bash", done) {
		Say::Run(command) => call("Bash", json!({ "command": command, "description": "d" })),
		Say::Finish => call("mcp__guild__finish", json!({ "summary": "Finished" })),
		Say::Done => {
			(json!({ "type": "text", "text": "" }), json!({ "type": "text_delta", "text": "Done" }), "end_turn")
		}
	};
	let usage = json!({ "input_tokens": 1, "output_tokens": 1 });
	let message = json!({
		"id": "msg", "type": "message", "role": "assistant", "model": body["model"], "content": [],
		"stop_reason": null, "stop_sequence": null, "usage": usage,
	});
	events(vec![
		json!({ "type": "message_start", "message": message }),
		json!({ "type": "content_block_start", "index": 0, "content_block": block }),
		json!({ "type": "content_block_delta", "index": 0, "delta": delta }),
		json!({ "type": "content_block_stop", "index": 0 }),
		json!({ "type": "message_delta", "delta": { "stop_reason": why, "stop_sequence": null }, "usage": usage }),
		json!({ "type": "message_stop" }),
	])
}

async fn codex(State(model): State<Model>, headers: HeaderMap, Json(body): Json<Value>) -> impl IntoResponse {
	let done = list(&body["input"]).filter(|item| item["type"] == "function_call_output").count();
	let call = |name: &str, arguments: Value| {
		let (id, call) = (format!("fc_{done}"), format!("call_{done}"));
		json!({ "type": "function_call", "id": id, "call_id": call, "name": name, "arguments": arguments.to_string() })
	};
	let item = match model.answer(&headers, &body, "exec_command", done) {
		Say::Run(command) => call("exec_command", json!({ "cmd": command })),
		Say::Finish => {
			let mut finish = call("finish", json!({ "summary": "Finished" }));
			finish["namespace"] = "mcp__guild".into();
			finish
		}
		Say::Done => json!({
			"type": "message", "id": "m", "role": "assistant", "content": [{ "type": "output_text", "text": "Done" }],
		}),
	};
	let usage = json!({ "input_tokens": 1, "output_tokens": 1, "total_tokens": 2 });
	events(vec![
		json!({ "type": "response.created", "response": { "id": "r" } }),
		json!({ "type": "response.output_item.done", "output_index": 0, "item": item }),
		json!({ "type": "response.completed", "response": { "id": "r", "output": [], "usage": usage } }),
	])
}
