//! Two products hand work to each other through two replicas, and a person decides. The products are the
//! programs in `crates/guild-examples`. Each has its own service account, its own store and its own process.

mod support;

use std::{
	collections::BTreeMap,
	path::{Path, PathBuf},
	sync::{Arc, Mutex},
	time::Duration,
};

use axum::{Router, body::to_bytes, extract::Request, http::StatusCode, response::IntoResponse};
use guild_client::{
	Client,
	contract::{common::*, ids::*, lifecycle::Status, org::*, runtime::*, work::*},
};
use serde_json::{Value, json};
use support::*;
use tokio::process::{Child, Command};

const SCOPES: [Scope; 3] = [Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate];

struct Product {
	program: &'static str,
	url: String,
	folder: PathBuf,
	arguments: Vec<String>,
	environment: Vec<(&'static str, String)>,
	runtime: RuntimeId,
	process: Child,
}

impl Product {
	/// Registers it as a platform administrator would, connects it to the workspace and starts it. `address` is where
	/// it finds Guild.
	async fn start(
		guild: &Guild,
		address: &str,
		workspace: &WorkspaceId,
		program: &'static str,
		push: bool,
	) -> Outcome<Self> {
		let port = port();
		let url = format!("http://127.0.0.1:{port}");
		let account = format!("svc-{program}");
		let delivery =
			if push { Delivery::Push { url: format!("{url}/events"), max_batch: None } } else { Delivery::Stream };
		let new = CreateRuntime {
			name: program.into(),
			principal: Some(account.clone()),
			visibility: Some(RuntimeVisibility::Public),
			delivery,
			external_id: None,
		};
		let alice = client(&guild.url, "dev-person-alice");
		let made = alice.create_runtime(&new, &random()).await?;
		alice.put_connection(workspace, &made.runtime.id, &PutConnection::new(SCOPES.into())).await?;
		let folder = std::env::temp_dir().join(format!("guild-products-{program}-{}", random()));
		let words = ["--guild", address, "--runtime", made.runtime.id.as_str(), "--listen", &url[7..], "--folder"];
		let mut arguments: Vec<String> = words.map(Into::into).into();
		arguments.push(folder.display().to_string());
		if program == "hosted" {
			arguments.extend(["--build-seconds".into(), "4".into()]);
		}
		let mut environment = vec![("GUILD_TOKEN", format!("dev-service-{account}"))];
		environment.extend(made.signing_secret.map(|issued| ("GUILD_SIGNING_SECRET", issued.secret)));
		let process = launch(program, &arguments, &environment)?;
		let product = Self { program, url, folder, arguments, environment, runtime: made.runtime.id, process };
		product.answers().await?;
		Ok(product)
	}

	async fn answers(&self) -> Outcome {
		until("the product answers", 20, async || {
			let answer = reqwest::get(format!("{}/ready", self.url)).await.ok();
			Ok(answer.filter(|answer| answer.status().is_success()).map(drop))
		})
		.await
	}

	/// The process dies in the middle of what it does. Another one starts with the same store.
	async fn crash_and_start(&mut self) -> Outcome {
		self.process.kill().await?;
		self.process = launch(self.program, &self.arguments, &self.environment)?;
		self.answers().await
	}

	/// As a person, whose own token goes along.
	async fn ask(&self, who: &str, path: &str, body: Option<Value>) -> Outcome<Value> {
		let http = reqwest::Client::new();
		let request = match body {
			Some(body) => http
				.post(format!("{}{path}", self.url))
				.header("content-type", "application/json")
				.body(body.to_string()),
			None => http.get(format!("{}{path}", self.url)),
		};
		let answer = request.bearer_auth(format!("dev-person-{who}")).send().await?;
		let (status, text) = (answer.status(), answer.text().await?);
		if !status.is_success() {
			return Err(format!("{path}: {status} {text}").into());
		}
		Ok(if text.is_empty() { Value::Null } else { serde_json::from_str(&text)? })
	}
}

impl Drop for Product {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.folder);
	}
}

fn launch(program: &str, arguments: &[String], environment: &[(&str, String)]) -> Outcome<Child> {
	let file = Path::new(env!("CARGO_BIN_EXE_guild")).with_file_name(program);
	if !file.exists() {
		return Err(format!("build the workspace first, because this test needs `{program}`").into());
	}
	let mut command = Command::new(file);
	command.args(arguments).envs(environment.iter().map(|(name, value)| (name, value))).kill_on_drop(true);
	Ok(command.spawn()?)
}

struct Setup {
	guild: Guild,
	alice: Client,
	workspace: WorkspaceId,
	assistant: Product,
	hosted: Product,
	/// How often each product opened a stream, by its path. Only if the streams end soon.
	streams: Streams,
}

type Streams = Arc<Mutex<BTreeMap<String, usize>>>;

/// Stands in front of this Guild, and ends every stream after a second.
async fn ends_streams(guild: String) -> Outcome<(Streams, String)> {
	let streams = Streams::default();
	let seen = streams.clone();
	let http = reqwest::Client::new();
	let pass = move |request: Request| {
		let (seen, http, guild) = (seen.clone(), http.clone(), guild.clone());
		async move {
			let (parts, body) = request.into_parts();
			let body = to_bytes(body, usize::MAX).await.unwrap();
			let path = parts.uri.path().to_owned();
			let sent = http.request(parts.method, format!("{guild}{}", parts.uri)).headers(parts.headers).body(body);
			match sent.send().await {
				Ok(answer) if path.ends_with("/events/stream") => {
					*seen.lock().unwrap().entry(path).or_default() += 1;
					hand_on_for(answer, Duration::from_secs(1))
				}
				Ok(answer) => hand_on(answer),
				Err(_) => StatusCode::BAD_GATEWAY.into_response(),
			}
		}
	};
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let url = format!("http://{}", listener.local_addr()?);
	tokio::spawn(async move { axum::serve(listener, Router::new().fallback(pass)).await });
	Ok((streams, url))
}

/// How a product hears from Guild.
#[derive(Clone, Copy, PartialEq)]
enum Hears {
	Push,
	Stream,
	/// Each stream ends after a second.
	ShortStreams,
}

impl Setup {
	async fn new(assistant: Hears, hosted: Hears) -> Outcome<Self> {
		let guild = Guild::start(2).await?;
		let (streams, short) = ends_streams(guild.url.clone()).await?;
		let alice = client(&guild.url, "dev-person-alice");
		let new = CreateWorkspace {
			organization_access: None,
			questions_to_people: None,
			owner: Owner::Person("alice".into()),
			name: "Website launch".into(),
			key_prefix: format!("T{}", &random().to_uppercase()[..8]),
			spend_unit: None,
			limits: WorkspaceLimits::default(),
			external_id: None,
			extensions: Default::default(),
		};
		let workspace = alice.create_workspace(&new, &random()).await?.id;
		let start = async |program, hears| {
			let address = if hears == Hears::ShortStreams { &short } else { &guild.url };
			Product::start(&guild, address, &workspace, program, hears == Hears::Push).await
		};
		let assistant = start("assistant", assistant).await?;
		let hosted = start("hosted", hosted).await?;
		Ok(Self { guild, alice, workspace, assistant, hosted, streams })
	}

	async fn share(&self) -> Outcome {
		self.assistant.ask("alice", "/share", Some(json!({ "workspace_id": self.workspace }))).await?;
		self.hosted.ask("alice", "/shares", Some(json!({ "workspace_id": self.workspace }))).await?;
		Ok(())
	}

	async fn items(&self) -> Outcome<Vec<WorkItem>> {
		Ok(self.alice.list_work_items(&self.workspace, &Default::default()).await?.items)
	}

	async fn root(&self) -> Outcome<WorkItem> {
		let items = self.items().await?;
		Ok(items.into_iter().find(|item| item.parent_id.is_none()).ok_or("there is no work yet")?)
	}

	/// Until the assistant shows Alice something to decide about.
	async fn approval(&self) -> Outcome<Value> {
		until("something waits for Alice", 60, async || {
			Ok(self.assistant.ask("alice", "/approvals", None).await?.get(0).cloned())
		})
		.await
	}

	async fn decide(&self, approval: &Value, approve: bool, feedback: &str) -> Outcome {
		let path = format!("/approvals/{}", approval["ask"].as_str().unwrap());
		self.assistant.ask("alice", &path, Some(json!({ "approve": approve, "feedback": feedback }))).await?;
		Ok(())
	}

	/// What the assistant said in this conversation.
	async fn heard(&self) -> Outcome<Vec<String>> {
		let talk = self.assistant.ask("alice", "/conversations/launch", None).await?;
		let lines = talk["lines"].as_array().unwrap().iter().filter(|line| line["from"] == "assistant");
		Ok(lines.map(|line| line["text"].as_str().unwrap().to_owned()).collect())
	}

	/// Alice asked for a page, and it waits for her approval. Also the agent that is her assistant.
	async fn until_the_approval(&self) -> Outcome<(Agent, Value)> {
		self.share().await?;
		let say = json!({ "text": "A page for the launch" });
		self.assistant.ask("alice", "/conversations/launch", Some(say)).await?;
		let approval = self.approval().await?;
		let agents = self.alice.list_agents(&self.workspace, &AgentQuery::default()).await?.items;
		Ok((agents.into_iter().find(|agent| agent.name == "Assistant").ok_or("no assistant")?, approval))
	}

	/// Alice approves. Then the conversation shows that the page is ready.
	async fn who_says_the_end(&self, approval: &Value) -> Outcome<Value> {
		self.decide(approval, true, "").await?;
		until("Alice sees the end", 30, async || {
			let talk = self.assistant.ask("alice", "/conversations/launch", None).await?;
			let last = talk["lines"].as_array().unwrap().last().cloned();
			Ok(last.filter(|line| line["text"].as_str().unwrap().contains("is ready")).map(|line| line["from"].clone()))
		})
		.await
	}
}

/// The whole way. Alice asks her assistant. It gives the work to a builder in the other product. The builder
/// gives the text to a writer in the first one. Both products crash on the way. Alice asks for a change, and
/// then approves.
async fn a_piece_of_work_crosses_both_products(hears: Hears) -> Outcome {
	let mut setup = Setup::new(hears, hears).await?;
	setup.share().await?;
	let say = json!({ "text": "A page for the launch" });
	setup.assistant.ask("alice", "/conversations/launch", Some(say)).await?;

	// The builder has the writer's text and builds. Then its process dies.
	until("the builder builds", 60, async || {
		let root = setup.root().await?;
		let Some(run) = root.run_id else { return Ok(None) };
		let run = setup.alice.get_run(&setup.workspace, &run).await?;
		Ok(run.progress.filter(|progress| progress.message == "Building"))
	})
	.await?;
	let first = setup.root().await?;
	setup.hosted.crash_and_start().await?;

	let approval = setup.approval().await?;
	let result = approval["result"].as_str().unwrap();
	assert_eq!(result, "Built: A page for the launch\n\nAnnouncement: It is here at last: A page for the launch");
	let root = setup.root().await?;
	assert_eq!(root.status, Status::InReview);
	assert_eq!(root.assignee, first.assignee, "it stayed the same agent");
	assert_eq!(root.fence, first.fence, "the new worker went on with the same run");
	let shares = setup.hosted.ask("alice", "/shares", None).await?;
	let workers = shares[0]["workers"].as_array().unwrap();
	assert_eq!(workers.len(), 2, "{workers:?}");
	assert_eq!(root.result.unwrap().output.unwrap()["worker"], workers[1]);
	// Alice was told that it waited for the writer, and nothing about the end yet.
	assert_eq!(setup.heard().await?.len(), 2, "{:?}", setup.heard().await?);

	setup.decide(&approval, false, "Make it blue").await?;
	let second = until("the builder tries again", 60, async || {
		let next = setup.assistant.ask("alice", "/approvals", None).await?.get(0).cloned();
		Ok(next.filter(|next| next["ask"] != approval["ask"]))
	})
	.await?;
	assert!(second["result"].as_str().unwrap().ends_with("Changed after the review: Make it blue"), "{second}");

	setup.assistant.crash_and_start().await?;
	setup.decide(&second, true, "").await?;
	let heard = until("the assistant tells Alice", 30, async || {
		Ok(Some(setup.heard().await?).filter(|heard| heard.iter().any(|text| text.contains("is ready.\n"))))
	})
	.await?;
	assert!(heard.last().unwrap().contains("Make it blue"), "{heard:?}");

	// Every event arrives once more, and another start of both programs repeats nothing either.
	let start = SeekConnection { acknowledged: Default::default() };
	for product in [&setup.assistant, &setup.hosted] {
		setup.alice.seek_connection(&setup.workspace, &product.runtime, &start, &random()).await?;
	}
	tokio::time::sleep(Duration::from_secs(3)).await;
	assert_eq!(setup.heard().await?, heard);
	setup.assistant.crash_and_start().await?;
	setup.hosted.crash_and_start().await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	assert_eq!(setup.heard().await?, heard);

	let items = setup.items().await?;
	assert_eq!(items.len(), 2, "one piece of work and its one part");
	assert!(items.iter().all(|item| item.status == Status::Completed), "{items:?}");
	let agents = setup.alice.list_agents(&setup.workspace, &AgentQuery::default()).await?.items;
	assert_eq!(agents.len(), 3);
	let runtime = |item: &WorkItem| {
		let Some(Assignee::Agent(id)) = &item.assignee else { panic!("{item:?}") };
		agents.iter().find(|agent| agent.id == *id).unwrap().runtime_id.clone()
	};
	assert_ne!(runtime(&items[0]), runtime(&items[1]), "each product did its part");
	if hears == Hears::ShortStreams {
		until("each product opens ten streams", 60, async || {
			let streams = setup.streams.lock().unwrap();
			Ok((streams.len() == 2 && streams.values().all(|times| *times >= 10)).then_some(()))
		})
		.await?;
	}
	tell(&setup, &items).await?;
	setup.guild.clean().await
}

/// Rule W19. The person sees the end of the work, and the assistant does not go on with the conversation.
#[tokio::test(flavor = "multi_thread")]
async fn an_assistant_that_a_person_switched_off_continues_no_conversation() -> Outcome {
	let setup = Setup::new(Hears::Push, Hears::Push).await?;
	let (assistant, approval) = setup.until_the_approval().await?;
	let before = setup.heard().await?;
	let off = UpdateAgent { enabled: false };
	setup.alice.update_agent(&setup.workspace, &assistant.id, assistant.revision, &off, &random()).await?;
	assert_eq!(setup.who_says_the_end(&approval).await?, "workspace");
	assert_eq!(setup.heard().await?, before);
	setup.guild.clean().await
}

/// Rule W19. Its runtime says `paused` where the program says `takes_work`, and nobody stopped it.
#[tokio::test(flavor = "multi_thread")]
async fn an_assistant_that_takes_no_work_goes_on_with_its_conversations() -> Outcome {
	let setup = Setup::new(Hears::Push, Hears::Push).await?;
	let (assistant, approval) = setup.until_the_approval().await?;
	let before = setup.heard().await?;
	let runtime = client(&setup.guild.url, "dev-service-svc-assistant");
	let paused = PutAgent {
		name: "Assistant".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: None,
		state: Some(AgentState::Paused),
		takes_work: None,
		scopes: None,
		max_concurrent_runs: None,
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	assert!(!assistant.takes_work);
	let paused = runtime.put_agent(&setup.workspace, &assistant.runtime_id, &assistant.external_id, &paused).await?;
	assert_eq!((paused.id, paused.state), (assistant.id, AgentState::Paused));
	assert_eq!(setup.who_says_the_end(&approval).await?, "assistant");
	assert_eq!(setup.heard().await?.len(), before.len() + 1);
	setup.guild.clean().await
}

/// The record of the run, for a person who reads the output of the test.
async fn tell(setup: &Setup, items: &[WorkItem]) -> Outcome {
	let talk = setup.assistant.ask("alice", "/conversations/launch", None).await?;
	for line in talk["lines"].as_array().unwrap() {
		println!("{}: {}", line["from"].as_str().unwrap(), line["text"].as_str().unwrap().replace('\n', " "));
	}
	for item in items {
		println!("{} {}", item.key, item.title);
		let history = setup.alice.list_work_item_history(&setup.workspace, &item.id, &PageQuery::default()).await?;
		for entry in history.items {
			println!("  {}", serde_json::to_string(&entry)?);
		}
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn work_crosses_two_products_by_push() -> Outcome {
	a_piece_of_work_crosses_both_products(Hears::Push).await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_crosses_two_products_by_stream() -> Outcome {
	a_piece_of_work_crosses_both_products(Hears::Stream).await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_crosses_two_products_whose_streams_all_end_soon() -> Outcome {
	a_piece_of_work_crosses_both_products(Hears::ShortStreams).await
}

/// Nothing is shared by itself, and nobody else gets at what Alice has.
#[tokio::test(flavor = "multi_thread")]
async fn each_person_has_their_own_agents_and_conversations() -> Outcome {
	let setup = Setup::new(Hears::Push, Hears::Push).await?;
	let agents = setup.alice.list_agents(&setup.workspace, &AgentQuery::default()).await?.items;
	assert_eq!(agents, [], "connecting a product shares nobody");
	setup.share().await?;
	let bob = PutMember::new("Bob", Role::Member);
	setup.alice.put_member(&setup.workspace, "bob", &bob).await?;
	let say = |text: &str| Some(json!({ "text": text }));
	setup.assistant.ask("alice", "/conversations/launch", say("A page for the launch")).await?;
	let approval = setup.approval().await?;

	assert!(setup.assistant.ask("bob", "/conversations/launch", None).await.is_err());
	assert!(setup.assistant.ask("bob", "/conversations/launch", say("Stop it")).await.is_err());
	let wanted = json!({ "workspace_id": setup.workspace });
	setup.assistant.ask("bob", "/share", Some(wanted)).await?;
	assert_eq!(setup.assistant.ask("bob", "/approvals", None).await?, json!([]));
	let path = format!("/approvals/{}", approval["ask"].as_str().unwrap());
	assert!(setup.assistant.ask("bob", &path, Some(json!({ "approve": true }))).await.is_err());
	assert_eq!(setup.root().await?.status, Status::InReview);

	// The workspace sees the model behind Alice's agent when she says so.
	let builder = setup.root().await?.assignee.unwrap();
	let builder = async || {
		let agents = setup.alice.list_agents(&setup.workspace, &AgentQuery::default()).await?.items;
		Outcome::Ok(agents.into_iter().find(|agent| Assignee::Agent(agent.id.clone()) == builder).unwrap().model)
	};
	assert_eq!(builder().await?, None);
	for (shown, model) in [(true, Some("Fixed answers")), (false, None)] {
		let wanted = json!({ "workspace_id": setup.workspace, "show_model": shown });
		setup.hosted.ask("alice", "/shares", Some(wanted)).await?;
		assert_eq!(builder().await?.as_deref(), model);
	}

	// The other product says nothing about Alice's agent to Bob, or to someone who is not signed in.
	assert_eq!(setup.hosted.ask("alice", "/shares", None).await?.as_array().unwrap().len(), 1);
	assert_eq!(setup.hosted.ask("bob", "/shares", None).await?, json!([]));
	assert_eq!(reqwest::get(format!("{}/shares", setup.hosted.url)).await?.status(), 401);

	// Alice's builder works for Alice alone.
	let talk = setup.assistant.ask("bob", "/conversations/other", say("A page for me")).await?;
	assert_eq!(talk["lines"][1]["text"], "Nobody here can build software yet.");
	setup.decide(&approval, true, "").await?;
	until("the work is done", 20, async || Ok((setup.root().await?.status == Status::Completed).then_some(()))).await?;
	setup.guild.clean().await
}
