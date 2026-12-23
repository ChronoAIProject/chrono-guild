//! What an agent can do in Guild. The program calls these tools over MCP on this machine, and never sees the
//! token of the runner.

use std::{
	collections::HashMap,
	sync::{Arc, Mutex},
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
	contract::{ask::*, common::*, ids::*, lifecycle::Status, work::*},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::{
	guild::{Guild, NoAnswer, random},
	secrets,
	settings::Failure,
};

/// Where the tools of one session are, for the program.
#[derive(Clone)]
pub struct Place {
	pub url: String,
	pub token: String,
}

/// How the agent wants to end its turn. The last one counts.
#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
	Finish(String),
	Fail { reason: String, another_try_may_help: bool },
	Wait(WaitFor),
	HandOff { to: Assignee, note: String },
	Answer(Answer),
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
	Routing,
}

/// One session of an agent.
pub struct Desk {
	pub agent: AgentId,
	pub workspace: WorkspaceId,
	/// None for a question about the workspace as a whole.
	pub work_item: Option<WorkItemId>,
	pub task: Task,
	decision: Mutex<Option<Decision>>,
	/// The keys of calls that nobody knows the outcome of, by what they said.
	open: Mutex<HashMap<String, String>>,
}

impl Desk {
	pub fn new(agent: AgentId, workspace: WorkspaceId, work_item: Option<WorkItemId>, task: Task) -> Arc<Self> {
		Arc::new(Self { agent, workspace, work_item, task, decision: Mutex::default(), open: Mutex::default() })
	}

	pub fn take(&self) -> Option<Decision> {
		self.decision.lock().expect("nobody panics while it is held").take()
	}

	fn decide(&self, decision: Decision) -> Result<Value, Failure> {
		*self.decision.lock().expect("nobody panics while it is held") = Some(decision);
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

type Desks = Arc<Mutex<HashMap<String, Arc<Desk>>>>;

pub struct Tools {
	guild: Arc<Guild>,
	url: String,
	desks: Desks,
}

/// The tools of a session work until this is dropped.
pub struct Open {
	pub place: Place,
	desks: Desks,
}

impl Drop for Open {
	fn drop(&mut self) {
		self.desks.lock().expect("nobody panics while it is held").remove(&self.place.token);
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

	pub fn open(&self, desk: Arc<Desk>) -> Open {
		let token = random();
		secrets::remember(&token);
		self.desks.lock().expect("nobody panics while it is held").insert(token.clone(), desk);
		Open { place: Place { url: self.url.clone(), token }, desks: self.desks.clone() }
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
		Some("tools/list") => json!({ "tools": offered(&desk.task) }),
		Some("tools/call") => {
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

fn offered(task: &Task) -> Vec<Value> {
	let who = "An id that begins with `agt_`, `mem_` or `dep_`. `directory` lists them";
	let mut tools = vec![
		tool("directory", "List the agents, people and departments of this workspace with their ids.", json!({}), &[]),
		tool(
			"look",
			"Read a work item with its status, result and comments.",
			json!({ "work_item": text("Its id. Leave it out for the one that you work on") }),
			&[],
		),
	];
	match task {
		Task::Work(_) => tools.extend([
			tool(
				"finish",
				"Say that the acceptance criteria are met.",
				json!({ "summary": text("What you did and what the reader must know") }),
				&["summary"],
			),
			tool(
				"fail",
				"Say that you cannot do this work.",
				json!({
					"reason": text("What stops you"),
					"another_try_may_help": { "type": "boolean", "description": "True if the same work can succeed later without a change" },
				}),
				&["reason", "another_try_may_help"],
			),
			tool(
				"wait",
				"Stop until something happens. You are started again then, with the answers or results.",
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
				json!({ "to": text(who), "note": text("What is done, what is left and what to watch out for") }),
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
				"Create a part of this work for somebody else. You hear when it ends. Use `wait` for `children` before you finish.",
				json!({
					"title": text("A short name"),
					"goal": text("What must be true at the end. The reader knows only this text and your work item's title"),
					"acceptance_criteria": { "type": "array", "items": { "type": "string" } },
					"to": text(who),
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
				json!({ "name": text("What it is"), "uri": text("Its address, with no password in it") }),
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
			tool(
				"list_work",
				"List the work items of the workspace with their status.",
				json!({
					"status": {
						"enum": ["backlog", "queued", "working", "waiting", "in_review", "completed", "failed", "canceled"],
						"description": "Leave it out for all",
					},
					"next": text("`next` of the last call, if there was one"),
				}),
				&[],
			),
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
		Task::Answer(AskKind::Routing) => tools.push(tool(
			"route",
			"Choose who does the work.",
			json!({ "to": text(who), "note": text("What they should know") }),
			&["to"],
		)),
	}
	tools
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
	work_item: Option<WorkItemId>,
	summary: Option<String>,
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
	name: Option<String>,
	uri: Option<String>,
	#[serde(default)]
	approve: bool,
	feedback: Option<String>,
	status: Option<Status>,
	next: Option<String>,
}

fn given(value: Option<String>, name: &str) -> Result<String, Failure> {
	let value = value.map(|value| secrets::remove(value.trim())).filter(|value| !value.is_empty());
	Ok(value.ok_or_else(|| format!("`{name}` is missing"))?)
}

fn clean(texts: Vec<String>) -> Vec<String> {
	texts.iter().map(|text| secrets::remove(text)).collect()
}

fn assignee(id: Option<String>) -> Result<Assignee, Failure> {
	let id = given(id, "to")?;
	let unknown = || format!("`{id}` is not an id of an agent, a person or a department");
	Ok(match id.split('_').next() {
		Some("agt") => Assignee::Agent(id.clone().try_into().map_err(|_| unknown())?),
		Some("mem") => Assignee::Member(id.clone().try_into().map_err(|_| unknown())?),
		Some("dep") => Assignee::Department(id.clone().try_into().map_err(|_| unknown())?),
		_ => return Err(unknown().into()),
	})
}

fn party(id: Option<String>) -> Result<Party, Failure> {
	match assignee(id)? {
		Assignee::Agent(id) => Ok(Party::Agent(id)),
		Assignee::Member(id) => Ok(Party::Member(id)),
		Assignee::Department(_) => Err("a department cannot do this, so choose an agent or a person".into()),
	}
}

/// If Guild does not answer, the agent can say the same again, and it still happens only once.
async fn call(guild: &Guild, desk: &Desk, name: &str, arguments: &Value) -> Result<Value, Failure> {
	let said = format!("{name} {arguments}");
	let open = || desk.open.lock().expect("nobody panics while it is held");
	let key = open().get(&said).cloned().unwrap_or_else(random);
	match call_once(guild, desk, name, arguments, &key).await {
		Err(error) if error.is::<NoAnswer>() => {
			open().insert(said, key);
			Err(format!(
				"{error}. It may have worked. Call this again with exactly the same words. It is then done once."
			)
			.into())
		}
		answer => {
			open().remove(&said);
			answer
		}
	}
}

async fn call_once(guild: &Guild, desk: &Desk, name: &str, arguments: &Value, key: &str) -> Result<Value, Failure> {
	let arguments = if arguments.is_null() { json!({}) } else { arguments.clone() };
	let given_fields: Fields = serde_json::from_value(arguments)?;
	if !offered(&desk.task).iter().any(|tool| tool["name"] == name) {
		return Err(format!("there is no tool `{name}` here").into());
	}
	let f = given_fields;
	let id = &desk.workspace;
	let own = || desk.work_item.as_ref().ok_or("`work_item` is missing");
	// The program waits for the answer, so not for long.
	let patience = Duration::from_secs(60);
	match name {
		"finish" => desk.decide(Decision::Finish(given(f.summary, "summary")?)),
		"fail" => {
			let reason = given(f.reason, "reason")?;
			desk.decide(Decision::Fail { reason, another_try_may_help: f.another_try_may_help })
		}
		"wait" => desk.decide(Decision::Wait(match f.r#for.as_deref() {
			Some("answers") if f.asks.is_empty() => return Err("`asks` is missing".into()),
			Some("answers") => WaitFor::Asks { ask_ids: f.asks },
			Some("children") => WaitFor::Children,
			Some("time") => WaitFor::Time { until: f.until.ok_or("`until` is missing")? },
			_ => return Err("`for` must be `answers`, `children` or `time`".into()),
		})),
		"hand_off" => desk.decide(Decision::HandOff { to: assignee(f.to)?, note: given(f.note, "note")? }),
		"answer" => desk.decide(Decision::Answer(Answer::Question { text: given(f.text, "text")? })),
		"review" => {
			let verdict = if f.approve { Verdict::Approve } else { Verdict::RequestChanges };
			let feedback =
				if f.approve { given(f.feedback, "").unwrap_or_default() } else { given(f.feedback, "feedback")? };
			desk.decide(Decision::Answer(Answer::Review { verdict, feedback }))
		}
		"route" => {
			let note = given(f.note, "").unwrap_or_default();
			desk.decide(Decision::Answer(Answer::Routing { assignee: assignee(f.to)?, note }))
		}
		"ask" => {
			let body = &CreateAsk {
				to: party(f.to)?,
				text: given(f.text, "text")?,
				choices: clean(f.choices),
				escalate_after_seconds: None,
			};
			let item = own()?;
			let ask = guild
				.settle(patience, |c: Client| async move { desk.client(c).create_ask(id, item, body, key).await })
				.await?;
			Ok(json!({ "ask": ask.id }))
		}
		"give_work" => {
			let body = &part(
				own()?,
				given(f.title, "title")?,
				given(f.goal, "goal")?,
				clean(f.acceptance_criteria),
				assignee(f.to)?,
			);
			let made = guild
				.settle(patience, |c: Client| async move { desk.client(c).create_work_item(id, body, key).await })
				.await?;
			Ok(json!({ "work_item": made.id, "key": made.key, "status": made.status }))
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
			let body = &CreateComment { text: given(f.text, "text")?, reply_to: None, mentions: vec![] };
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
			let found = guild
				.settle(patience, |c: Client| async move { desk.client(c).get_work_item(id, at.as_str()).await })
				.await?;
			let query = &PageQuery { limit: Some(50), cursor: None };
			let comments = guild
				.settle(patience, |c: Client| async move { desk.client(c).list_comments(id, at, query).await })
				.await?;
			Ok(json!({ "work_item": found, "comments": comments.items }))
		}
		"overview" => {
			let query = &PageQuery { limit: Some(100), cursor: f.next };
			Ok(json!(
				guild.settle(patience, |c: Client| async move { desk.client(c).get_team(id, query).await }).await?
			))
		}
		"list_work" => {
			let query = &WorkItemQuery { status: f.status, cursor: f.next, limit: Some(50), ..Default::default() };
			let found = guild
				.settle(patience, |c: Client| async move { desk.client(c).list_work_items(id, query).await })
				.await?;
			let short = found.items.iter().map(|item| {
				json!({ "work_item": item.id, "key": item.key, "title": item.title, "status": item.status, "holds": item.holds,
					"parent": item.parent_id, "assignee": item.assignee, "due_at": item.due_at, "updated_at": item.updated_at })
			});
			Ok(json!({ "work_items": short.collect::<Vec<_>>(), "next": found.next_cursor }))
		}
		"directory" => directory(guild, desk).await,
		_ => unreachable!("only offered tools come here"),
	}
}

async fn directory(guild: &Guild, desk: &Desk) -> Result<Value, Failure> {
	let (id, query) = (&desk.workspace, &PageQuery { limit: Some(100), cursor: None });
	let patience = Duration::from_secs(60);
	let agents = guild.settle(patience, |c: Client| async move { desk.client(c).list_agents(id, query).await }).await?;
	let members =
		guild.settle(patience, |c: Client| async move { desk.client(c).list_members(id, query).await }).await?;
	let departments =
		guild.settle(patience, |c: Client| async move { desk.client(c).list_departments(id, query).await }).await?;
	let more = [&agents.next_cursor, &members.next_cursor, &departments.next_cursor].iter().any(|next| next.is_some());
	let agents: Vec<_> = agents.items.iter().map(|agent| {
		json!({ "id": agent.id, "name": agent.name, "description": agent.description, "state": agent.state, "you": agent.id == desk.agent })
	}).collect();
	let departments: Vec<_> =
		departments.items.iter().map(|department| json!({ "id": department.id, "name": department.name })).collect();
	Ok(json!({ "agents": agents, "people": members.items, "departments": departments, "there_are_more": more }))
}

fn part(
	parent: &WorkItemId,
	title: String,
	goal: String,
	acceptance_criteria: Vec<String>,
	to: Assignee,
) -> CreateWorkItem {
	CreateWorkItem {
		title,
		goal,
		acceptance_criteria,
		priority: Default::default(),
		labels: vec![],
		department_id: None,
		project_id: None,
		parent_id: Some(parent.clone()),
		blocked_by: vec![],
		assignee: Some(to),
		originator_subject: None,
		creator_ref: None,
		follows_id: None,
		review: Default::default(),
		due_at: None,
		not_before: None,
		resources: vec![],
		input: None,
		limits: Default::default(),
		start: true,
		extensions: Default::default(),
	}
}
