//! An assistant that people talk to, as NyxID has. It keeps the conversations and gives the work to other
//! agents. When the work ends, it goes on with the conversation that asked for it.
//!
//! It makes no model calls. Fixed answers stand in for the agents, so that a test can check them.

use std::{collections::BTreeMap, sync::Arc};

use axum::{
	Json, Router,
	extract::{Path, State},
	http::{HeaderMap, StatusCode},
	response::Html,
	routing,
};
use clap::Parser;
use guild_client::{
	Client, Held,
	contract::{ask::*, common::*, event::*, ids::*, lifecycle::Status, runtime::*, work::*},
};
use guild_examples::{Acts, Outcome, Product, Refused, Settings, answered, claim, every, hold, person, random};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

/// How often events may continue a conversation before its person has to say something. Rule W19.
const CONTINUATIONS: u32 = 30;

/// What one person shared with one workspace.
#[derive(Clone, Serialize, Deserialize)]
struct Shared {
	workspace: WorkspaceId,
	member: MemberId,
	assistant: AgentId,
	writer: AgentId,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Conversation {
	person: String,
	lines: Vec<Line>,
	/// Events that already continued it.
	told: Vec<EventId>,
	/// How often that was since the person last said something.
	continued: u32,
}

#[derive(Clone, Serialize, Deserialize)]
struct Line {
	from: String,
	text: String,
}

struct Assistant {
	/// By the person's NyxID subject.
	people: Mutex<BTreeMap<String, Shared>>,
	/// Only one turn at a time changes a conversation.
	talking: Mutex<()>,
}

type Here = State<Arc<Product<Assistant>>>;

#[derive(Deserialize)]
struct Share {
	workspace_id: WorkspaceId,
}

/// The person decides that their two agents work in this workspace. Rule W16.
async fn share(State(product): Here, headers: HeaderMap, Json(wanted): Json<Share>) -> Result<Json<Shared>, Refused> {
	let me = person(&product, &headers)?.get_me().await?;
	let member = me.memberships.iter().find(|membership| membership.workspace_id == wanted.workspace_id);
	let member = member.ok_or(Refused(StatusCode::NOT_FOUND, "You are not in this workspace.".into()))?;
	let guild = product.guild.as_runtime(&product.runtime);
	// The assistant stands for the conversations. It gives work, and the writer takes some.
	let register = async |name: &str, takes_work: bool, capabilities: &[&str]| {
		let agent = PutAgent {
			name: name.into(),
			description: String::new(),
			model: None,
			owner: NewAgentOwner::Person(me.subject.clone()),
			access: Some(AgentAccess::Owner),
			state: Some(AgentState::Active),
			takes_work: Some(takes_work),
			scopes: None,
			max_concurrent_runs: Some(2),
			capabilities: capabilities.iter().map(|word| (*word).into()).collect(),
			supports: vec![],
			skills: vec![],
			resources: vec![],
			extensions: Default::default(),
		};
		let external_id = format!("{}-{}", name.to_lowercase(), me.subject);
		guild.put_agent(&wanted.workspace_id, &product.runtime, &external_id, &agent).await
	};
	let assistant = register("Assistant", false, &[]).await?.id;
	let writer = register("Writer", true, &["writing"]).await?.id;
	let shared = Shared { workspace: wanted.workspace_id, member: member.member_id.clone(), assistant, writer };
	let mut people = product.own.people.lock().await;
	people.insert(me.subject, shared.clone());
	product.shelf.keep("people", &*people)?;
	Ok(Json(shared))
}

#[derive(Deserialize)]
struct Said {
	text: String,
}

fn file(conversation: &str) -> Result<String, Refused> {
	let safe =
		!conversation.is_empty() && conversation.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
	if !safe || conversation.len() > 60 {
		return Err(Refused(StatusCode::NOT_FOUND, "There is no such conversation.".into()));
	}
	Ok(format!("conversation-{conversation}"))
}

/// The person says something. The assistant gives it to an agent that can build software.
async fn say(
	State(product): Here,
	headers: HeaderMap,
	Path(name): Path<String>,
	Json(said): Json<Said>,
) -> Result<Json<Conversation>, Refused> {
	let subject = person(&product, &headers)?.get_me().await?.subject;
	let shared = product.own.people.lock().await.get(&subject).cloned();
	let shared = shared.ok_or(Refused(StatusCode::CONFLICT, "Share your assistant with a workspace first.".into()))?;
	let _turn = product.own.talking.lock().await;
	let file = file(&name)?;
	let mut talk: Conversation = product.shelf.read(&file)?;
	if !talk.person.is_empty() && talk.person != subject {
		return Err(Refused(StatusCode::NOT_FOUND, "There is no such conversation.".into()));
	}
	talk.person = subject;
	talk.continued = 0;
	talk.lines.push(Line { from: "person".into(), text: said.text.clone() });
	product.shelf.keep(&file, &talk)?;

	let assistant = product.guild.as_agent(&shared.assistant);
	let (assistant, workspace) = (&assistant, &shared.workspace);
	let page =
		|cursor| async move { assistant.list_agents(workspace, &AgentQuery { cursor, ..Default::default() }).await };
	let agents = every(page).await?;
	let owner = AgentOwner::Member(shared.member.clone());
	let builder = agents.into_iter().find(|agent| {
		agent.owner == owner
			&& agent.state == AgentState::Active
			&& agent.capabilities.iter().any(|word| word == "software")
	});
	let answer = if let Some(builder) = builder {
		let work = CreateWorkItem {
			title: said.text.chars().take(80).collect(),
			goal: said.text,
			assignee: Some(Assignee::Agent(builder.id)),
			creator_ref: Some(name.clone()),
			review: ReviewPolicy::Reviewer { reviewer: Party::Member(shared.member) },
			..serde_json::from_value(json!({ "title": "-", "goal": "-" })).expect("nothing else is required")
		};
		// The number of the line makes the key, so a repeated turn creates nothing twice.
		let key = format!("say-{name}-{}", talk.lines.len());
		let item = answered(|| assistant.create_work_item(&shared.workspace, &work, &key)).await?;
		format!("{} works on it as {}. I tell you when it is ready.", builder.name, item.key)
	} else {
		"Nobody here can build software yet.".into()
	};
	talk.lines.push(Line { from: "assistant".into(), text: answer });
	product.shelf.keep(&file, &talk)?;
	Ok(Json(talk))
}

async fn read(
	State(product): Here,
	headers: HeaderMap,
	Path(name): Path<String>,
) -> Result<Json<Conversation>, Refused> {
	let subject = person(&product, &headers)?.get_me().await?.subject;
	let talk: Conversation = product.shelf.read(&file(&name)?)?;
	if talk.person == subject { Ok(Json(talk)) } else { Err(Refused(StatusCode::NOT_FOUND, "Not yours.".into())) }
}

#[derive(Serialize)]
struct Approval {
	ask: AskId,
	work: String,
	title: String,
	result: String,
}

/// What waits for this person. Guild answers with the rights of the person, not of this product.
async fn approvals(State(product): Here, headers: HeaderMap) -> Result<Json<Vec<Approval>>, Refused> {
	let guild = person(&product, &headers)?;
	let subject = guild.get_me().await?.subject;
	let Some(shared) = product.own.people.lock().await.get(&subject).cloned() else { return Ok(Json(vec![])) };
	let open = &AskQuery { state: Some(AskState::Open), to_id: Some(shared.member.to_string()), ..Default::default() };
	let (guild, workspace) = (&guild, &shared.workspace);
	let page = |cursor| async move { guild.list_asks(workspace, &AskQuery { cursor, ..open.clone() }).await };
	let mut found = vec![];
	for ask in every(page).await? {
		if let (AskBody::Review { .. }, Some(on)) = (&ask.body, &ask.work_item_id) {
			let item = guild.get_work_item(&shared.workspace, on.as_str()).await?;
			let result = item.result.map(|result| result.summary).unwrap_or_default();
			found.push(Approval { ask: ask.id, work: item.key, title: item.title, result });
		}
	}
	Ok(Json(found))
}

#[derive(Deserialize)]
struct Decision {
	approve: bool,
	#[serde(default)]
	feedback: String,
}

/// The person decides, with their own token. No agent and no product can do it for them.
async fn decide(
	State(product): Here,
	headers: HeaderMap,
	Path(ask): Path<AskId>,
	Json(decision): Json<Decision>,
) -> Result<StatusCode, Refused> {
	let guild = person(&product, &headers)?;
	let subject = guild.get_me().await?.subject;
	let shared = product.own.people.lock().await.get(&subject).cloned();
	let shared = shared.ok_or(Refused(StatusCode::NOT_FOUND, "There is no such question.".into()))?;
	let verdict = if decision.approve { Verdict::Approve } else { Verdict::RequestChanges };
	let answer = AnswerAsk { answer: Answer::Review { verdict, feedback: decision.feedback }, usage: None };
	let key = random();
	answered(|| guild.answer_ask(&shared.workspace, &ask, &answer, &key)).await?;
	Ok(StatusCode::NO_CONTENT)
}

impl Acts for Assistant {
	fn routes() -> Router<Arc<Product<Self>>> {
		Router::new()
			.route("/", routing::get(async || Html(include_str!("assistant.html"))))
			.route("/share", routing::post(share))
			.route("/conversations/{name}", routing::get(read).post(say))
			.route("/approvals", routing::get(approvals))
			.route("/approvals/{ask}", routing::post(decide))
	}

	async fn act(product: Arc<Product<Self>>, event: Event) -> Outcome {
		match &event.body {
			EventBody::WorkItemOffered(offer) => {
				let people = product.own.people.lock().await.clone();
				let wanted = |id: &AgentId| people.values().any(|shared| shared.writer == *id);
				let writer = offer.candidates.iter().find_map(|party| match party {
					Party::Agent(id) if wanted(id) => Some(id),
					_ => None,
				});
				let Some(writer) = writer else { return Ok(()) };
				write(&product.guild.as_agent(writer), &event, &offer.work_item.id).await
			}
			EventBody::WorkItemMoved(moved) => {
				let ended = moved.work_item.is_over() || moved.work_item.status == Status::Waiting;
				match &moved.work_item.creator_ref {
					Some(conversation) if ended => tell(&product, &event, moved, conversation).await,
					_ => Ok(()),
				}
			}
			_ => Ok(()),
		}
	}
}

/// The writer's whole work.
async fn write(writer: &Client, event: &Event, item: &WorkItemId) -> Outcome {
	let Some(briefing) = claim(writer, event, item).await? else { return Ok(()) };
	let held = Held::from(&briefing);
	let about = briefing.work_item.goal.split_once(": ").map_or("", |(_, about)| about);
	let result = Submission { summary: format!("It is here at last: {about}"), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	let key = format!("submit-{}", held.run_id);
	match hold(writer, &held, answered(|| writer.submit_run(&held, &submit, &key))).await {
		Some(sent) => Ok(sent.map(drop)?),
		None => Ok(()),
	}
}

/// Tells the person in the conversation that asked for the work, once for each event. Rule W19.
async fn tell(product: &Product<Assistant>, event: &Event, moved: &WorkMoved, conversation: &str) -> Outcome {
	let _turn = product.own.talking.lock().await;
	let Ok(file) = file(conversation) else { return Ok(()) };
	let mut talk: Conversation = product.shelf.read(&file)?;
	let shared = product.own.people.lock().await.get(&talk.person).cloned();
	// The conversation must belong to the agent that created the work.
	let Some(shared) = shared.filter(|shared| shared.workspace == event.workspaceid) else { return Ok(()) };
	if talk.told.contains(&event.id) || talk.continued >= CONTINUATIONS {
		return Ok(());
	}
	let guild = product.guild.as_agent(&shared.assistant);
	let item = guild.get_work_item(&shared.workspace, moved.work_item.id.as_str()).await?;
	if item.created_by != Actor::Agent(shared.assistant.clone()) {
		return Ok(());
	}
	let assistant = guild.get_agent(&shared.workspace, &shared.assistant, &AgentQuery::default()).await?;
	// Only this program sets the `state`, and never because a person stopped the assistant.
	let on = assistant.enabled;
	let text = match moved.work_item.status {
		Status::Waiting => format!("{} waits for something.", item.key),
		Status::Completed => {
			let result = item.result.map(|result| result.summary).unwrap_or_default();
			format!("{} is ready.\n\n{result}", item.key)
		}
		Status::Failed => format!("{} failed. You can start it again.", item.key),
		Status::Canceled | Status::Rejected => format!("{} was stopped.", item.key),
		// A later version can end work in another way.
		_ => format!("{} is over.", item.key),
	};
	// The person sees what happened also while the assistant is switched off. Then it is not the assistant who says it.
	let from = if on { "assistant" } else { "workspace" };
	talk.lines.push(Line { from: from.into(), text });
	talk.told.push(event.id.clone());
	talk.continued += u32::from(on);
	Ok(product.shelf.keep(&file, &talk)?)
}

#[tokio::main]
async fn main() -> Outcome {
	guild_examples::run(Settings::parse(), |shelf| {
		Ok(Assistant { people: Mutex::new(shelf.read("people")?), talking: Mutex::default() })
	})
	.await
}
