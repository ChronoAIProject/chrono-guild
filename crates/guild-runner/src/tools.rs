//! What an agent can do in Guild. The program calls these tools over MCP on this machine, and never sees the
//! token of the runner.

use std::{
	collections::HashMap,
	sync::{
		Arc, Mutex,
		atomic::{AtomicBool, Ordering},
	},
	time::Duration,
};

use axum::{
	Json, Router,
	extract::State,
	http::{HeaderMap, StatusCode, header::AUTHORIZATION},
	response::{IntoResponse, Response},
	routing::post,
};
use guild_client::{
	Client, Held,
	contract::{
		ask::*, common::*, error::ErrorCode, ids::*, lifecycle::Status, runtime::AgentQuery, values::*, work::*,
	},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;

use crate::{
	comments, earlier,
	guild::{Guild, NoAnswer, random, within},
	prompt, secrets,
	settings::Failure,
	state::Folder,
};

/// The rest is for what the runner puts beside the values.
const MOST_VALUES: usize = MAX_JSON_BYTES - 1024;
/// JSON readers stop at some depth, and a result is stored and sent inside other JSON.
const DEEPEST_VALUES: usize = 32;

/// How the agent wants to end its turn. The last one counts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Decision {
	Finish {
		summary: String,
		values: Option<Map<String, Value>>,
	},
	Fail {
		reason: String,
		another_try_may_help: bool,
	},
	Wait(WaitFor),
	HandOff {
		to: Assignee,
		note: String,
	},
	Answer(Answer),
	/// It has no answer.
	PassOn(PassAsk),
}

impl Decision {
	/// Whether the work is over with it, so that nobody has to do it again.
	pub fn ends_work(&self) -> bool {
		matches!(self, Self::Finish { .. } | Self::Fail { .. })
	}
}

/// What the agent of a session is there for.
#[derive(Clone, Debug)]
pub enum Task {
	Work(Held),
	Answer(AskKind),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AskKind {
	Question,
	/// About the workspace as a whole.
	Overview,
	Review,
	/// The coordinator chooses the first assignee.
	Routing,
	/// A department leader must name an agent or person.
	Department,
}

/// One session of an agent.
pub struct Desk {
	pub agent: AgentId,
	pub workspace: WorkspaceId,
	/// None for a question about the workspace as a whole.
	pub work_item: Option<WorkItemId>,
	pub task: Task,
	/// The values that the work expected when it began.
	expected: Vec<ExpectedValue>,
	folder: Folder,
	decision: Mutex<Option<Decision>>,
	done: AtomicBool,
	/// Calls that nobody knows the outcome of, by what the agent said.
	open: Mutex<HashMap<String, Pending>>,
}

#[derive(Clone)]
struct Pending {
	key: String,
	part: Option<Arc<Part>>,
}

struct Part {
	body: CreateWorkItem,
	material: Option<&'static str>,
}

impl Desk {
	pub fn new(
		folder: &Folder,
		agent: AgentId,
		workspace: WorkspaceId,
		work_item: Option<WorkItemId>,
		task: Task,
		expected: Vec<ExpectedValue>,
	) -> Arc<Self> {
		let (folder, decision, done, open) =
			(folder.clone(), Mutex::default(), AtomicBool::new(false), Mutex::default());
		Arc::new(Self { agent, workspace, work_item, task, expected, folder, decision, done, open })
	}

	pub fn take(&self) -> Option<Decision> {
		self.decision.lock().expect("nobody panics while it is held").take()
	}

	/// Whether the agent has ended its work and Guild may not know it yet.
	pub fn is_done(&self) -> bool {
		self.done.load(Ordering::Relaxed)
	}

	pub fn heard(&self, decision: Option<&Decision>) {
		self.done.store(decision.is_some_and(Decision::ends_work), Ordering::Relaxed);
	}

	/// What the same session decided before this process started counts, unless it decides again.
	pub fn recall(&self) {
		if let Task::Work(held) = &self.task {
			let earlier = self.folder.decision(&held.run_id);
			self.heard(earlier.as_ref());
			*self.decision.lock().expect("nobody panics while it is held") = earlier;
		}
	}

	/// Guild refused it, or nobody knows of it any more.
	pub fn forget(&self) -> Result<(), Failure> {
		self.take();
		self.heard(None);
		if let Task::Work(held) = &self.task {
			self.folder.done_decision(&held.run_id)?;
		}
		Ok(())
	}

	fn decide(&self, decision: Decision) -> Result<Value, Failure> {
		let mut last = self.decision.lock().expect("nobody panics while it is held");
		if let Task::Work(held) = &self.task {
			self.folder.put_decision(&held.run_id, &decision)?;
		}
		self.heard(Some(&decision));
		*last = Some(decision);
		Ok("Noted. End your turn now, and it takes effect.".into())
	}

	fn client(&self, client: Client) -> Client {
		let client = client.as_agent(&self.agent);
		match &self.task {
			Task::Work(held) => client.during(held),
			Task::Answer(_) => client,
		}
	}
}

type Desks = Arc<Mutex<HashMap<String, Option<Arc<Desk>>>>>;

pub struct Tools {
	guild: Arc<Guild>,
	url: String,
	desks: Desks,
}

/// The tools of a session work until this is dropped.
pub struct Open {
	pub url: String,
	pub token: String,
	pub checking: bool,
	desks: Desks,
}

impl Drop for Open {
	fn drop(&mut self) {
		self.desks.lock().expect("nobody panics while it is held").remove(&self.token);
	}
}

impl Tools {
	pub async fn serve(guild: Arc<Guild>) -> Result<Arc<Self>, Failure> {
		let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
		let url = format!("http://{}/mcp", listener.local_addr()?);
		let tools = Arc::new(Self { guild, url, desks: Desks::default() });
		let router = Router::new().route("/mcp", post(receive)).with_state(tools.clone());
		tokio::spawn(async move { axum::serve(listener, router).await });
		Ok(tools)
	}

	pub fn open(&self, desk: Option<Arc<Desk>>) -> Open {
		let token = random();
		let checking = desk.is_none();
		secrets::remember(&token);
		self.desks.lock().expect("nobody panics while it is held").insert(token.clone(), desk);
		Open { url: self.url.clone(), token, checking, desks: self.desks.clone() }
	}
}

async fn receive(State(tools): State<Arc<Tools>>, headers: HeaderMap, Json(message): Json<Value>) -> Response {
	let token = headers.get(AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "));
	let desk = token.and_then(|token| tools.desks.lock().expect("nobody panics while it is held").get(token).cloned());
	let Some(desk) = desk else { return StatusCode::UNAUTHORIZED.into_response() };
	let Some(id) = message.get("id") else { return StatusCode::ACCEPTED.into_response() };
	let params = &message["params"];
	let result = match message["method"].as_str() {
		Some("initialize") => json!({
			"protocolVersion": params["protocolVersion"],
			"capabilities": { "tools": {} },
			"serverInfo": { "name": "guild", "version": env!("CARGO_PKG_VERSION") },
		}),
		Some("ping") => json!({}),
		Some("tools/list") => json!({ "tools": desk.map_or_else(Vec::new, |desk| offered(&desk.task)) }),
		Some("tools/call") => {
			let Some(desk) = desk else { return StatusCode::FORBIDDEN.into_response() };
			let name = params["name"].as_str().unwrap_or_default();
			let (text, failed) = match call(&tools.guild, &desk, name, &params["arguments"]).await {
				Ok(Value::String(text)) => (text, false),
				Ok(answer) => (answer.to_string(), false),
				Err(error) => (error.to_string(), true),
			};
			json!({ "content": [{ "type": "text", "text": text }], "isError": failed })
		}
		_ => {
			let error = json!({ "code": -32601, "message": "there is no such method" });
			return Json(json!({ "jsonrpc": "2.0", "id": id, "error": error })).into_response();
		}
	};
	Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

fn tool(name: &str, description: &str, fields: Value, required: &[&str]) -> Value {
	json!({ "name": name, "description": description, "inputSchema": {
		"type": "object", "properties": fields, "required": required, "additionalProperties": false,
	} })
}

fn text(description: &str) -> Value {
	json!({ "type": "string", "description": description })
}

fn answer() -> Value {
	tool("answer", "Answer the question.", json!({ "text": text("The answer") }), &["text"])
}

fn list_work() -> Value {
	tool(
		"list_work",
		"List the work items of the workspace with their status, the oldest first. If you may not read the whole workspace, it lists only work that you have or had a part in.",
		json!({
			"status": {
				"enum": ["backlog", "queued", "working", "waiting", "in_review", "completed", "failed", "canceled"],
				"description": "Leave it out for all",
			},
			"about": text("Only the work of an agent, a person or a trigger: an id that begins with `agt_`, `mem_` or `trg_`. If the trigger is for the issues of a repository, `trg_…/7` finds the work of issue 7. Leave it out for all"),
			"next": text("`next` of the last call, if there was one"),
		}),
		&[],
	)
}

fn offered(task: &Task) -> Vec<Value> {
	let who = "An id that begins with `agt_`, `mem_` or `dep_`. `directory` lists them";
	let role = "Only if `to` is a department. Copy the role name from `directory`, including spaces. Then the work goes to whoever has it there or in a department that is led from there";
	let mut tools = vec![
		tool(
			"directory",
			"List the agents, people and departments of this workspace with their ids, and who has which role in a department.",
			json!({ "next": text("`next` of the last call, if there was one. The rest follows then") }),
			&[],
		),
		tool(
			"look",
			"Read a work item with its status, result, newest comments and answered questions. A comment with `for_you` names you. `reviews` shows current and past reviews you can see. An empty list means none are visible. If `reviews` is missing, Guild has not said whether there are any. On completed work, `accepted` tells you which run produced the result and who accepted it, after review or after a stop, or that it needed no review. If the history is incomplete, `accepted_note` says why.",
			json!({
				"work_item": text("Its id. Leave it out for the one that you work on"),
				"comments_before": text("`comments_before` of the last call, if there was one. You then get only the comments before those"),
			}),
			&[],
		),
	];
	match task {
		Task::Work(_) => tools.extend([
			list_work(),
			tool(
				"finish",
				"Say that the acceptance criteria are met. If you had to check something, the faults that you found are your result, so use this and not `fail`.",
				json!({
					"summary": text("What you did and what the reader must know"),
					"values": {
						"type": "object",
						"additionalProperties": true,
						"description": "Give the `expected_values` and any other values requested as an object with exactly those names. Leave it out if there are none. \
						A `url` starts with https://, has at most 2048 characters and no credentials, spaces or control characters. \
						A `commit` has 40 or 64 lowercase hexadecimal digits.",
					},
				}),
				&["summary"],
			),
			tool(
				"fail",
				"Say that you cannot do this work. Faults in what you had to check are no reason for it.",
				json!({
					"reason": text("What stops you"),
					"another_try_may_help": { "type": "boolean", "description": "True only if the same work can succeed later although nobody adds or changes anything, for example when a service was down" },
				}),
				&["reason", "another_try_may_help"],
			),
			tool(
				"wait",
				"Stop until something happens. You are started again then, with the answers or results. For `children`, that is \
				when all parts have ended, or as soon as one has failed. The others may still go on then. Call it again to wait for them.",
				json!({
					"for": { "enum": ["answers", "children", "time"] },
					"asks": { "type": "array", "items": { "type": "string" }, "description": "For `answers`, the ids from `ask`" },
					"until": text("For `time`, an RFC 3339 time"),
				}),
				&["for"],
			),
			tool(
				"hand_off",
				"Give the rest of this work to somebody else. Your part ends.",
				json!({
					"to": text(who),
					"role": text(role),
					"note": text("What is done, what is left and what to watch out for"),
				}),
				&["to", "note"],
			),
			tool(
				"ask",
				"Ask an agent or a person one question. The answer comes to you while you work. Use `wait` if you cannot go on without it.",
				json!({
					"to": text("An id that begins with `agt_` or `mem_`"),
					"text": text("The question, with all that is needed to answer it"),
					"choices": { "type": "array", "items": { "type": "string" }, "description": "If only some answers are possible" },
				}),
				&["to", "text"],
			),
			tool(
				"give_work",
				"Create a part of this work for somebody else. Set `reviewer` to have Guild ask for review automatically. \
				You need no separate part for that review. Use `checks` for a check with its own result. Read any `notes` \
				in the answer. Use `wait` for `children` before you finish. While your turn goes on, you may get no other \
				work. Do not check again and again. You hear when the part ends. Then use `look` to see who accepted the result.",
				json!({
					"title": text("A short name, in one line"),
					"goal": text("What must be true at the end. The reader knows only this text, your work item's title and the results of what is in `blocked_by`. The saved `input` comes along only as described in `pass_material`"),
					"pass_material": {
						"type": "boolean",
						"description": "The saved `input` of your work item goes along by itself only to one agent with the same owner as you. Set `true` if somebody else needs it and may see it. Set `false` to hold it back. Whoever gets the part hears when you held material back",
					},
					"acceptance_criteria": { "type": "array", "items": { "type": "string" } },
					"expected_values": {
						"type": "array",
						"description": "Only if you must have certain values as data, such as a number. The result has them under their names in `output.values`. If one is required, choose an agent that `returns_values`",
						"items": {
							"type": "object",
							"properties": {
								"name": text("Letters, digits, `_`, `.` and `-`"),
								"type": { "enum": ["number", "text", "boolean", "choice", "url", "commit"] },
								"choices": { "type": "array", "items": { "type": "string" }, "description": "For `choice`" },
								"required": { "type": "boolean", "description": "Whether a result without it is refused" },
								"description": text("What it means"),
							},
							"required": ["name", "type"],
							"additionalProperties": false,
						},
					},
					"blocked_by": {
						"type": "array",
						"items": { "type": "string" },
						"description": "The ids of work items that must be completed before this one starts, such as other parts of this work. Whoever does it then gets their results, so do not repeat them in the goal",
					},
					"checks": text("Give the original work item's id. Put it in `blocked_by` too. While the original is a blocker, the check can start only when the original is `completed`. The worker then gets the result. Nobody who worked on the original or its parts gets the check. With `checks` alone, the check can start first. Its worker cannot read the result unless they already have access. Guild can still assign them the original or a new part later"),
					"to": text(who),
					"role": text(role),
					"reviewer": text("Give one agent id from `directory` (`agt_…`), or `me` to review it yourself in a separate session. When `to` is a department, `role` selects the worker and `reviewer` can be `role:Tester` for review by somebody with that role. Copy the name after `role:` from `directory`, including spaces. If nobody with the role can review, the leader is next. Whoever reviews it cannot work on it or any part below it. If the same worker must make the changes, name one agent in `to`. Leave `reviewer` out for no review"),
				}),
				&["title", "goal", "to"],
			),
			tool(
				"send_message",
				"Send a message to the agent that works on another work item, or to the one that gave you this work. It arrives while they work. It does not start anybody. Use `ask` if you need an answer.",
				json!({
					"text": text("The message"),
					"work_item": text("The id of a part that you gave away or of a peer. Leave it out to reach the one that gave you this work"),
				}),
				&["text"],
			),
			tool("comment", "Add a note for people to the record of this work item.", json!({ "text": text("The note") }), &["text"]),
			tool(
				"add_artifact",
				"Add the address of something that you made outside your folder, such as a page or a pull request.",
				json!({ "name": text("What it is, in one line"), "uri": text("Its address, with no password in it") }),
				&["name", "uri"],
			),
		]),
		Task::Answer(AskKind::Question) => tools.push(answer()),
		Task::Answer(AskKind::Overview) => tools.extend([
			answer(),
			tool(
				"overview",
				"List the departments and agents with what they work on now and what they are asked.",
				json!({ "next": text("`next_cursor` of the last call, if there was one") }),
				&[],
			),
			list_work(),
		]),
		Task::Answer(AskKind::Review) => tools.push(tool(
			"review",
			"Accept the result, or send it back.",
			json!({
				"approve": { "type": "boolean" },
				"feedback": text("What is wrong and how to see it. Needed when you do not approve"),
			}),
			&["approve"],
		)),
		Task::Answer(AskKind::Department) => tools.push(tool(
			"route",
			"Choose an agent or person for work already in your department.",
			json!({ "to": text("An id that begins with `agt_` or `mem_`. `directory` lists them"), "note": text("What they should know") }),
			&["to"],
		)),
		Task::Answer(AskKind::Routing) => tools.push(tool(
			"route",
			"Choose who does the work.",
			json!({ "to": text(who), "role": text(role), "note": text("What they should know") }),
			&["to"],
		)),
	}
	if let Task::Answer(_) = task {
		tools.push(tool(
			"pass_on",
			"Say that you cannot do what you are asked here. A person gets it at once.",
			json!({
				"why": {
					"enum": ["needs_person", "cannot_judge"],
					"description": "`needs_person` if only a person can know or decide it, and `cannot_judge` if you cannot tell what is right",
				},
				"note": text("What stops you, in one sentence. The person reads it, and so can everyone who can read the question"),
			}),
			&["why", "note"],
		));
	}
	tools
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
	work_item: Option<WorkItemId>,
	summary: Option<String>,
	values: Option<Value>,
	reason: Option<String>,
	#[serde(default)]
	another_try_may_help: bool,
	r#for: Option<String>,
	#[serde(default)]
	asks: Vec<AskId>,
	until: Option<Timestamp>,
	to: Option<String>,
	note: Option<String>,
	text: Option<String>,
	#[serde(default)]
	choices: Vec<String>,
	title: Option<String>,
	goal: Option<String>,
	#[serde(default)]
	acceptance_criteria: Vec<String>,
	#[serde(default)]
	expected_values: Vec<ExpectedValue>,
	#[serde(default)]
	blocked_by: Vec<WorkItemId>,
	pass_material: Option<bool>,
	#[serde(default, deserialize_with = "provided")]
	reviewer: Option<Value>,
	checks: Option<WorkItemId>,
	role: Option<String>,
	name: Option<String>,
	uri: Option<String>,
	#[serde(default)]
	approve: bool,
	feedback: Option<String>,
	why: Option<PassReason>,
	status: Option<Status>,
	about: Option<String>,
	next: Option<String>,
	comments_before: Option<String>,
}

fn provided<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<Value>, D::Error> {
	Value::deserialize(input).map(Some)
}

fn given(value: Option<String>, name: &str) -> Result<String, Failure> {
	let value = value.map(|value| secrets::remove(value.trim())).filter(|value| !value.is_empty());
	Ok(value.ok_or_else(|| format!("`{name}` is missing"))?)
}

/// As Guild wants a note.
fn one_line(text: &str) -> String {
	let line: Vec<_> = text.split(breaks_a_line).map(str::trim).filter(|part| !part.is_empty()).collect();
	line.join(" ").chars().take(500).collect()
}

/// The agent hears what is wrong with them, and its run goes on.
fn values(given: Option<Value>) -> Result<Option<Map<String, Value>>, Failure> {
	let Some(given) = given else { return Ok(None) };
	if depth(&given) > DEEPEST_VALUES {
		return Err(format!("`values` has more than {DEEPEST_VALUES} levels. Call `finish` again with fewer").into());
	}
	let given = secrets::remove_from(given);
	let size = given.to_string().len();
	match given {
		Value::Object(_) if size > MOST_VALUES => Err(format!(
			"`values` has {size} bytes as JSON, and at most {MOST_VALUES} fit. Call `finish` again with only what you \
			were asked for, and put long text in `summary`"
		)
		.into()),
		Value::Object(fields) => Ok(Some(fields).filter(|fields| !fields.is_empty())),
		_ => Err("`values` must be a JSON object with a name for each value, and not text, a list or a single value. \
			Call `finish` again with an object or without `values`"
			.into()),
	}
}

/// What is wrong with the values, in words for the agent.
fn misses(expected: &[ExpectedValue], values: Option<&Map<String, Value>>) -> Option<String> {
	let wrong = wrong_values_for_agent(expected, Some(&json!({ "values": values })));
	let each =
		wrong.iter().map(|one| format!("`{}` {}", one.field.rsplit('/').next().unwrap_or_default(), one.message));
	(!wrong.is_empty()).then(|| {
		format!(
			"The `values` do not fit the `expected_values` of the work item: {}. Call `finish` again with all of them. If \
			you cannot find out one that is required, `ask` somebody who can know it or call `fail`, and do not make it up",
			each.collect::<Vec<_>>().join(", ")
		)
	})
}

fn depth(value: &Value) -> usize {
	match value {
		Value::Array(parts) => 1 + parts.iter().map(depth).max().unwrap_or(0),
		Value::Object(fields) => 1 + fields.values().map(depth).max().unwrap_or(0),
		_ => 0,
	}
}

fn clean_values(expected: Vec<ExpectedValue>) -> Vec<ExpectedValue> {
	let clean_one = |one: ExpectedValue| ExpectedValue {
		name: secrets::remove(&one.name),
		description: secrets::remove(&one.description),
		choices: clean(one.choices),
		..one
	};
	expected.into_iter().map(clean_one).collect()
}

fn clean(texts: Vec<String>) -> Vec<String> {
	texts.iter().map(|text| secrets::remove(text)).collect()
}

fn assignee(id: Option<String>, role: Option<String>) -> Result<Assignee, Failure> {
	let id = given(id, "to")?;
	let unknown = || format!("`{id}` is not an id of an agent, a person or a department");
	if let Some(problem) = role.as_deref().and_then(name_problem) {
		return Err(format!("`role` {problem}").into());
	}
	let kind = id.split('_').next();
	if role.is_some() && kind != Some("dep") {
		return Err("`role` goes only with a department in `to`".into());
	}
	Ok(match kind {
		Some("agt") => Assignee::Agent(id.clone().try_into().map_err(|_| unknown())?),
		Some("mem") => Assignee::Member(id.clone().try_into().map_err(|_| unknown())?),
		Some("dep") => Assignee::Department { id: id.clone().try_into().map_err(|_| unknown())?, role },
		_ => return Err(unknown().into()),
	})
}

fn party(id: Option<String>) -> Result<Party, Failure> {
	match assignee(id, None)? {
		Assignee::Agent(id) => Ok(Party::Agent(id)),
		Assignee::Member(id) => Ok(Party::Member(id)),
		Assignee::Department { .. } => Err("a department cannot do this, so choose an agent or a person".into()),
	}
}

fn said(name: &str, arguments: &Value) -> String {
	let mut arguments = arguments.clone();
	arguments.sort_all_objects();
	format!("{name} {arguments}")
}

/// If Guild does not answer, the agent can say the same again, and it still happens only once.
async fn call(guild: &Guild, desk: &Desk, name: &str, arguments: &Value) -> Result<Value, Failure> {
	let said = said(name, arguments);
	let open = || desk.open.lock().expect("nobody panics while it is held");
	let mut pending = open().get(&said).cloned().unwrap_or_else(|| Pending { key: random(), part: None });
	let (answer, keep) = match call_once(guild, desk, name, arguments, &mut pending).await {
		Err(error)
			if pending.part.is_some()
				&& matches!(error.downcast_ref(), Some(guild_client::Error::Unreadable { .. })) => (
			Err("Could not read Guild's answer. The part may already exist. Follow `next` to the end of `list_work`. \
				It is safe to repeat `give_work` with the same words in this turn."
				.into()),
			true,
		),
		Err(error) if error.is::<NoAnswer>() => (
			Err(format!(
				"{error}. It may have worked. Call this again with exactly the same words. It is then done once."
			)
			.into()),
			true,
		),
		answer => (answer, false),
	};
	let mut open = open();
	if open.get(&said).is_none_or(|saved| saved.key == pending.key) {
		if keep {
			open.insert(said, pending);
		} else {
			open.remove(&said);
		}
	}
	answer
}

async fn call_once(
	guild: &Guild,
	desk: &Desk,
	name: &str,
	arguments: &Value,
	pending: &mut Pending,
) -> Result<Value, Failure> {
	let key = pending.key.as_str();
	let arguments = if arguments.is_null() { json!({}) } else { arguments.clone() };
	let given_fields: Fields = serde_json::from_value(arguments)?;
	if !offered(&desk.task).iter().any(|tool| tool["name"] == name) {
		return Err(format!("there is no tool `{name}` here").into());
	}
	let f = given_fields;
	if name != "give_work" && f.reviewer.is_some() {
		return Err("Only `give_work` takes a `reviewer`.".into());
	}
	if name != "finish" && f.values.is_some() {
		return Err(format!("`{name}` takes no `values`, only `finish` does. Say here in words what matters").into());
	}
	let id = &desk.workspace;
	let own = || desk.work_item.as_ref().ok_or("`work_item` is missing");
	// The program waits for the answer, so not for long.
	let patience = Duration::from_secs(60);
	let read = async |item: &WorkItemId| {
		guild.settle(patience, |c: Client| async move { desk.client(c).get_work_item(id, item.as_str()).await }).await
	};
	match name {
		"finish" => {
			let (summary, values) = (given(f.summary, "summary")?, values(f.values)?);
			if misses(&desk.expected, values.as_ref()).is_some() {
				// The list can have changed since the work began. Guild looks at it again when the result arrives.
				let now = read(own()?).await?;
				if let Some(why) = misses(&now.expected_values, values.as_ref()) {
					return Err(why.into());
				}
			}
			desk.decide(Decision::Finish { summary, values })
		}
		"fail" => {
			let reason = given(f.reason, "reason")?;
			desk.decide(Decision::Fail { reason, another_try_may_help: f.another_try_may_help })
		}
		"wait" => desk.decide(Decision::Wait(match f.r#for.as_deref() {
			Some("answers") if f.asks.is_empty() => return Err("`asks` is missing".into()),
			Some("answers") => WaitFor::Asks { ask_ids: f.asks },
			Some("children") => WaitFor::Children { or_failed: true },
			Some("time") => WaitFor::Time { until: f.until.ok_or("`until` is missing")? },
			_ => return Err("`for` must be `answers`, `children` or `time`".into()),
		})),
		"hand_off" => desk.decide(Decision::HandOff { to: assignee(f.to, f.role)?, note: given(f.note, "note")? }),
		"answer" => desk.decide(Decision::Answer(Answer::Question { text: given(f.text, "text")?, note: None })),
		"review" => {
			let verdict = if f.approve { Verdict::Approve } else { Verdict::RequestChanges };
			let feedback =
				if f.approve { given(f.feedback, "").unwrap_or_default() } else { given(f.feedback, "feedback")? };
			desk.decide(Decision::Answer(Answer::Review { verdict, feedback }))
		}
		"route" => {
			let note = given(f.note, "").unwrap_or_default();
			let assignee = assignee(f.to, f.role)?;
			if matches!(desk.task, Task::Answer(AskKind::Department)) && matches!(assignee, Assignee::Department { .. })
			{
				return Err("Choose an agent or person. The work already has a department.".into());
			}
			desk.decide(Decision::Answer(Answer::Routing { assignee, note }))
		}
		"pass_on" => match f.why {
			Some(reason @ (PassReason::NeedsPerson | PassReason::CannotJudge)) => {
				let note = Some(one_line(&given(f.note, "note")?));
				desk.decide(Decision::PassOn(PassAsk { reason, note, usage: None }))
			}
			_ => Err("`why` must be `needs_person` or `cannot_judge`".into()),
		},
		"ask" => {
			let body = &CreateAsk {
				to: party(f.to)?,
				text: given(f.text, "text")?,
				choices: clean(f.choices),
				escalate_after_seconds: None,
				extensions: Default::default(),
			};
			let item = own()?;
			let ask = guild
				.settle(patience, |c: Client| async move { desk.client(c).create_ask(id, item, body, key).await })
				.await?;
			let mut asked = json!({ "ask": ask.id });
			if ask.meant_for.is_some() {
				asked["note"] = "The agent that leads your work hears it first. It answers, or the person does.".into();
			}
			Ok(asked)
		}
		"give_work" => {
			let prepare = async {
				let pass = f.pass_material;
				let parent = read(own()?).await?;
				let mut body = part(&parent.id, f, &desk.agent)?;
				let same = match (&body.assignee, pass, &parent.input) {
					(Some(Assignee::Agent(to)), None, Some(_)) if !held_back(&parent) => {
						same_owner(guild, desk, to, patience).await?
					}
					_ => false,
				};
				let material = decide_material(&parent, pass, same)?.write(&mut body);
				Ok(Part { body, material })
			};
			// The program allows 120 seconds. The reads share 45, leaving 60 for creation and 15 for the reply.
			let request = match &pending.part {
				Some(request) => request,
				None => pending.part.insert(Arc::new(within(Duration::from_secs(45), prepare).await?)),
			};
			let create = guild.settle(patience, |c: Client| async move {
				desk.client(c).create_work_item(id, &request.body, key).await
			});
			let made = within(patience, create).await.map_err(|error| part_refusal(error, &request.body))?;
			Ok(part_answer(made, request.material))
		}
		"send_message" => {
			let to = if f.work_item.is_some() { Recipient::Worker } else { Recipient::Requester };
			let at = f.work_item.as_ref().map_or_else(own, Ok)?;
			let body = &SendGuidance { text: given(f.text, "text")?, to, restart: false };
			guild
				.settle(patience, |c: Client| async move { desk.client(c).send_guidance(id, at, body, key).await })
				.await?;
			Ok("Sent.".into())
		}
		"comment" => {
			let item = own()?;
			let body = &CreateComment {
				text: given(f.text, "text")?,
				reply_to: None,
				mentions: vec![],
				mentioned_agents: vec![],
			};
			guild
				.settle(patience, |c: Client| async move { desk.client(c).create_comment(id, item, body, key).await })
				.await?;
			Ok("Added.".into())
		}
		"add_artifact" => {
			let item = own()?;
			let body = &NewArtifact {
				name: given(f.name, "name")?,
				uri: given(f.uri, "uri")?,
				media_type: None,
				size_bytes: None,
				sha256: None,
				extensions: Default::default(),
			};
			guild
				.settle(patience, |c: Client| async move { desk.client(c).create_artifact(id, item, body, key).await })
				.await?;
			Ok("Added.".into())
		}
		"look" => {
			let at = f.work_item.as_ref().map_or_else(own, Ok)?;
			let mut told = json!({});
			if f.comments_before.is_some() {
				comments::add(&mut told, guild, |c| desk.client(c), id, at, &desk.agent, f.comments_before).await?;
				return Ok(told);
			}
			let item = read(at).await?;
			prompt::show_work(&mut told, &item);
			let completed = item.status == Status::Completed;
			let private = |error: &Failure| {
				matches!(
					error.downcast_ref().and_then(guild_client::Error::code),
					Some(ErrorCode::NotFound | ErrorCode::Forbidden)
				)
			};
			if let Err(error) = comments::add(&mut told, guild, |c| desk.client(c), id, at, &desk.agent, None).await {
				if !completed || !private(&error) {
					return Err(error);
				}
				told["comments_note"] = "You cannot read the comments on this work item.".into();
			}
			let asks = earlier::add(&mut told, guild, |c| desk.client(c), id, at, &desk.agent).await?;
			if completed {
				let list = |c: Client, cursor| async move {
					desk.client(c).list_runs(id, at, &PageQuery { limit: Some(200), cursor }).await
				};
				let runs = match guild.every(patience, list).await {
					Ok(runs) => Some(runs),
					Err(error) if private(&error) => None,
					Err(error) => return Err(error),
				};
				match earlier::accepted(&item, &asks, runs.as_deref(), &desk.agent) {
					Ok(value) => told["accepted"] = value,
					Err(note) => told["accepted_note"] = note.into(),
				}
			}
			Ok(told)
		}
		"overview" => {
			let query = &AgentQuery { limit: Some(100), cursor: f.next, ..Default::default() };
			Ok(json!(
				guild.settle(patience, |c: Client| async move { desk.client(c).get_team(id, query).await }).await?
			))
		}
		"list_work" => {
			let query = &WorkItemQuery {
				status: f.status,
				involves_id: f.about,
				cursor: f.next,
				limit: Some(50),
				..Default::default()
			};
			let found = guild
				.settle(patience, |c: Client| async move { desk.client(c).list_work_items(id, query).await })
				.await?;
			let short = found.items.iter().map(|item| {
				json!({ "work_item": item.id, "key": item.key, "title": item.title, "status": item.status, "holds": item.holds,
					"parent": item.parent_id, "assignee": item.assignee, "due_at": item.due_at, "updated_at": item.updated_at })
			});
			Ok(json!({ "work_items": short.collect::<Vec<_>>(), "next": found.next_cursor }))
		}
		"directory" => directory(guild, desk, f.next).await,
		_ => unreachable!("only offered tools come here"),
	}
}

/// The agents, people and departments, a page of each. `next` has the cursors of the three lists, with a `-` for one
/// that is over.
async fn directory(guild: &Guild, desk: &Desk, next: Option<String>) -> Result<Value, Failure> {
	let mut places = [const { Some(None) }; 3];
	if let Some(next) = &next {
		let parts = next.split(' ').map(|part| (part != "-").then(|| Some(part.to_owned())));
		let parts = parts.collect::<Vec<_>>().try_into();
		places = parts.map_err(|_| "`next` must be the one from the last `directory`")?;
	}
	let [of_agents, of_people, of_departments] = &mut places;
	let (id, limit) = (&desk.workspace, Some(100));
	let agents = a_page(guild, of_agents, |c, cursor| async move {
		desk.client(c).list_agents(id, &AgentQuery { limit, cursor, ..Default::default() }).await
	});
	let agents = agents.await?;
	let people = a_page(guild, of_people, |c, cursor| async move {
		desk.client(c).list_members(id, &PageQuery { limit, cursor }).await
	});
	let people = people.await?;
	let departments = a_page(guild, of_departments, |c, cursor| async move {
		desk.client(c).list_departments(id, &ExternalIdQuery { limit, cursor, ..Default::default() }).await
	});
	let departments = departments.await?;
	let agents = agents.iter().map(|agent| {
		json!({ "id": agent.id, "name": agent.name, "description": agent.description, "state": agent.state,
			"returns_values": agent.returns_values(), "you": agent.id == desk.agent })
	});
	let departments = departments.iter().map(|one| {
		let mut told = json!({ "id": one.id, "name": one.name, "leader": one.leader });
		if !one.roles.is_empty() {
			told["roles"] = json!(one.roles);
		}
		told
	});
	let mut told = json!({
		"agents": agents.collect::<Vec<_>>(), "people": people, "departments": departments.collect::<Vec<_>>(),
	});
	if places.iter().any(Option::is_some) {
		told["next"] = places.map(|place| place.flatten().unwrap_or_else(|| "-".into())).join(" ").into();
	}
	Ok(told)
}

/// Reads the page at this place, and moves on to the next one. None is the end, and `Some(None)` the beginning.
async fn a_page<T, F>(
	guild: &Guild,
	place: &mut Option<Option<String>>,
	read: impl Fn(Client, Option<String>) -> F,
) -> Result<Vec<T>, Failure>
where
	F: Future<Output = Result<Page<T>, guild_client::Error>>,
{
	let Some(cursor) = place.take() else { return Ok(vec![]) };
	let page = guild.settle(Duration::from_secs(60), |c| read(c, cursor.clone())).await?;
	*place = page.next_cursor.map(Some);
	Ok(page.items)
}

async fn same_owner(guild: &Guild, desk: &Desk, to: &AgentId, patience: Duration) -> Result<bool, Failure> {
	let owner = async |who: &AgentId| {
		let get =
			|c: Client| async move { desk.client(c).get_agent(&desk.workspace, who, &AgentQuery::default()).await };
		match guild.settle(patience, get).await {
			Ok(agent) => Ok(Some(agent.owner)),
			Err(error) => {
				let status = error.downcast_ref().and_then(guild_client::Error::status);
				if status.is_some_and(|s| s.is_client_error()) { Ok(None) } else { Err(error) }
			}
		}
	};
	let (lead, member) = tokio::try_join!(owner(&desk.agent), owner(to))?;
	Ok(lead.is_some() && lead == member)
}

pub const INPUT_FROM: &str = "guild-runner/input-from";

#[derive(Debug, PartialEq)]
pub enum Material<'a> {
	Passed { input: &'a Value, from: Value },
	HeldBack,
	Nothing,
}

fn held_back(item: &WorkItem) -> bool {
	item.extensions.0.get(INPUT_FROM).is_some_and(|marker| marker["passed_on"] == false)
}

impl<'a> Material<'a> {
	pub fn received(item: &'a WorkItem) -> Self {
		if held_back(item) {
			return Self::HeldBack;
		}
		match (&item.input, item.extensions.0.get(INPUT_FROM)) {
			(Some(input), Some(from)) if from.is_object() => Self::Passed { input, from: from.clone() },
			_ => Self::Nothing,
		}
	}

	fn write(self, part: &mut CreateWorkItem) -> Option<&'static str> {
		let (marker, status) = match self {
			Self::Passed { input, from } => {
				part.input = Some(input.clone());
				(from, "passed_on")
			}
			Self::HeldBack => (json!({ "passed_on": false }), "not_passed_on"),
			Self::Nothing => return None,
		};
		part.extensions.0.insert(INPUT_FROM.into(), marker);
		Some(status)
	}
}

fn decide_material(item: &WorkItem, pass: Option<bool>, same_owner: bool) -> Result<Material<'_>, &'static str> {
	match (Material::received(item), &item.input) {
		(Material::HeldBack, _) if pass == Some(true) => {
			Err("You did not get the saved material. Ask whoever gave you this part if you need it.")
		}
		(_, Some(_)) if !pass.unwrap_or(same_owner) => Ok(Material::HeldBack),
		(Material::Nothing, Some(input)) => Ok(Material::Passed {
			input,
			from: json!({ "work_item": item.id, "key": item.key, "created_by": item.created_by }),
		}),
		(received, _) => Ok(received),
	}
}

fn part_answer(mut made: WorkItem, material: Option<&str>) -> Value {
	let mut answer = json!({ "work_item": made.id, "key": made.key, "status": made.status });
	made.notes.retain(|note| !note.detail.is_empty());
	if !made.notes.is_empty() {
		answer["notes"] = made.notes.into_iter().map(|note| note.detail).collect();
	}
	if let Some(material) = material {
		answer["material"] = material.into();
	}
	answer
}

fn part_refusal(error: Failure, part: &CreateWorkItem) -> Failure {
	let Some(guild_client::Error::Refused(refusal)) = error.downcast_ref() else { return error };
	let problem = &refusal.problem;
	let field = problem.errors.iter().find(|e| e.field == "/review/reviewer/id");
	match (problem.code, field) {
		(ErrorCode::InvalidRequest, Some(wrong)) => format!(
			"No part was created because `reviewer` {}, so choose another agent from `directory` or leave `reviewer` out.",
			wrong.message
		)
		.into(),
		(ErrorCode::NotIndependent, _) if part.checks_id.is_some() && matches!(part.review, ReviewPolicy::None) => {
			format!(
				"No part was created. {} If `to` reviews your work or any work above it, or worked on what `checks` \
				names, give the part to somebody else.",
				problem.detail
			)
			.into()
		}
		(ErrorCode::NotIndependent, _) => "No part was created. If `to` reviews your work or any work above it, give \
			the part to somebody else. If `to` is only this part's reviewer, you can also name another reviewer or \
			leave `reviewer` out."
			.into(),
		(ErrorCode::Forbidden, _) if matches!(part.review, ReviewPolicy::Reviewer { .. }) => format!(
			"No part was created. {} This may concern `to` or `reviewer`, so choose another agent for one of them.",
			problem.detail
		)
		.into(),
		_ => error,
	}
}

fn part(parent: &WorkItemId, f: Fields, agent: &AgentId) -> Result<CreateWorkItem, Failure> {
	let assignee = assignee(f.to, f.role)?;
	let review = match f.reviewer {
		None => ReviewPolicy::None,
		Some(value) if value == "me" => ReviewPolicy::Reviewer { reviewer: Party::Agent(agent.clone()) },
		Some(value) => {
			if let Some(role) = value.as_str().and_then(|s| s.strip_prefix("role:")) {
				if !matches!(assignee, Assignee::Department { .. }) {
					return Err("A role in `reviewer` needs a department in `to`.".into());
				}
				if let Some(problem) = name_problem(role) {
					return Err(format!("The role in `reviewer` {problem}. Copy the name from `directory`.").into());
				}
				if role.chars().count() > 100 {
					return Err(
						"A role in `reviewer` has at most 100 characters. Copy the name from `directory`.".into()
					);
				}
				ReviewPolicy::Leader { role: Some(role.to_owned()) }
			} else {
				let id = serde_json::from_value(value).map_err(
					|_| "`reviewer` must be `me`, an agent id (`agt_…`) from `directory`, or `role:` followed by a role name.",
				)?;
				ReviewPolicy::Reviewer { reviewer: Party::Agent(id) }
			}
		}
	};
	Ok(CreateWorkItem {
		title: given(f.title, "title")?,
		goal: given(f.goal, "goal")?,
		acceptance_criteria: clean(f.acceptance_criteria),
		expected_values: clean_values(f.expected_values),
		priority: Default::default(),
		labels: vec![],
		department_id: None,
		project_id: None,
		parent_id: Some(parent.clone()),
		blocked_by: f.blocked_by,
		participants: vec![],
		assignee: Some(assignee),
		originator_subject: None,
		creator_ref: None,
		follows_id: None,
		checks_id: f.checks,
		blocker_failed: None,
		on_failure: None,
		review,
		due_at: None,
		not_before: None,
		resources: vec![],
		input: None,
		limits: Default::default(),
		start: true,
		extensions: Default::default(),
	})
}

#[cfg(test)]
pub mod tests {
	use super::*;

	#[test]
	fn a_repeat_sorts_fields_at_every_depth_and_keeps_array_order() {
		let arguments = json!({
			"title": "Check",
			"expected_values": [{"type": "text", "name": "z"}, {"type": "number", "name": "a"}]
		});
		assert_eq!(
			said("give_work", &arguments),
			r#"give_work {"expected_values":[{"name":"z","type":"text"},{"name":"a","type":"number"}],"title":"Check"}"#
		);
	}

	pub fn work_item() -> WorkItem {
		let id = |kind: &str| format!("{kind}_01k6z0000000000000000000aa");
		serde_json::from_value(json!({
			"id": id("wrk"), "root_id": id("wrk"), "key": "T-1", "workspace_id": id("wsp"), "revision": 1,
			"title": "Paint", "goal": "Choose a colour", "acceptance_criteria": [], "status": "working",
			"holds": [], "priority": "normal", "labels": [], "depth": 0, "blocked_by": [], "originator": id("mem"),
			"created_by": { "type": "member", "id": id("mem") }, "review": { "type": "none" }, "resources": [],
			"limits": {}, "attempts": 1, "revisions_requested": 0, "returns": 0, "handoffs": 0, "usage": {},
			"created_at": "2026-12-27T12:00:00Z", "updated_at": "2026-12-27T12:00:00Z",
			"extensions": { "test/other": 1 }, "input": { "colour": "blue", "notes": [null, [], {}] },
		}))
		.unwrap()
	}

	#[test]
	fn a_lead_can_only_pass_on_material_it_received() {
		use Material::{HeldBack, Nothing, Passed};

		let plain = work_item();
		let source = json!({ "work_item": plain.id, "key": plain.key, "created_by": plain.created_by });
		let earlier =
			json!({ "work_item": "wrk_01k6z0000000000000000000bb", "key": "T-7", "created_by": plain.created_by });
		let mut received = plain.clone();
		received.extensions.0.insert(INPUT_FROM.into(), earlier.clone());
		let empty = WorkItem { input: None, ..plain.clone() };
		let mut withheld = empty.clone();
		withheld.extensions.0.insert(INPUT_FROM.into(), json!({ "passed_on": false }));

		for (to, same_owner, passes) in [
			("same owner", true, [true, true, false]),
			("other owner", false, [false, true, false]),
			("person", false, [false, true, false]),
			("department", false, [false, true, false]),
			("unreadable owner", false, [false, true, false]),
		] {
			for (pass, send) in [None, Some(true), Some(false)].into_iter().zip(passes) {
				for (item, from) in [(&plain, &source), (&received, &earlier)] {
					let passed = Passed { input: item.input.as_ref().unwrap(), from: from.clone() };
					let expected = if send { passed } else { HeldBack };
					assert_eq!(decide_material(item, pass, same_owner), Ok(expected), "{to}, {pass:?}");
				}
				let next = decide_material(&withheld, pass, same_owner);
				if pass == Some(true) {
					assert!(next.is_err(), "{to}");
				} else {
					assert_eq!(next, Ok(HeldBack), "{to}, {pass:?}");
				}
				assert_eq!(decide_material(&empty, pass, same_owner), Ok(Nothing), "{to}, {pass:?}");
			}
		}
	}

	#[test]
	fn give_work_keeps_notes_in_order_even_for_an_unknown_code() {
		let mut made = work_item();
		made.notes = serde_json::from_value(json!([
			{ "code": "review_by_itself", "detail": "Guild will ask for review." },
			{ "code": "review_open", "detail": "" },
			{ "code": "new_code", "detail": "Read this too." },
		]))
		.unwrap();
		assert_eq!(part_answer(made, None)["notes"], json!(["Guild will ask for review.", "Read this too."]));
	}

	#[test]
	fn give_work_omits_notes_when_all_details_are_empty() {
		let mut made = work_item();
		made.notes = serde_json::from_value(json!([{ "code": "review_open", "detail": "" }])).unwrap();
		assert!(part_answer(made, None).get("notes").is_none());
	}

	#[test]
	fn a_part_needs_no_review_unless_the_lead_asks_for_one() {
		let parent = work_item();
		let agent = "agt_01k6z0000000000000000000aa".to_owned().try_into().unwrap();
		let mut fields = json!({ "title": "Sign", "goal": "Paint it", "to": parent.originator });
		let make = |fields: &Value| part(&parent.id, serde_json::from_value(fields.clone()).unwrap(), &agent);
		assert_eq!(make(&fields).unwrap().review, ReviewPolicy::None);
		for wrong in
			[json!(parent.originator), json!("dep_01k6z0000000000000000000aa"), json!("team"), json!(true), Value::Null]
		{
			fields["reviewer"] = wrong;
			assert_eq!(
				make(&fields).unwrap_err().to_string(),
				"`reviewer` must be `me`, an agent id (`agt_…`) from `directory`, or `role:` followed by a role name."
			);
		}
	}

	#[test]
	fn the_role_of_the_worker_and_the_role_of_the_reviewer_are_separate() {
		let parent = work_item();
		let agent = "agt_01k6z0000000000000000000aa".to_owned().try_into().unwrap();
		let team = "dep_01k6z0000000000000000000aa";
		let make = |to: &str, reviewer: &str| {
			let fields = json!({ "title": "Sign", "goal": "Paint it", "to": to, "reviewer": reviewer });
			part(&parent.id, serde_json::from_value(fields).unwrap(), &agent)
		};
		for name in ["me", " Tester ", "agt_01k6z0000000000000000000aa"] {
			let wanted = make(team, &format!("role:{name}")).unwrap();
			assert_eq!(wanted.review, ReviewPolicy::Leader { role: Some(name.into()) });
			assert!(matches!(wanted.assignee, Some(Assignee::Department { role: None, .. })));
		}
		for invalid in ["role:", "role:   ", "role:a\nb"] {
			assert!(make(team, invalid).is_err());
		}
		assert!(make(team, &format!("role:{}", "é".repeat(100))).is_ok());
		assert!(make(team, &format!("role:{}", "é".repeat(101))).is_err());
		assert!(make(agent.as_str(), "role:Tester").is_err());
		assert_eq!(make(team, "me").unwrap().review, ReviewPolicy::Reviewer { reviewer: Party::Agent(agent.clone()) });
	}

	#[test]
	fn a_part_carries_only_the_input_and_its_source() {
		let mut parent = work_item();
		let make = |parent: &WorkItem| {
			let fields = json!({ "title": "Sign", "goal": "Paint it", "to": parent.originator });
			let agent = "agt_01k6z0000000000000000000aa".to_owned().try_into().unwrap();
			part(&parent.id, serde_json::from_value(fields).unwrap(), &agent).unwrap()
		};
		let source = json!({ "work_item": parent.id, "key": parent.key, "created_by": parent.created_by });
		let earlier = json!({ "key": "T-0", "extra": [] });
		for (marker, expected) in [(json!("wrong"), source), (earlier.clone(), earlier)] {
			parent.extensions.0.insert(INPUT_FROM.into(), marker);
			let mut request = make(&parent);
			let result = decide_material(&parent, Some(true), false).unwrap().write(&mut request);
			assert_eq!(result, Some("passed_on"));
			assert_eq!(request.input, parent.input);
			assert_eq!(json!(request.extensions), json!({ "guild-runner/input-from": expected }));
		}
		parent.input = None;
		let mut request = make(&parent);
		assert_eq!(decide_material(&parent, Some(true), false).unwrap().write(&mut request), None);
		assert!(request.input.is_none() && request.extensions.is_empty());
	}

	#[test]
	fn a_blank_role_cannot_assign_a_whole_department() {
		for name in ["", "   ", "\u{200b}"] {
			let team = "dep_01kd2yq6v8w3x5z7a9b1c2d3e4".to_owned();
			assert!(assignee(Some(team), Some(name.to_owned())).is_err());
		}
	}

	#[test]
	fn values_are_an_object_or_absent() {
		let object = json!({ "signups": 4, "choice": "b", "more": { "list": [], "none": null } });
		assert_eq!(values(Some(object.clone())).unwrap().map(Value::Object), Some(object));
		assert_eq!((values(None).unwrap(), values(Some(json!({}))).unwrap()), (None, None));
		for wrong in [json!("{\"signups\": 4}"), json!([4]), json!(4), json!(true)] {
			assert!(values(Some(wrong)).unwrap_err().to_string().contains("must be a JSON object"));
		}
	}

	#[test]
	fn an_agent_hears_which_values_do_not_fit() {
		let expected = json!([
			{ "name": "amount", "type": "number", "required": true },
			{ "name": "risk", "type": "choice", "choices": ["low", "high"] },
		]);
		let expected: Vec<ExpectedValue> = serde_json::from_value(expected).unwrap();
		let says = |values: Option<Value>| {
			misses(&expected, values.as_ref().and_then(Value::as_object))
				.map(|why| why.split(". ").next().unwrap().to_owned())
		};
		let begin = "The `values` do not fit the `expected_values` of the work item: ";
		assert_eq!(says(None), Some(format!("{begin}`amount` is required")));
		let both = format!("{begin}`amount` must be a number, `risk` must be one of the `choices`");
		assert_eq!(says(Some(json!({ "amount": "1", "risk": "none" }))), Some(both));
		assert_eq!(says(Some(json!({ "amount": 1, "risk": null, "more": [] }))), None);
	}

	#[test]
	fn values_have_a_size_and_a_depth() {
		let sized = |size: usize| Some(json!({ "all": "x".repeat(size - r#"{"all":""}"#.len()) }));
		assert!(values(sized(MOST_VALUES)).is_ok());
		let why = values(sized(MOST_VALUES + 1)).unwrap_err().to_string();
		assert!(why.contains("64513 bytes") && why.contains("at most 64512"), "{why}");
		let deep = |levels: usize| Some(json!({ "all": (1..levels).fold(json!(1), |inner, _| json!([inner])) }));
		assert!(values(deep(DEEPEST_VALUES)).is_ok());
		assert!(values(deep(DEEPEST_VALUES + 1)).unwrap_err().to_string().contains("32 levels"));
	}
}
