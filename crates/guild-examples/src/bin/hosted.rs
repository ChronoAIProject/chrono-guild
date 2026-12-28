//! A product that hosts agents for people, as CMA does. A person shares one of their agents with a Guild
//! workspace. The share is what lasts. The worker behind it can be replaced at any time.
//!
//! It makes no model calls. Fixed steps stand in for the agent, so that a test can check them.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use axum::{Json, Router, extract::State, http::HeaderMap, routing};
use clap::Parser;
use guild_client::{
	Client, Held,
	contract::{ask::*, common::*, event::*, ids::*, runtime::*, work::*},
};
use guild_examples::{
	Acts, Outcome, Product, Refused, Settings, answered, claim, every, hold, person, random, shelf::Shelf,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

/// An agent as one person shared it with one workspace.
#[derive(Clone, Serialize, Deserialize)]
struct Share {
	/// The `external_id` in Guild. It never changes. Rule W15.
	id: String,
	owner: String,
	workspace: WorkspaceId,
	agent: AgentId,
	/// Everyone who worked behind this share. The last one does so now.
	workers: Vec<String>,
	/// Whether the owner lets the workspace see the model.
	#[serde(default)]
	show_model: bool,
}

impl Share {
	fn model(&self) -> Option<String> {
		self.show_model.then(|| MODEL.into())
	}
}

type Shares = BTreeMap<AgentId, Share>;

/// What the agent works with, as its owner knows it.
const MODEL: &str = "Fixed answers";

struct Hosted {
	shares: Mutex<Shares>,
	/// How long the agent builds.
	build: Duration,
}

#[derive(Parser)]
struct Options {
	#[command(flatten)]
	settings: Settings,
	#[arg(long, default_value_t = 2)]
	build_seconds: u64,
}

#[derive(Deserialize)]
struct NewShare {
	workspace_id: WorkspaceId,
	#[serde(default)]
	show_model: bool,
}

/// The person decides that their agent works in this workspace. Rule W16.
async fn share(
	State(product): State<Arc<Product<Hosted>>>,
	headers: HeaderMap,
	Json(wanted): Json<NewShare>,
) -> Result<Json<Share>, Refused> {
	let owner = person(&product, &headers)?.get_me().await?.subject;
	let mut shares = product.own.shares.lock().await;
	let known = shares.values().find(|share| share.owner == owner && share.workspace == wanted.workspace_id);
	let id = known.map_or_else(|| format!("share-{}", random()), |share| share.id.clone());
	let agent = PutAgent {
		name: "Builder".into(),
		description: "Builds software and asks others for the words.".into(),
		model: wanted.show_model.then(|| MODEL.into()),
		owner: NewAgentOwner::Person(owner.clone()),
		access: Some(AgentAccess::Owner),
		state: Some(AgentState::Active),
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(1),
		capabilities: vec!["software".into()],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	let guild = product.guild.as_runtime(&product.runtime);
	let agent = guild.put_agent(&wanted.workspace_id, &product.runtime, &id, &agent).await?.id;
	let workers = vec![format!("worker-{}", random())];
	let (workspace, show_model) = (wanted.workspace_id, wanted.show_model);
	let new = Share { id, owner, workspace, agent: agent.clone(), workers, show_model };
	let share = shares.entry(agent).or_insert(new);
	share.show_model = show_model;
	let share = share.clone();
	product.shelf.keep("shares", &*shares)?;
	Ok(Json(share))
}

/// What the caller shared, and nothing about anyone else.
async fn shares(State(product): State<Arc<Product<Hosted>>>, headers: HeaderMap) -> Result<Json<Vec<Share>>, Refused> {
	let caller = person(&product, &headers)?.get_me().await?.subject;
	let shares = product.own.shares.lock().await;
	Ok(Json(shares.values().filter(|share| share.owner == caller).cloned().collect()))
}

impl Acts for Hosted {
	fn routes() -> Router<Arc<Product<Self>>> {
		Router::new().route("/shares", routing::post(share).get(shares))
	}

	async fn act(product: Arc<Product<Self>>, event: Event) -> Outcome {
		let EventBody::WorkItemOffered(offer) = &event.body else { return Ok(()) };
		let share = {
			let shares = product.own.shares.lock().await;
			offer.candidates.iter().find_map(|party| match party {
				Party::Agent(agent) => shares.get(agent).cloned(),
				Party::Member(_) => None,
			})
		};
		let Some(share) = share else { return Ok(()) };
		let agent = product.guild.as_agent(&share.agent);
		let Some(briefing) = claim(&agent, &event, &offer.work_item.id).await? else { return Ok(()) };
		let held = Held::from(&briefing);
		match hold(&agent, &held, turn(&agent, &held, &briefing, &share, product.own.build)).await {
			Some(done) => done,
			// Someone else decides what happens to the work now. Rule W8.
			None => Ok(()),
		}
	}
}

/// What the agent does in one run. Each key comes from the run, so a repeated turn changes nothing twice.
async fn turn(agent: &Client, held: &Held, briefing: &Briefing, share: &Share, build: Duration) -> Outcome {
	let (item, key) = (&briefing.work_item, |what: &str| format!("{what}-{}", held.run_id));
	let child: Option<WorkItemId> = briefing.continuation.clone().map(TryInto::try_into).transpose()?;
	let Some(child) = child else {
		// It cannot write, so it gives that part to an agent of another product.
		let page = |cursor| async move {
			agent.list_agents(&held.workspace_id, &AgentQuery { cursor, ..Default::default() }).await
		};
		let agents = every(page).await?;
		let writer = agents.into_iter().find(|agent| agent.capabilities.iter().any(|word| word == "writing"));
		let Some(writer) = writer else {
			let failure = json!({ "code": "no_writer", "message": "Nobody here can write.", "retryable": false });
			let (failure, key): (Fail, _) = (serde_json::from_value(failure)?, key("fail"));
			answered(|| agent.fail_run(held, &failure, &key)).await?;
			return Ok(());
		};
		let part: CreateWorkItem = serde_json::from_value(json!({
			"title": format!("Announce: {}", item.title),
			"goal": format!("One sentence that announces this: {}", item.goal),
			"parent_id": item.id,
			"assignee": Assignee::Agent(writer.id),
		}))?;
		let (inside, child) = (agent.during(held), key("child"));
		let child = answered(|| inside.create_work_item(&held.workspace_id, &part, &child)).await?;
		let pause = Pause {
			until: WaitFor::Children { or_failed: false },
			continuation: Some(child.id.to_string()),
			usage: None,
		};
		let key = key("pause");
		answered(|| agent.pause_run(held, &pause, &key)).await?;
		return Ok(());
	};
	let progress = Heartbeat { progress: Some("Building".into()), percent: Some(50), ..Default::default() };
	answered(|| agent.heartbeat_run(held, &progress)).await?;
	tokio::time::sleep(build).await;
	let words = briefing.related.iter().find(|other| other.work_item_id == child);
	let words = words.and_then(|other| other.result.as_ref()).map_or("(nobody wrote it)", |result| &result.summary);
	let mut summary = format!("Built: {}\n\nAnnouncement: {words}", item.goal);
	let feedback = briefing.asks.iter().rev().find_map(|ask| match &ask.answer {
		Some(Answer::Review { verdict: Verdict::RequestChanges, feedback }) => Some(feedback),
		_ => None,
	});
	if let Some(feedback) = feedback {
		summary.push_str(&format!("\n\nChanged after the review: {feedback}"));
	}
	let output: Option<Value> = Some(json!({ "worker": share.workers.last() }));
	let submit = Submit {
		result: Submission { summary, output },
		artifacts: vec![],
		model: share.model(),
		usage: None,
		continuation: Some(child.to_string()),
	};
	let key = key("submit");
	answered(|| agent.submit_run(held, &submit, &key)).await?;
	Ok(())
}

#[tokio::main]
async fn main() -> Outcome {
	let options = Options::parse();
	guild_examples::run(options.settings, |shelf: &Shelf| {
		// The workers died with the last process. Each share gets a new one and stays the same agent.
		let mut shares: Shares = shelf.read("shares")?;
		shares.values_mut().for_each(|share| share.workers.push(format!("worker-{}", random())));
		shelf.keep("shares", &shares)?;
		Ok(Hosted { shares: Mutex::new(shares), build: Duration::from_secs(options.build_seconds) })
	})
	.await
}
