//! An administrator removes a person from a workspace, or a workspace with its last person.

#[path = "contract_fixture/reviewed_setup.rs"]
mod reviewed_setup;
mod support;
#[path = "contract_fixture/workflow.rs"]
mod workflow;

use std::{
	collections::{BTreeMap, BTreeSet},
	process::Stdio,
	sync::{Arc, Mutex},
	time::{Duration, Instant},
};

use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use base64::{
	Engine,
	engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use guild_client::{
	AnswerToConfirm, Client, Credential, Heard, Held,
	contract::{
		ask::*,
		common::*,
		confirmation::ConfirmedBy,
		contracts::{ApproveContract, CreateContract, VersionState},
		erasure::*,
		error::ErrorCode,
		event::*,
		ids::*,
		inbox::*,
		lifecycle::Cause,
		operation::{EventQuery, StreamQuery},
		org::*,
		runtime::*,
		signing::{ID_HEADER, SIGNATURE_HEADER, Secret, TIMESTAMP_HEADER},
		trigger::*,
		values::*,
		work::*,
	},
};
use guild_service::erasure_list::ErasureList;
use mongodb::bson::{Document, doc};
use serde_json::{Value, json};
use support::*;
use tokio::io::AsyncWriteExt;

const THEIRS: &str = "zanzibar";
const OTHERS: &str = "kilimanjaro";

fn code<T: std::fmt::Debug>(outcome: Result<T, guild_client::Error>) -> Option<ErrorCode> {
	outcome.unwrap_err().code()
}

fn person(guild: &Guild, name: &str) -> Client {
	client(&guild.url, &format!("dev-person-{name}"))
}

async fn open(guild: &Guild) -> Outcome<Office> {
	let callers = [person(guild, "alice"), client(&guild.url, "dev-service-svc")];
	let mut office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	// Bob may give it work too.
	let agent = PutAgent {
		name: "worker of Alice".into(),
		description: String::new(),
		model: Some("model of Alice".into()),
		owner: NewAgentOwner::Person("alice".into()),
		access: Some(AgentAccess::Workspace),
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(9),
		capabilities: vec!["alice's".into()],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	office.agents[0] = office.runtime.put_agent(&office.workspace.id, &office.runtime_id, "w0", &agent).await?;
	Ok(office)
}

fn erase(office: &Office, member: &str) -> CreateErasure {
	let (workspace_id, member) = (office.workspace.id.clone(), member.to_owned());
	CreateErasure { workspace_id, member, erase_text: false, erase_workspace: false, new_owner: None }
}

async fn done(root: &Client, id: &ErasureId) -> Outcome<Erasure> {
	let look = async || Ok(Some(root.get_erasure(id).await?).filter(|erasure| erasure.state == ErasureState::Done));
	until("the erasure is done", 200, look).await
}

/// Whether this text is there. A long run of Base64 is something sealed, where a short word turns up by chance.
fn holds(all: &[u8], text: &str) -> bool {
	let base64 = |byte: &&u8| byte.is_ascii_alphanumeric() || b"+/".contains(*byte);
	let mut found = (0..).zip(all.windows(text.len())).filter(|(_, part)| *part == text.as_bytes());
	found.any(|(at, _)| {
		let before = all[..at].iter().rev().take_while(base64).count();
		before + all[at..].iter().take_while(base64).count() < 64
	})
}

#[test]
fn a_word_counts_unless_it_is_a_chance_in_something_sealed() {
	let sealed = format!("{{\"sealed\":\"{}dora{}==\"}}", "x+/9".repeat(9), "Zq0/".repeat(9));
	assert!(!holds(sealed.as_bytes(), "dora"));
	let id = "wsp_01makwx0x1x4w7dx95xjqrfy5j";
	for text in
		[format!("{id}/dora"), format!("{sealed},\"by\":\"dora\""), "person/dora/archived".into(), "dora".into()]
	{
		assert!(holds(text.as_bytes(), "dora"), "{text}");
	}
	assert!(holds(format!("{id}/x").as_bytes(), id));
}

/// The kinds of stored documents that hold this text in a key, a search field or an opened body.
async fn holding(guild: &Guild, text: &str) -> Outcome<Vec<String>> {
	let data = guild.data().await?;
	let mut holding = vec![];
	for name in data.list_collection_names().await? {
		let mut found = data.collection::<Document>(&name).find(doc! {}).await?;
		let mut there = false;
		while found.advance().await? {
			there |= holds(found.current().as_bytes(), text);
		}
		if there || guild.all(&name).await?.iter().any(|body| holds(body.to_string().as_bytes(), text)) {
			holding.push(name);
		}
	}
	holding.sort();
	Ok(holding)
}

fn said(whose: &str, what: &str) -> String {
	format!("{what} {whose}")
}

fn value(text: String) -> Vec<ExpectedValue> {
	let (kind, choices) = (ValueType::Choice, vec![text.clone()]);
	vec![ExpectedValue { name: "found".into(), kind, choices, required: false, description: text }]
}

fn link(whose: &str) -> ResourceRef {
	ResourceRef {
		kind: "document".into(),
		uri: format!("https://example.com/{whose}"),
		name: said(whose, "doc"),
		version: Some(said(whose, "version")),
	}
}

fn bag(whose: &str) -> Extensions {
	serde_json::from_value(json!({ "test.dev/bag": { "note": said(whose, "extra") } })).unwrap()
}

fn task(office: &Office, whose: &str) -> CreateWorkItem {
	CreateWorkItem {
		title: said(whose, "title"),
		goal: said(whose, "goal"),
		acceptance_criteria: vec![said(whose, "criterion")],
		expected_values: value(said(whose, "value")),
		labels: vec![whose.into()],
		resources: vec![link(whose)],
		input: Some(json!({ "ask": said(whose, "input") })),
		extensions: bag(whose),
		..office.task(0)
	}
}

/// Alice, her agent and Bob all write on two work items, one of hers and one of his.
async fn write(office: &Office, bob: &Client) -> Outcome<[WorkItemId; 2]> {
	let (id, alice, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let mut items = vec![];
	for (whose, creator, other, others) in [(THEIRS, alice, bob, OTHERS), (OTHERS, bob, alice, THEIRS)] {
		let item = creator.create_work_item(id, &task(office, whose), &random()).await?;
		let listening = Claim { accepts_guidance: true, ..claim(None) };
		let run = Held::from(&worker.claim_work_item(id, &item.id, &listening, &random()).await?);
		let beat = Heartbeat {
			progress: Some(said(THEIRS, "reading")),
			continuation: Some(said(THEIRS, "saved")),
			model: Some(said(THEIRS, "model")),
			..Default::default()
		};
		worker.heartbeat_run(&run, &beat).await?;
		let entry = LogEntry {
			number: 1,
			at: Timestamp(jiff::Timestamp::now()),
			kind: LogKind::ToolCall,
			text: said(THEIRS, "line"),
			tool: Some(said(THEIRS, "tool")),
		};
		worker.append_run_log(&run, &AppendLog { entries: vec![entry] }).await?;
		let holding = worker.during(&run);
		for (caller, whose) in [(alice, THEIRS), (bob, OTHERS)] {
			let comment = CreateComment {
				text: said(whose, "comment"),
				reply_to: None,
				mentions: vec![],
				mentioned_agents: vec![],
			};
			caller.create_comment(id, &item.id, &comment, &random()).await?;
			let message = SendGuidance { text: said(whose, "message"), to: Recipient::Worker, restart: false };
			caller.send_guidance(id, &item.id, &message, &random()).await?;
		}
		let bob_id = bob.get_me().await?.memberships[0].member_id.clone();
		let question = CreateAsk {
			to: Party::Member(bob_id),
			text: said(THEIRS, "question"),
			choices: vec![said(THEIRS, "choice")],
			escalate_after_seconds: None,
			extensions: bag(THEIRS),
		};
		let ask = holding.create_ask(id, &item.id, &question, &random()).await?;
		let answer = AnswerAsk { answer: Answer::Question { text: said(OTHERS, "answer"), note: None }, usage: None };
		bob.answer_ask(id, &ask.id, &answer, &random()).await?;
		let artifact = NewArtifact {
			name: said(THEIRS, "file"),
			uri: format!("https://example.com/{THEIRS}/file"),
			media_type: Some(said(THEIRS, "type")),
			size_bytes: None,
			sha256: None,
			extensions: bag(THEIRS),
		};
		holding.create_artifact(id, &item.id, &artifact, &random()).await?;
		// The other one changes the title, and the creator the goal.
		let now = alice.get_work_item(id, item.id.as_str()).await?.revision;
		let title = UpdateWorkItem { title: Some(said(others, "better title")), ..Default::default() };
		let now = other.update_work_item(id, &item.id, now, &title, &random()).await?.revision;
		let goal = UpdateWorkItem { goal: Some(said(whose, "better goal")), ..Default::default() };
		creator.update_work_item(id, &item.id, now, &goal, &random()).await?;
		let release = Release { reason: said(THEIRS, "reason"), counts: true, continuation: None, usage: None };
		worker.release_run(&run, &release, &random()).await?;
		items.push(item.id);
	}
	for item in &items {
		let briefing = until("it is offered again", 40, async || {
			Ok(worker.claim_work_item(id, item, &claim(None), &random()).await.ok())
		});
		let run = Held::from(&briefing.await?);
		if *item == items[0] {
			let failure = Failure { code: "broken".into(), message: said(THEIRS, "failure") };
			worker.fail_run(&run, &Fail { failure, retryable: false, usage: None }, &random()).await?;
		} else {
			let output = Some(json!({ "all": said(THEIRS, "output") }));
			let result = Submission { summary: said(THEIRS, "done"), output };
			let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
			worker.submit_run(&run, &submit, &random()).await?;
		}
	}
	let news = CreateTrigger {
		name: said(THEIRS, "trigger"),
		source: TriggerSource::Webhook,
		template: WorkTemplate {
			title: said(THEIRS, "title of the trigger"),
			goal: said(THEIRS, "goal of the trigger"),
			acceptance_criteria: vec![said(THEIRS, "criterion of the trigger")],
			expected_values: value(said(THEIRS, "value of the trigger")),
			priority: Default::default(),
			labels: vec![THEIRS.into()],
			department_id: None,
			project_id: None,
			assignee: None,
			blocker_failed: None,
			on_failure: None,
			review: Default::default(),
			resources: vec![link(THEIRS)],
			limits: Default::default(),
		},
	};
	let source = GithubIssues {
		repository: format!("{THEIRS}/website"),
		events: vec![GithubEvent::IssueOpened],
		label: Some(said(THEIRS, "label")),
		authors: vec![],
		others: Default::default(),
	};
	let issues = CreateTrigger { source: TriggerSource::Github(source), ..news.clone() };
	alice.create_trigger(id, &issues, &random()).await?;
	alice.create_trigger(id, &news, &random()).await?;
	Ok(items.try_into().unwrap())
}

/// An agent of Bob, and a client that acts as it.
async fn agent_of(office: &Office, bob: &Client) -> Outcome<(AgentId, Client)> {
	let id = &office.workspace.id;
	let service = office.runtime.with(Credential::Bearer("dev-service-bobs".into()));
	let (principal, delivery) = (Some("bobs".into()), Delivery::Stream);
	let runtime = CreateRuntime { name: "Bob's".into(), principal, visibility: None, delivery, external_id: None };
	let runtime = bob.create_runtime(&runtime, &random()).await?.runtime.id;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
	bob.put_connection(id, &runtime, &scopes).await?;
	let agent = json!({
		"name": "Bob's", "description": "", "owner": { "type": "person", "id": "bob" }, "access": "workspace",
	});
	let agent = service.put_agent(id, &runtime, "one", &serde_json::from_value(agent)?).await?.id;
	Ok((agent.clone(), service.as_agent(&agent)))
}

async fn appoint(office: &Office, coordinator: &AgentId) -> Outcome {
	let (id, alice) = (&office.workspace.id, &office.person);
	let coordinator = Some(Some(coordinator.clone()));
	let appoint = UpdateWorkspace { coordinator, coordinator_reads_all: true, ..Default::default() };
	alice.update_workspace(id, alice.get_workspace(id).await?.revision, &appoint, &random()).await?;
	Ok(())
}

/// She and her agent say something wherever Guild asks them, and why they do not want to work.
async fn answer(office: &Office, (agent, his): &(AgentId, Client)) -> Outcome {
	let (id, alice) = (&office.workspace.id, &office.person);
	let open = async |item: &WorkItem| -> Outcome<Ask> {
		let about = AskQuery { work_item_id: Some(item.id.clone()), state: Some(AskState::Open), ..Default::default() };
		Ok(alice.list_asks(id, &about).await?.items.pop().ok_or("nobody is asked")?)
	};
	let answer = async |who: &Client, ask: &Ask, answer: Answer| {
		who.answer_ask(id, &ask.id, &AnswerAsk { answer, usage: None }, &random()).await
	};
	let hers = office.worker(0);
	let review = ReviewPolicy::Reviewer { reviewer: Party::Member(office.workspace.escalation_contact.clone()) };
	let item = alice.create_work_item(id, &CreateWorkItem { review, ..office.task(0) }, &random()).await?;
	let run = Held::from(&hers.claim_work_item(id, &item.id, &claim(None), &random()).await?);
	let result = Submission { summary: said(THEIRS, "draft"), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	hers.submit_run(&run, &submit, &random()).await?;
	let feedback = Answer::Review { verdict: Verdict::Approve, feedback: said(THEIRS, "good") };
	answer(alice, &open(&item).await?, feedback).await?;

	let item = alice.create_work_item(id, &office.task(0), &random()).await?;
	let run = Held::from(&hers.claim_work_item(id, &item.id, &claim(None), &random()).await?);
	let to = Party::Member(office.workspace.escalation_contact.clone());
	let question = CreateAsk {
		to,
		text: said(THEIRS, "which"),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = hers.during(&run).create_ask(id, &item.id, &question, &random()).await?;
	answer(alice, &ask, Answer::Question { text: said(THEIRS, "this one"), note: None }).await?;
	let url = Some(format!("https://example.com/{THEIRS}/grant"));
	let until = WaitFor::Authorization { reason: said(THEIRS, "a key"), url };
	hers.pause_run(&run, &Pause { until, continuation: None, usage: None }, &random()).await?;

	// Nobody finds someone else for this one, so she decides herself.
	let item = alice.create_work_item(id, &office.task(0), &random()).await?;
	let no = Decline { reason: said(THEIRS, "no") };
	hers.decline_work_item(id, &item.id, &no, &random()).await?;
	let ask = open(&item).await?;
	assert!(matches!(&ask.body, AskBody::Decision { detail: Some(detail), .. } if *detail == no.reason), "{ask:?}");
	let end = Answer::Decision { choice: Choice::Cancel, assignee: None, note: said(THEIRS, "never mind") };
	answer(alice, &ask, end).await?;

	// Bob's agent does, as the coordinator.
	appoint(office, agent).await?;
	let item = alice.create_work_item(id, &office.task(0), &random()).await?;
	hers.decline_work_item(id, &item.id, &no, &random()).await?;
	let ask = open(&item).await?;
	assert_eq!(ask.body, AskBody::Routing { declined_reason: Some(no.reason), unclaimed: false });
	let route = Answer::Routing { assignee: Assignee::Agent(agent.clone()), note: said(OTHERS, "I do it") };
	answer(his, &ask, route).await?;
	Ok(())
}

/// Her agent and Bob's are the coordinator, one after the other, and pass questions on.
async fn pass_on(office: &Office, bob: &Client, (agent, his): &(AgentId, Client)) -> Outcome {
	let (id, alice) = (&office.workspace.id, &office.person);
	let hers = office.worker(0);
	for (coordinator, passes, whose) in [(&office.agents[0].id, &hers, THEIRS), (agent, his, OTHERS)] {
		appoint(office, coordinator).await?;
		// What an agent passes on goes to Alice. So her own question ends, and it is still put to the agent.
		for (caller, asks, state) in [(bob, OTHERS, AskState::Open), (alice, THEIRS, AskState::Canceled)] {
			let question = AskCoordinator { text: said(asks, "how is it"), extensions: bag(asks) };
			let ask = caller.ask_coordinator(id, &question, &random()).await?;
			let pass = PassAsk { reason: PassReason::Other, note: Some(said(whose, "I cannot say")), usage: None };
			let passed = passes.pass_ask(id, &ask.id, ask.revision, &pass, &random()).await?;
			assert_eq!((passed.state, passed.pass_note), (state, pass.note));
			if state == AskState::Open {
				let answer = AnswerAsk {
					answer: Answer::Question { text: said(THEIRS, "all is well"), note: None },
					usage: None,
				};
				alice.answer_ask(id, &ask.id, &answer, &random()).await?;
			}
		}
	}
	Ok(())
}

/// Somebody outside sends a message to her trigger.
async fn fire(guild: &Guild, office: &Office) -> Outcome<WorkItemId> {
	let (id, alice) = (&office.workspace.id, &office.person);
	let triggers = alice.list_triggers(id, &PageQuery::default()).await?.items;
	let trigger = triggers.into_iter().find(|trigger| trigger.source == TriggerSource::Webhook).ok_or("no webhook")?.id;
	let secret = alice.rotate_trigger_secret(id, &trigger, &RotateSecret::default(), &random()).await?.secret;
	let (message, now) = (random(), jiff::Timestamp::now().as_second());
	let body = json!({ "news": said(OTHERS, "news") }).to_string();
	let call = reqwest::Client::new().post(format!("{}/v1/hooks/{trigger}", guild.url));
	let call =
		call.header("content-type", "application/json").header(ID_HEADER, &message).header(TIMESTAMP_HEADER, now);
	let call = call.header(SIGNATURE_HEADER, Secret::parse(&secret)?.sign(&message, now, body.as_bytes()));
	let answer = call.body(body).send().await?.error_for_status()?;
	Ok(serde_json::from_slice::<Firing>(&answer.bytes().await?)?.work_item_id.ok_or("it created nothing")?)
}

/// Where the contract lets this type hold text of someone. Ids, times and words of a fixed list are none.
fn takes_text(schemas: &Value, schema: &Value, at: &str, seen: &[&str], found: &mut BTreeSet<String>) {
	if let Some(name) = schema["$ref"].as_str().and_then(|path| path.rsplit('/').next()) {
		if !seen.contains(&name) {
			takes_text(schemas, &schemas[name], at, &[seen, &[name]].concat(), found);
		}
		return;
	}
	let known = ["oneOf", "anyOf", "allOf", "properties", "items", "type", "enum", "const"];
	let any = schema["additionalProperties"] == true || !known.iter().any(|word| schema.get(word).is_some());
	let text =
		schema["type"] == "string" || schema["type"].as_array().is_some_and(|all| all.contains(&"string".into()));
	let fixed = ["enum", "const", "pattern"].iter().any(|word| schema.get(word).is_some());
	if any || text && !fixed && schema["format"] != "date-time" {
		found.insert(at.to_owned());
	}
	for part in ["oneOf", "anyOf", "allOf"].iter().filter_map(|word| schema[word].as_array()).flatten() {
		takes_text(schemas, part, at, seen, found);
	}
	for (name, part) in schema["properties"].as_object().into_iter().flatten() {
		takes_text(schemas, part, &format!("{at}/{name}"), seen, found);
	}
	if let Some(part) = schema.get("items") {
		takes_text(schemas, part, at, seen, found);
	}
}

/// Where this stored document holds text of Alice.
fn holds_theirs(value: &Value, at: &str, found: &mut BTreeSet<String>) {
	match value {
		Value::String(text) if text.contains(THEIRS) => drop(found.insert(at.to_owned())),
		Value::Array(all) => all.iter().for_each(|part| holds_theirs(part, at, found)),
		Value::Object(all) => all.iter().for_each(|(name, part)| holds_theirs(part, &format!("{at}/{name}"), found)),
		_ => {}
	}
}

/// The fields for text that nobody has filled. A new field is here until the test writes it, and only then does
/// the test see whether an erasure takes it away.
async fn unwritten(guild: &Guild) -> Outcome<BTreeSet<String>> {
	let contract: Value = serde_json::from_str(include_str!("../../../spec/openapi.json"))?;
	let (schemas, mut left) = (&contract["components"]["schemas"], BTreeSet::new());
	for (kind, name, within) in [
		("artifacts", "Artifact", "artifact"),
		("asks", "Ask", "ask"),
		("comments", "Comment", "comment"),
		("contracts", "Contract", "contract"),
		("contract_versions", "Source", "version/source"),
		("contract_versions", "Outline", "version/outline"),
		("guidance", "Guidance", "guidance"),
		("history", "HistoryEntry", "entry"),
		("logs", "LogEntry", "entries"),
		("runs", "Run", "run"),
		("triggers", "Trigger", "trigger"),
		("work_items", "WorkItem", "item"),
	] {
		let (mut takes, mut has) = (BTreeSet::new(), BTreeSet::new());
		takes_text(schemas, &schemas[name], kind, &[name], &mut takes);
		assert!(!takes.is_empty(), "{name} is not in the contract");
		guild
			.all(kind)
			.await?
			.iter()
			.for_each(|doc| holds_theirs(doc.pointer(&format!("/{within}")).unwrap_or(&Value::Null), kind, &mut has));
		left.extend(takes.into_iter().filter(|field| {
			!has.iter()
				.any(|at| at.strip_prefix(field.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
		}));
	}
	Ok(left)
}

/// Bob becomes an owner and takes Alice out.
async fn take_over(office: &Office, bob: &Client) -> Outcome {
	let id = &office.workspace.id;
	office.person.put_member(id, "bob", &PutMember::new("Bob", Role::Owner)).await?;
	bob.remove_member(id, "alice").await?;
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_says_who_an_erased_person_was() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let (id, alice, bob, root) = (&office.workspace.id, &office.person, person(&guild, "bob"), person(&guild, "root"));
	let role = |role| PutMember::new("Bob", role);
	alice.put_member(id, "bob", &role(Role::Admin)).await?;
	let [item, _] = write(&office, &bob).await?;
	let member = alice.get_me().await?.memberships[0].member_id.clone();
	// NyxID says her name with each request.
	let named = person(&guild, "alice~Alice Liddell");
	named.get_workspace(id).await?;
	assert_eq!(holding(&guild, "Liddell").await?, ["members"]);
	let to_her =
		CreateComment { text: "Look".into(), reply_to: None, mentions: vec![member.clone()], mentioned_agents: vec![] };
	bob.create_comment(id, &item, &to_her, &random()).await?;
	alice
		.create_comment(
			id,
			&item,
			&CreateComment { text: "Hi".into(), reply_to: None, mentions: vec![], mentioned_agents: vec![] },
			"key",
		)
		.await?;

	// What leads to her message in a chat goes with her too.
	let task = alice.create_work_item(id, &office.task(0), &random()).await?.id;
	let run = Held::from(&office.worker(0).claim_work_item(id, &task, &claim(None), &random()).await?);
	let question = CreateAsk {
		to: Party::Member(member.clone()),
		text: "Which?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = office.worker(0).during(&run).create_ask(id, &task, &question, &random()).await?;
	let answer = AnswerToConfirm::new(id, &ask, Answer::Question { text: "This one".into(), note: None });
	let entry = serde_json::to_vec(&answer.confirmed(ConfirmedBy::PrivateChat, "chat-7f3a"))?;
	let token = format!("dev-answer-{}.alice", URL_SAFE_NO_PAD.encode(entry));
	client(&guild.url, &token).send_confirmed(&answer, &random()).await?;
	assert_eq!(holding(&guild, "chat-7f3a").await?, ["audit"]);

	let service = &office.runtime;
	assert_eq!(
		code(service.create_erasure(&erase(&office, "alice"), &random()).await),
		Some(ErrorCode::PersonRequired)
	);
	assert_eq!(code(service.list_erasures(&PageQuery::default()).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(root.create_erasure(&erase(&office, "carol"), &random()).await), Some(ErrorCode::NotFound));
	let refused = root.create_erasure(&erase(&office, "alice"), &random()).await.unwrap_err().to_string();
	assert!(refused.contains(&format!("{id} needs a new owner")), "{refused}");
	alice.put_member(id, "bob", &role(Role::Owner)).await?;
	let refused = root.create_erasure(&erase(&office, "alice"), &random()).await.unwrap_err().to_string();
	assert!(refused.contains("Remove the person"), "{refused}");
	let whole = CreateErasure { erase_workspace: true, ..erase(&office, "alice") };
	assert_eq!(code(root.create_erasure(&whole, &random()).await), Some(ErrorCode::InvalidState));
	alice.create_invitation(id, &CreateInvitation { role: Role::Member }, &random()).await?;
	bob.remove_member(id, "alice").await?;
	assert_eq!(guild.all("invitations").await?, Vec::<Value>::new());
	// The workspace went to Bob. Before that rule it still belonged to someone who had left.
	assert_eq!(holding(&guild, "alice").await?, ["agents", "audit", "inbox", "members", "runtimes"]);
	guild.edit("workspaces", id.as_str(), |doc| doc["workspace"]["owner"]["id"] = "alice".into()).await?;
	assert_eq!(holding(&guild, "alice").await?, ["agents", "audit", "inbox", "members", "runtimes", "workspaces"]);
	let answers = async || {
		let answers = guild.all("replays").await?;
		Outcome::Ok(answers.iter().filter(|doc| doc["by"] == guild_service::erasure::by("alice")).count())
	};
	assert!(answers().await? > 5);

	let begun = root.create_erasure(&erase(&office, "alice"), &random()).await?;
	assert_eq!((begun.state, begun.member_id.as_ref()), (ErasureState::Running, Some(&member)));
	assert_eq!(root.create_erasure(&erase(&office, member.as_str()), &random()).await?, begun);
	let erased = bob.list_members(id, &PageQuery::default()).await?.items;
	let erased = erased.iter().find(|m| m.id == member).ok_or("the record is gone")?;
	assert_eq!((erased.display_name.as_str(), erased.active), ("Erased person", false));
	assert_eq!(erased.subject, format!("erased:{member}"));
	assert_eq!(code(bob.put_member(id, &erased.subject, &role(Role::Member)).await), Some(ErrorCode::InvalidRequest));
	// A request that was under way can still store something.
	let first_look = async || Ok(guild.all("erasures").await?[0]["looked"].as_bool().filter(|looked| *looked));
	until("it looked once", 20, first_look).await?;
	// This does not wait for the last look, which someone who is active elsewhere never gets.
	assert_eq!(bob.list_connections(id, &PageQuery::default()).await?.items, []);
	let now = jiff::Timestamp::now();
	let audit_id: AuditId = guild_service::vault::new_id(now);
	let record = json!({
		"id": audit_id, "at": now, "subject": "alice", "app": "shop",
		"operation": "putMember", "target": "alice", "request_id": "", "outcome": "denied", "fields": [],
	});
	let body = json!({ "workspace_id": id, "record": record }).to_string();
	let late = doc! { "_id": audit_id.as_str(), "i": { "workspace": id.to_string() }, "b": body };
	guild.data().await?.collection::<Document>("audit").insert_one(late).await?;

	let ended = done(&root, &begun.id).await?;
	assert!(ended.completed_at.is_some());
	assert_eq!(code(named.get_workspace(id).await), Some(ErrorCode::NotFound));
	for text in ["alice", "Alice", "Liddell", "chat-7f3a"] {
		assert_eq!(holding(&guild, text).await?, Vec::<String>::new(), "{text}");
	}
	assert_eq!(answers().await?, 0);
	assert_eq!(root.list_erasures(&PageQuery::default()).await?.items, [ended]);
	let outside = root.list_operator_audit(&PageQuery::default()).await?.items;
	let created = outside.iter().find(|r| r.operation == "createErasure" && r.outcome == AuditOutcome::Allowed);
	assert_eq!(created.ok_or("no audit record")?.target, member.as_str());
	let audit = bob.list_audit(id, &PageQuery { limit: Some(200), cursor: None }).await?.items;
	assert!(audit.iter().any(|r| r.subject == member.as_str()) && audit.iter().any(|r| r.target == member.as_str()));
	let late = audit.iter().find(|r| r.id == audit_id).ok_or("missing late record")?;
	assert_eq!(json!(late)["app"], "shop");

	// The agent is archived, its runtime is out, and the work and its text stay.
	let agent = bob.get_agent(id, &office.agents[0].id, &Default::default()).await?;
	assert_eq!((agent.state, agent.name.as_str()), (AgentState::Archived, "Erased agent"));
	assert_eq!(bob.list_connections(id, &PageQuery::default()).await?.items, []);
	let runtime = &guild.all("runtimes").await?[0]["runtime"];
	assert_eq!((&runtime["state"], &runtime["name"]), (&json!("archived"), &json!("Erased runtime")));
	assert_eq!(bob.list_comments(id, &item, &CommentQuery::default()).await?.items[0].text, said(THEIRS, "comment"));
	assert_eq!(bob.get_work_item(id, item.as_str()).await?.goal, said(THEIRS, "better goal"));
	let events = bob.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	let told = events.iter().any(|event| match &event.body {
		EventBody::MemberUpdated(change) => {
			change.change.id == member && change.change.fields.contains(&"subject".into())
		}
		_ => false,
	});
	assert!(told, "nobody was told");

	// They can come back as someone new.
	let again = bob.put_member(id, "alice", &role(Role::Member)).await?;
	assert_ne!(again.id, member);
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn every_workspace_that_knows_a_person_is_found() -> Outcome {
	let guild = Guild::start(2).await?;
	let (alice, bob, root) = (person(&guild, "alice"), person(&guild, "bob"), person(&guild, "root"));
	let member = |role, name: &str| PutMember::new(name, role);
	let mut places = vec![];
	for n in 0..5 {
		let office = open(&guild).await?;
		let id = office.workspace.id.clone();
		alice.put_member(&id, "bob", &member(Role::Owner, "Bob")).await?;
		// She stays in the first one.
		if n > 0 {
			bob.remove_member(&id, "alice").await?;
		}
		places.push(id);
	}
	let wanted = |subject: &str, limit, cursor| FindPersonRecords { subject: subject.into(), limit, cursor };
	let all = wanted("alice", None, None);
	let service = client(&guild.url, "dev-service-svc");
	assert_eq!(code(service.find_person_records(&all).await), Some(ErrorCode::PersonRequired));

	let (mut found, mut cursor) = (vec![], None);
	loop {
		let page = root.find_person_records(&wanted("alice", Some(2), cursor)).await?;
		assert!(page.items.len() <= 2);
		found.extend(page.items);
		cursor = page.next_cursor;
		if cursor.is_none() {
			break;
		}
	}
	let seen: std::collections::BTreeMap<_, _> = found.iter().map(|r| (r.workspace_id.clone(), r.active)).collect();
	let expected = places.iter().enumerate().map(|(n, id)| (id.clone(), n == 0)).collect();
	assert_eq!((found.len(), seen), (5, expected));
	assert_eq!(root.find_person_records(&wanted("ali", None, None)).await?.items, []);

	// An older version stored this one. No answer may leave it out.
	let members = guild.data().await?.collection::<Document>("members");
	let old = doc! { "$set": { "i.v": 1_i64 }, "$unset": { "i.person": "" } };
	let changed = members.update_one(doc! { "_id": format!("{}/alice", places[4]) }, old).await?;
	assert_eq!(changed.modified_count, 1);
	let answer = async || match root.find_person_records(&all).await {
		Ok(page) => {
			assert_eq!(page.items.len(), 5, "a workspace is missing");
			Ok(Some(()))
		}
		Err(refused) if refused.code() == Some(ErrorCode::Unavailable) => Ok(None),
		Err(error) => Err(error.into()),
	};
	until("the older record is ready", 60, answer).await?;

	bob.remove_member(&places[0], "alice").await?;
	let mut begun = vec![];
	for record in root.find_person_records(&all).await?.items {
		let (workspace_id, member) = (record.workspace_id, record.member_id.to_string());
		let wanted = CreateErasure { workspace_id, member, erase_text: false, erase_workspace: false, new_owner: None };
		begun.push(root.create_erasure(&wanted, &random()).await?.id);
	}
	for id in begun {
		done(&root, &id).await?;
	}
	assert_eq!(root.find_person_records(&all).await?.items, []);
	assert_eq!(holding(&guild, "alice").await?, Vec::<String>::new(), "the question brought the person back");
	let asked = root.list_operator_audit(&PageQuery { limit: Some(200), cursor: None }).await?.items;
	assert!(asked.iter().any(|record| record.operation == "findPersonRecords" && record.target.is_empty()));
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn their_text_goes_when_asked_and_no_other_text() -> Outcome {
	let guild =
		Guild::with(2, vec![("GUILD_CONTRACTS", "true".into()), ("GUILD_REVIEWED_CONTRACTS", "true".into())]).await?;
	let office = open(&guild).await?;
	let (id, bob, root) = (&office.workspace.id, person(&guild, "bob"), person(&guild, "root"));
	office.person.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	let [first, second] = write(&office, &bob).await?;
	let bobs = agent_of(&office, &bob).await?;
	answer(&office, &bobs).await?;
	pass_on(&office, &bob, &bobs).await?;
	let news = fire(&guild, &office).await?;
	let team = json!({
		"name": "Site", "leader": { "type": "agent", "id": office.agents[0].id }, "routing": "open",
		"external_id": "example.com:site",
	});
	let team = office.person.create_department(id, &serde_json::from_value(team)?, &random()).await?;
	let files = |text: &str| CreateContract::Source {
		outline: json!({
			"name":text, "limits":{"steps":2,"at_once":1,"days":1},
			"reviewed":{
				"replans":2,"repairs":3,"vote_input":text,
				"plan_input":text,"delegate_input":text,"replan_choice":text
			},
			"needs":[{"name":"value","type":"choice","about":text,"required":true,"choices":[text]}],
			"roles":[{"name":"role","about":text}],"commands":["lint"],
			"steps":[
				{"number":1,"kind":"work","name":text,"role":"role","gives":value(text.into())},
				{"number":2,"kind":"decide","name":text,"role":"role","options":[text],"release":text}
			],
			"states":[{"number":1,"name":text,"phase":"Building","steps":[1,2],"next":[{"to":1,"when":text}]}]
		})
		.to_string(),
		source: text.into(),
	};
	let contract = office.person.create_contract(id, &files(THEIRS), &random()).await?;
	guild.build_contract(id, &contract.id).await?;
	guild
		.edit("contract_versions", &format!("{id}/{}/0000000001", contract.id), |doc| {
			doc["build_status"] = json!({"state":"built","reason":THEIRS});
			doc["tries"] = json!(1);
		})
		.await?;
	let version = office.person.get_contract_version(id, &contract.id, 1).await?;
	assert_eq!(version.outline.states[0].phase.as_deref(), Some("Building"));
	let reviewed = version.outline.reviewed.as_ref().unwrap();
	assert_eq!(reviewed.vote_input, THEIRS);
	assert_eq!(reviewed.replan_choice.as_deref(), Some(THEIRS));
	let wanted = ApproveContract {
		hash: version.hash.clone(),
		roles: [("role".into(), Assignee::Member(office.workspace.escalation_contact.clone()))].into(),
		checks: [("lint".into(), office.agents[0].id.clone())].into(),
	};
	let approved = bob.approve_contract(id, &contract.id, 1, &wanted).await?;
	assert!(approved.approval.is_some() && approved.build.is_some() && approved.proven);
	assert!(!approved.promises.is_empty() && !approved.problems.is_empty() && !approved.examples.is_empty());
	let next = bob.publish_contract_version(id, &contract.id, &files(OTHERS), &random()).await?;
	// No text of a person: names that Guild or a service gave, the roles of a department, and words that have to be of
	// a certain form.
	let none = [
		"artifacts/sha256",
		"asks/answer/assignee/role",
		"asks/spend_reporter",
		// A phase must name one of the library blocks.
		"contract_versions/states/phase",
		"contracts/built_in",
		"history/change/field",
		"runs/spend_reporter",
		"triggers/source/cron",
		"triggers/source/time_zone",
		"triggers/template/assignee/role",
		"triggers/template/review/role",
		"work_items/assignee/role",
		"work_items/creator_ref",
		"work_items/key",
		"work_items/notes/detail",
		"work_items/notes/review/reviewer/role",
		"work_items/review/role",
		"work_items/reviews/reviewer/role",
		// The run fixture checks the removal of step names and closed questions in contract_runs.rs.
		"work_items/step/name",
	];
	assert_eq!(unwritten(&guild).await?, none.map(str::to_owned).into());
	take_over(&office, &bob).await?;
	// A batch that waits for a receiver repeats the text of events.
	let copy = json!({ "id": "dlv_01jgfj0000e8g9q8q8q8q8q8q8", "through": "0000000000000000003", "scopes": [], "body": THEIRS });
	guild.edit("connections", &format!("{id}/{}", office.runtime_id), |doc| doc["batch"] = copy).await?;
	let before = holding(&guild, THEIRS).await?;
	let kinds = [
		"artifacts",
		"asks",
		"comments",
		"connections",
		"contract_versions",
		"contracts",
		"events",
		"guidance",
		"history",
		"logs",
		"runs",
		"triggers",
		"work_items",
	];
	assert_eq!(before, kinds);
	let others = async || {
		let mut count = 0;
		for kind in kinds {
			count += guild.all(kind).await?.iter().map(|d| d.to_string().matches(OTHERS).count()).sum::<usize>();
		}
		Outcome::Ok(count)
	};
	let count = others().await?;

	let plain = root.create_erasure(&erase(&office, "alice"), &random()).await?;
	done(&root, &plain.id).await?;
	assert!(holding(&guild, THEIRS).await?.len() >= 10, "the text went although nobody asked");
	let wanted = CreateErasure { erase_text: true, ..erase(&office, plain.member_id.as_ref().unwrap().as_str()) };
	let begun = root.create_erasure(&wanted, &random()).await?;
	assert_ne!(begun.id, plain.id);
	done(&root, &begun.id).await?;
	assert_eq!(holding(&guild, THEIRS).await?, Vec::<String>::new());
	for (label, found) in [(THEIRS, false), (OTHERS, true)] {
		let query = WorkItemQuery { label: Some(label.into()), ..Default::default() };
		assert_eq!(!bob.list_work_items(id, &query).await?.items.is_empty(), found, "{label}");
	}
	assert_eq!(others().await?, count, "text of someone else went or came");

	let erased = bob.get_contract(id, &contract.id).await?;
	assert_eq!(erased.name, "Erased");
	assert!(erased.approved_version.is_none());
	let erased = bob.get_contract_version(id, &contract.id, 1).await?;
	assert_eq!(erased.hash, version.hash);
	assert_eq!(erased.state, VersionState::Refused);
	assert!(erased.outline.states.is_empty());
	assert!(erased.outline.reviewed.is_none());
	assert!(erased.source.is_none() && erased.approval.is_none() && erased.build.is_none());
	assert!(!erased.proven && erased.promises.is_empty() && erased.problems.is_empty() && erased.examples.is_empty());
	let other = bob.get_contract_version(id, &contract.id, next.number).await?;
	assert_eq!(other.outline.states[0].phase.as_deref(), Some("Building"));
	assert_eq!(other.outline.reviewed.unwrap().vote_input, OTHERS);
	assert_eq!(other.source.unwrap().rust, OTHERS);
	let hers = bob.get_work_item(id, first.as_str()).await?;
	assert_eq!((hers.title, hers.goal.as_str()), (said(OTHERS, "better title"), "Erased"));
	let his = bob.get_work_item(id, second.as_str()).await?;
	assert_eq!((his.title.as_str(), his.goal), ("Erased", said(OTHERS, "better goal")));
	assert_eq!(his.result.ok_or("the result is gone")?.summary, "Erased");
	let news = bob.get_work_item(id, news.as_str()).await?;
	assert_eq!((news.title.as_str(), news.goal.as_str()), ("Erased", "Erased"));
	assert_eq!(news.input, Some(json!({ "news": said(OTHERS, "news") })), "whoever sent the message wrote this");
	let named = ExternalIdQuery { external_id: team.external_id, ..Default::default() };
	assert_eq!(bob.list_departments(id, &named).await?.items.len(), 1, "a product does not find what it made");
	let events = bob.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	let update =
		|event: &Event| matches!(&event.body, EventBody::WorkItemUpdated(u) if u.fields.contains(&"goal".into()));
	assert!(update(events.iter().rfind(|event| event.subject == first.to_string()).ok_or("no event")?));
	check_records(&guild).await?;
	guild.clean().await
}

/// One person can write more about a work item than fits into one transaction. So it goes in parts, and nobody may see
/// that from outside: not when Guild stops between two of them, not when two replicas do it at once, and not when others
/// go on with the work meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn very_much_text_goes_in_parts_whatever_happens_meanwhile() -> Outcome {
	const COMMENTS: usize = 150;
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let (id, alice, bob) = (&office.workspace.id, &office.person, person(&guild, "bob"));
	alice.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	let item = alice.create_work_item(id, &task(&office, THEIRS), &random()).await?;
	// 9 MB of comments, and as much in the history.
	let long = |what: &str| format!("{} {}", said(THEIRS, what), "字".repeat(19_900));
	let comment = |text| CreateComment { text, reply_to: None, mentions: vec![], mentioned_agents: vec![] };
	let write = async |_| alice.create_comment(id, &item.id, &comment(long("comment")), &random()).await;
	few_at_a_time((0..COMMENTS).map(write)).await?;
	let mut revision = item.revision;
	for n in 0..70 {
		let goal = UpdateWorkItem { goal: Some(long(&format!("goal {n}"))), ..Default::default() };
		revision = alice.update_work_item(id, &item.id, revision, &goal, &random()).await?.revision;
	}
	let his = bob.create_comment(id, &item.id, &comment(said(OTHERS, "comment")), &random()).await?;
	take_over(&office, &bob).await?;
	let late = guild.all("comments").await?.into_iter().find(|doc| holds(doc.to_string().as_bytes(), THEIRS));
	let mut late = late.ok_or("she wrote nothing")?;

	let root = person(&guild, "root");
	let wanted = CreateErasure { erase_text: true, ..erase(&office, "alice") };
	let begun = root.create_erasure(&wanted, &random()).await?.id;
	let hers = |docs: Vec<Value>| docs.iter().filter(|doc| doc.to_string().contains(THEIRS)).count();
	// Without opening them, which takes longer than a part.
	let data = guild.data().await?;
	let long_ones = async || -> Outcome<usize> {
		let is_long = doc! { "$expr": { "$gt": [{ "$bsonSize": "$$ROOT" }, 10_000] } };
		Ok(data.collection::<Document>("comments").count_documents(is_long).await? as usize)
	};
	let replica = &mut guild.replicas[0];
	until("a part of it is gone", 30, async || {
		assert!(!replica.ended(), "the replica exited while erasing text");
		Ok((long_ones().await? < COMMENTS).then_some(()))
	})
	.await?;
	replica.stop().await?;
	until("the replica stops", 20, async || Ok(replica.ended().then_some(()))).await?;
	let left = long_ones().await?;
	assert!((1..COMMENTS).contains(&left), "{left} comments are left, so it did not go in parts");
	// From here on it stops anywhere, also in the parts that depend on each other.
	for _ in 0..5 {
		guild.add().await?;
		tokio::time::sleep(Duration::from_millis(pick(600) as u64)).await;
		guild.replicas.last_mut().unwrap().kill().await;
	}

	// Two replicas that have just started do it both, and Bob goes on with the work.
	guild.add().await?;
	guild.add().await?;
	let url = guild.replicas.last().unwrap().url.clone();
	let (bob, root) = (client(&url, "dev-person-bob"), client(&url, "dev-person-root"));
	let running = async || Outcome::Ok(root.get_erasure(&begun).await?.state == ErasureState::Running);
	let (began, mut goals) = (Instant::now(), vec![]);
	while began.elapsed() < Duration::from_secs(2) {
		let goal = said(OTHERS, &format!("goal {}", goals.len()));
		let change = UpdateWorkItem { goal: Some(goal.clone()), ..Default::default() };
		let revision = bob.get_work_item(id, item.id.as_str()).await?.revision;
		match bob.update_work_item(id, &item.id, revision, &change, &random()).await {
			Ok(_) => goals.push(goal),
			// The erasure changed it between his look and his change.
			Err(refused) => assert_eq!(refused.code(), Some(ErrorCode::RevisionMismatch), "{refused}"),
		}
		assert!(running().await?, "it says done while a request from before can still store something");
	}
	until("all was looked at", 60, async || {
		let looked = guild.all("erasures").await?.iter().all(|doc| doc["looked"] == json!(true));
		assert!(running().await?);
		Ok(looked.then_some(()))
	})
	.await?;
	for kind in ["asks", "comments", "history", "runs", "work_items"] {
		assert_eq!(hers(guild.all(kind).await?), 0, "{kind}");
	}

	// A request of hers that began before the erasure ends only now.
	let known = late["comment"]["id"].as_str().ok_or("no id")?;
	let new = format!("{}{}", &known[..known.len() - 1], if known.ends_with('0') { '1' } else { '0' });
	late["comment"]["id"] = new.as_str().into();
	let row = doc! { "_id": format!("{id}/{new}"), "i": { "item": item.id.as_str() }, "b": late.to_string() };
	guild.data().await?.collection::<Document>("comments").insert_one(row).await?;
	assert!(running().await?);
	guild.age_erasure(&begun).await?;
	done(&root, &begun).await?;
	assert_eq!(holding(&guild, THEIRS).await?, Vec::<String>::new());

	let now = bob.get_work_item(id, item.id.as_str()).await?;
	assert_eq!(Some(&now.goal), goals.last(), "his own goal went");
	let history = guild.all("history").await?;
	let changed = history.iter().map(|doc| &doc["entry"]["change"]).filter(|change| change["field"] == json!("goal"));
	let kept: BTreeSet<&str> = changed.filter_map(|change| change["after"].as_str()).collect();
	let kept: Vec<&str> = goals.iter().map(String::as_str).filter(|goal| kept.contains(goal)).collect();
	assert_eq!(kept, goals, "his own words went from the history");
	assert!(guild.all("comments").await?.iter().any(|doc| doc["comment"]["text"] == json!(his.text)));
	check_records(&guild).await?;
	guild.clean().await
}

/// Her agent declines a work item. Then Bob names another coordinator, so there is a second question that repeats what
/// the agent said.
async fn declined_twice(guild: &Guild, office: &Office, bob: &Client) -> Outcome<WorkItemId> {
	let (id, alice) = (&office.workspace.id, &office.person);
	let item = alice.create_work_item(id, &office.task(0), &random()).await?;
	appoint(office, &agent_of(office, bob).await?.0).await?;
	let no = Decline { reason: said(THEIRS, "no") };
	office.worker(0).decline_work_item(id, &item.id, &no, &random()).await?;
	let other = json!({
		"name": "Other", "description": "", "owner": { "type": "person", "id": "alice" }, "access": "workspace",
	});
	let other = office.runtime.put_agent(id, &office.runtime_id, "other", &serde_json::from_value(other)?).await?.id;
	let other = UpdateWorkspace { coordinator: Some(Some(other)), coordinator_reads_all: true, ..Default::default() };
	bob.update_workspace(id, bob.get_workspace(id).await?.revision, &other, &random()).await?;
	let asks = guild.all("asks").await?;
	assert_eq!(asks.iter().filter(|doc| doc.to_string().contains(&no.reason)).count(), 2);
	Ok(item.id)
}

/// Everything was looked at once. It is not done before no request from before can store something.
async fn looked(guild: &Guild) -> Outcome {
	until("all was looked at", 60, async || {
		Ok(guild.all("erasures").await?.iter().all(|doc| doc["looked"] == json!(true)).then_some(()))
	})
	.await
}

/// Bob changes the work item after the erasure has read who wrote what in it, and before it takes anything out.
#[tokio::test(flavor = "multi_thread")]
async fn what_changes_during_an_erasure_stays() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let (id, alice, bob) = (&office.workspace.id, &office.person, person(&guild, "bob"));
	alice.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	let item = alice.create_work_item(id, &task(&office, THEIRS), &random()).await?;
	// More than the erasure reads at a time.
	let mut revision = item.revision;
	for n in 0..40 {
		let goal = format!("{} {}", said(THEIRS, &format!("goal {n}")), "字".repeat(19_900));
		let goal = UpdateWorkItem { goal: Some(goal), ..Default::default() };
		revision = alice.update_work_item(id, &item.id, revision, &goal, &random()).await?.revision;
	}
	take_over(&office, &bob).await?;
	guild.replicas[0].kill().await;
	let line = Line::listening(mongodb_port()).await?;
	guild.settings = vec![("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port))];
	guild.add().await?;

	let root = person(&guild, "root");
	let revision = bob.get_work_item(id, item.id.as_str()).await?.revision;
	line.hold(Stall::With(SEARCH_ASKS));
	let wanted = CreateErasure { erase_text: true, ..erase(&office, "alice") };
	let begun = root.create_erasure(&wanted, &random()).await?.id;
	// It reads the history first and then the asks.
	let mut heard = vec![];
	until("it has read the history", 30, async || {
		heard.extend(line.heard().into_iter().filter(|asked| asked.transaction.is_some()).map(|asked| asked.what));
		let history = heard.iter().position(|what| what == "find history");
		Ok(history.filter(|from| heard[*from..].iter().any(|what| what == "find asks")).map(drop))
	})
	.await?;
	let his = UpdateWorkItem { goal: Some(said(OTHERS, "goal")), ..Default::default() };
	bob.update_work_item(id, &item.id, revision, &his, &random()).await?;
	line.hold(Stall::Nothing);
	looked(&guild).await?;
	assert_eq!(Some(bob.get_work_item(id, item.id.as_str()).await?.goal), his.goal);
	guild.age_erasure(&begun).await?;
	done(&root, &begun).await?;
	assert_eq!(holding(&guild, THEIRS).await?, Vec::<String>::new());
	check_records(&guild).await?;
	guild.clean().await
}

/// Two questions repeat what her agent said, and many others lie between them. If the entry in the history went first, a
/// replica that stops there would leave words that nobody knows as hers any more.
#[tokio::test(flavor = "multi_thread")]
async fn no_repeated_word_stays_if_an_erasure_stops_halfway() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let (id, alice, bob) = (&office.workspace.id, &office.person, person(&guild, "bob"));
	alice.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	let item = declined_twice(&guild, &office, &bob).await?;
	ask_much_after_the_first(&guild, id, &item).await?;
	take_over(&office, &bob).await?;
	let [entry] = &with_her_reason(&guild, "history").await?[..] else { return Err("not one entry has it".into()) };
	stops_after(&mut guild, &office, "history", entry).await?;
	guild.clean().await
}

/// Work comes back because her agent declines it, and Guild repeats her reason in a later question. There it stands under
/// the name of somebody else.
#[tokio::test(flavor = "multi_thread")]
async fn no_repeated_word_stays_if_an_erasure_stops_between_two_questions() -> Outcome {
	stops_within("asks").await
}

/// The same with two entries of the history.
#[tokio::test(flavor = "multi_thread")]
async fn no_repeated_word_stays_if_an_erasure_stops_within_the_history() -> Outcome {
	stops_within("history").await
}

async fn stops_within(kind: &str) -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let (id, bob) = (&office.workspace.id, person(&guild, "bob"));
	office.person.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	let (his, _) = agent_of(&office, &bob).await?;
	appoint(&office, &his).await?;
	if kind == "asks" {
		asked_twice(&guild, &office, &bob).await?
	} else {
		sent_twice(&office, &bob, his).await?
	}
	let two = async || Ok(Some(with_her_reason(&guild, kind).await?).filter(|places| places.len() == 2));
	let first = &until("Guild repeats her reason", 30, two).await?[0];
	take_over(&office, &bob).await?;
	stops_after(&mut guild, &office, kind, first).await?;
	guild.clean().await
}

/// A person is asked because it came back too often. When they let it go on, the coordinator is asked, too.
async fn asked_twice(guild: &Guild, office: &Office, bob: &Client) -> Outcome {
	let id = &office.workspace.id;
	let limits = Limits { max_returns: Some(1), ..Default::default() };
	let item = bob.create_work_item(id, &CreateWorkItem { limits, ..office.task(0) }, &random()).await?;
	let no = Decline { reason: said(THEIRS, "no") };
	let stopped = office.worker(0).decline_work_item(id, &item.id, &no, &random()).await?;
	let Some(WaitFor::Decision { ask_id }) = stopped.waiting_for else { return Err("nobody was asked".into()) };
	ask_much_after_the_first(guild, id, &item.id).await?;
	let answer = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	bob.answer_ask(id, &ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
	Ok(())
}

/// The department of the work is closed when she declines it, so it goes to the coordinator, who is asked when its time
/// has come. Before that, the department is back and the coordinator goes.
async fn sent_twice(office: &Office, bob: &Client, leader: AgentId) -> Outcome {
	let id = &office.workspace.id;
	let team = json!({ "name": "Site", "leader": Party::Agent(leader), "routing": "leader" });
	let team = bob.create_department(id, &serde_json::from_value(team)?, &random()).await?;
	let later = Timestamp(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1));
	let task = CreateWorkItem { department_id: Some(team.id.clone()), not_before: Some(later), ..office.task(0) };
	let item = bob.create_work_item(id, &task, &random()).await?;
	let becomes = |state| UpdateDepartment { state: Some(state), ..Default::default() };
	let team = bob.update_department(id, &team.id, team.revision, &becomes(Lifecycle::Archived), &random()).await?;
	let no = Decline { reason: said(THEIRS, "no") };
	let mut revision = office.worker(0).decline_work_item(id, &item.id, &no, &random()).await?.revision;
	for n in 0..40 {
		let goal = UpdateWorkItem { goal: Some(format!("{n} {}", "字".repeat(19_900))), ..Default::default() };
		revision = bob.update_work_item(id, &item.id, revision, &goal, &random()).await?.revision;
	}
	bob.update_department(id, &team.id, team.revision, &becomes(Lifecycle::Active), &random()).await?;
	let nobody = UpdateWorkspace { coordinator: Some(None), ..Default::default() };
	bob.update_workspace(id, bob.get_workspace(id).await?.revision, &nobody, &random()).await?;
	Ok(())
}

/// The keys of the records in which her agent's reason to decline stands, in their order.
async fn with_her_reason(guild: &Guild, kind: &str) -> Outcome<Vec<String>> {
	let (data, keys) = (guild.data().await?, guild.data_keys().await?);
	let mut found = data.collection::<Document>(kind).find(doc! {}).sort(doc! { "_id": 1 }).await?;
	let mut with = vec![];
	while found.advance().await? {
		let row = found.deserialize_current()?;
		if opened(&keys, kind, &row)?.to_string().contains(&said(THEIRS, "no")) {
			with.push(row.get_str("_id")?.to_owned());
		}
	}
	Ok(with)
}

/// More questions than an erasure reads at a time, right behind the first one. They have no text of hers.
async fn ask_much_after_the_first(guild: &Guild, id: &WorkspaceId, item: &WorkItemId) -> Outcome {
	let asks = guild.all("asks").await?;
	let first = asks[0]["ask"]["id"].as_str().ok_or("no id")?;
	let others = (0..60).map(|n| {
		let (mut ask, other) = (asks[0].clone(), format!("{}zzzzzzzzzzzz{:0>4}", &first[..14], n));
		(ask["ask"]["id"], ask["ask"]["state"]) = (other.as_str().into(), "canceled".into());
		let long = AskBody::Question { text: "字".repeat(20_000), choices: vec![], closed: false };
		ask["ask"]["body"] = serde_json::to_value(long).unwrap();
		doc! { "_id": format!("{id}/{other}"), "i": { "item": item.as_str() }, "b": ask.to_string() }
	});
	guild.data().await?.collection::<Document>("asks").insert_many(others).await?;
	Ok(())
}

/// The replica that erases Alice dies as soon as it has changed this record. Another one goes on, and nothing of hers
/// is left.
async fn stops_after(guild: &mut Guild, office: &Office, kind: &str, record: &str) -> Outcome {
	guild.replicas[0].kill().await;
	let line = Line::to(mongodb_port()).await?;
	guild.settings = vec![("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port))];
	guild.add().await?;
	line.slow(Duration::from_millis(20));
	let table = guild.data().await?.collection::<Document>(kind);
	let stored = async || table.find_one(doc! { "_id": record }).await;
	let before = stored().await?.ok_or("no such record")?;
	let root = person(guild, "root");
	let wanted = CreateErasure { erase_text: true, ..erase(office, "alice") };
	let begun = root.create_erasure(&wanted, &random()).await?.id;
	// The next step comes a few hundredths of a second later.
	let changed = async {
		while stored().await?.as_ref() == Some(&before) {
			tokio::time::sleep(Duration::from_millis(1)).await;
		}
		Outcome::Ok(())
	};
	tokio::time::timeout(Duration::from_secs(60), changed).await.map_err(|_| "it does not change the record")??;
	guild.replicas[1].kill().await;
	guild.settings.clear();
	guild.add().await?;
	guild.age_erasure(&begun).await?;
	done(&root, &begun).await?;
	assert_eq!(holding(guild, THEIRS).await?, Vec::<String>::new());
	Ok(())
}

/// Alice ends the next pause of work that still runs. Her note is on the run, and only a pause brings it into the
/// history.
#[tokio::test(flavor = "multi_thread")]
async fn a_note_to_a_run_belongs_to_whoever_said_it() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let (id, alice, bob) = (&office.workspace.id, &office.person, person(&guild, "bob"));
	let her = alice.get_me().await?.memberships[0].member_id.clone();
	alice.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	let (agent, his) = agent_of(&office, &bob).await?;
	let task = CreateWorkItem { assignee: Some(Assignee::Agent(agent)), ..office.task(0) };
	let run_with = async |who: &Client, whose: &str, old: bool, pauses: bool| -> Outcome<WorkItemId> {
		let item = bob.create_work_item(id, &task, &random()).await?.id;
		let held = Held::from(&his.claim_work_item(id, &item, &claim(None), &random()).await?);
		let note = said(whose, &format!("go on {old} {pauses}"));
		let go_on = Resume { run_id: Some(held.run_id.clone()), note };
		who.resume_work_item(id, &item, &go_on, &random()).await?;
		if old {
			// An older version does not store who said it.
			let forget = |doc: &mut Value| drop(doc["resumed"].as_object_mut().unwrap().remove("by"));
			guild.edit("runs", &format!("{id}/{}", held.run_id), forget).await?;
		}
		if pauses {
			let until = WaitFor::Authorization { reason: "A sign-in".into(), url: None };
			his.pause_run(&held, &Pause { until, continuation: None, usage: None }, &random()).await?;
		} else {
			let result = Submission { summary: "Done".into(), output: None };
			let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
			his.submit_run(&held, &submit, &random()).await?;
		}
		Ok(item)
	};
	let paused = run_with(alice, THEIRS, false, true).await?;
	for (old, pauses) in [(true, true), (false, false), (true, false)] {
		run_with(alice, THEIRS, old, pauses).await?;
	}
	run_with(&bob, OTHERS, false, true).await?;
	run_with(&bob, OTHERS, false, false).await?;

	let history = bob.list_work_item_history(id, &paused, &PageQuery::default()).await?.items;
	let resumed = |entry: &&HistoryEntry| matches!(entry.change, HistoryChange::Moved { cause: Cause::Resume, .. });
	let resumed = history.iter().find(resumed).ok_or("it did not go on")?;
	assert_eq!((&resumed.actor, &resumed.note), (&Actor::Member(her), &Some(said(THEIRS, "go on false true"))));
	take_over(&office, &bob).await?;
	assert_eq!(holding(&guild, THEIRS).await?, ["history", "runs"]);
	let his = async || {
		let all = guild.snapshot(["history", "runs"]).await?;
		Outcome::Ok(all.iter().flatten().filter(|doc| doc.to_string().contains(OTHERS)).count())
	};
	assert_eq!(his().await?, 3);
	let root = person(&guild, "root");
	let wanted = CreateErasure { erase_text: true, ..erase(&office, "alice") };
	let begun = root.create_erasure(&wanted, &random()).await?.id;
	guild.age_erasure(&begun).await?;
	done(&root, &begun).await?;
	assert_eq!((holding(&guild, THEIRS).await?, his().await?), (vec![], 3));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_goes_with_its_only_person_also_after_a_crash() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let (id, root) = (&office.workspace.id, person(&guild, "root"));
	let other = open(&guild).await?;
	other.person.put_member(&other.workspace.id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let kept = other.assign(0).await?;
	// Someone who left before still has entries.
	office.person.put_member(id, "carol", &PutMember::new("Carol", Role::Member)).await?;
	let carol = person(&guild, "carol");
	let carol_id = carol.get_me().await?.memberships[0].member_id.clone();
	let to_carol = CreateWorkItem { assignee: Some(Assignee::Member(carol_id)), ..office.task(0) };
	office.person.create_work_item(id, &to_carol, &random()).await?;
	assert_eq!(carol.list_inbox(&InboxQuery::default()).await?.items.len(), 1);
	office.person.remove_member(id, "carol").await?;
	office.person.create_invitation(id, &CreateInvitation { role: Role::Member }, &random()).await?;
	for _ in 0..150 {
		office.assign(0).await?;
	}
	let from_start = StreamQuery { after: Sequence::new(0), ..Default::default() };
	let mut stream = office.person.stream_events(id, &from_start).await?;
	assert!(next(&mut stream, 10).await?.is_some());

	let refused = root.create_erasure(&erase(&office, "alice"), &random()).await.unwrap_err();
	assert_eq!(refused.code(), Some(ErrorCode::InvalidState));
	assert!(refused.to_string().contains("erase_workspace"), "{refused}");
	assert_eq!(office.person.get_workspace(id).await?.id, *id);
	let whole = CreateErasure { erase_workspace: true, ..erase(&office, "alice") };
	let begun = root.create_erasure(&whole, "once").await?;
	assert_eq!(code(office.person.get_workspace(id).await), Some(ErrorCode::NotFound));
	assert_eq!(office.person.get_me().await?.memberships.len(), 1);
	guild.replicas[0].kill().await;
	assert!(!holding(&guild, id.as_str()).await?.is_empty());

	guild.add().await?;
	let root = client(&guild.replicas.last().unwrap().url, "dev-person-root");
	assert_eq!(root.create_erasure(&whole, "once").await?.id, begun.id);
	done(&root, &begun.id).await?;
	assert_eq!(holding(&guild, id.as_str()).await?, ["erasures"]);
	assert_eq!(
		root.create_erasure(&CreateErasure { member: begun.member_id.unwrap().to_string(), ..whole }, &random())
			.await?
			.id,
		begun.id
	);

	// The other workspace and her runtimes stay, because she still works there.
	let alice = client(&guild.replicas.last().unwrap().url, "dev-person-alice");
	assert_eq!(alice.get_work_item(&other.workspace.id, kept.id.as_str()).await?.goal, kept.goal);
	assert_eq!(alice.get_me().await?.runtimes.len(), 2);
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_erased_agent_does_not_come_back() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let (id, alice, bob, root) = (&office.workspace.id, &office.person, person(&guild, "bob"), person(&guild, "root"));
	alice.put_member(id, "bob", &PutMember::new("Bob", Role::Owner)).await?;
	let product = CreateRuntime {
		name: "Product".into(),
		principal: Some("svc".into()),
		visibility: Some(RuntimeVisibility::Public),
		delivery: Delivery::Stream,
		external_id: None,
	};
	let product = root.create_runtime(&product, &random()).await?.runtime.id;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
	alice.put_connection(id, &product, &scopes).await?;
	let put = async |external_id: &str, owner: &str| {
		let agent = PutAgent {
			name: "worker".into(),
			description: String::new(),
			model: None,
			owner: NewAgentOwner::Person(owner.into()),
			access: None,
			state: None,
			takes_work: None,
			scopes: None,
			max_concurrent_runs: None,
			capabilities: vec![],
			supports: vec![],
			skills: vec![],
			resources: vec![],
			extensions: Default::default(),
		};
		office.runtime.put_agent(id, &product, external_id, &agent).await
	};
	// So many that some still have their old id when the next request comes.
	let mut hers = vec![];
	for n in 0..40 {
		hers.push(put(&format!("share-{n}"), "alice").await?.id);
	}
	bob.archive_agent(id, &product, "share-0").await?;
	assert!(bob.get_agent(id, &hers[0], &Default::default()).await?.removed.is_some());
	// This one has no runtime that could forget it.
	let session = json!({ "agent": { "name": "s", "owner": { "type": "person", "id": "alice" } }, "key_id": "k" });
	let session = alice.create_agent(id, &serde_json::from_value(session)?, &random()).await?;
	assert_eq!((session.key_ids.len(), session.keys.len()), (1, 1));
	bob.remove_member(id, "alice").await?;
	let begun = root.create_erasure(&erase(&office, "alice"), &random()).await?;
	for n in (0..40).rev() {
		// A product that has forgotten her archives by the id alone. The erasure goes on.
		office.runtime.archive_agent(id, &product, &format!("share-{n}")).await?;
		match put(&format!("share-{n}"), "bob").await {
			Ok(agent) => assert!(!hers.contains(&agent.id), "{n}"),
			Err(refused) => assert_eq!(refused.code(), Some(ErrorCode::InvalidState), "{refused}"),
		}
	}
	done(&root, &begun.id).await?;
	for (n, erased) in hers.iter().enumerate() {
		let left = bob.get_agent(id, erased, &Default::default()).await?;
		assert_eq!((left.state, left.name.as_str()), (AgentState::Archived, "Erased agent"));
		assert!(left.removed.is_none());
		assert_eq!(code(put(&left.external_id, "bob").await), Some(ErrorCode::InvalidRequest));
		assert_ne!(put(&format!("share-{n}"), "bob").await?.id, *erased);
		office.runtime.archive_agent(id, &product, &left.external_id).await?;
		assert_eq!(bob.get_agent(id, erased, &Default::default()).await?, left);
	}
	let left = bob.get_agent(id, &session.id, &Default::default()).await?;
	assert_eq!((left.state, left.name.as_str()), (AgentState::Archived, "Erased agent"));
	assert!(left.calls_by_itself && left.key_ids.is_empty() && left.keys.is_empty());
	for external_id in [&session.external_id, &left.external_id] {
		let again = serde_json::from_value(json!({ "name": "s", "owner": { "type": "workspace" } }))?;
		let refused = bob.put_agent(id, &session.runtime_id, external_id, &again).await;
		assert!(matches!(code(refused), Some(ErrorCode::NotFound | ErrorCode::Forbidden)), "{external_id}");
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_of_an_erased_workspace_ends() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let id = &office.workspace.id;
	let mut stream = office.person.stream_events(id, &StreamQuery::default()).await?;
	while next(&mut stream, 2).await.ok().flatten().is_some() {}
	let whole = CreateErasure { erase_workspace: true, ..erase(&office, "alice") };
	person(&guild, "root").create_erasure(&whole, &random()).await?;
	let ends = tokio::time::timeout(std::time::Duration::from_secs(40), async {
		loop {
			match stream.next().await {
				Ok(Some(_)) => {}
				other => return other.err().and_then(|error| error.code()),
			}
		}
	});
	assert!(matches!(ends.await?, None | Some(ErrorCode::NotFound)));
	guild.clean().await
}

/// Everything that is stored, and a way back to it.
async fn backup(guild: &Guild) -> Outcome<Vec<(String, Vec<Document>)>> {
	let data = guild.data().await?;
	let mut all = vec![];
	for name in data.list_collection_names().await? {
		let mut found = data.collection::<Document>(&name).find(doc! {}).await?;
		let mut docs = vec![];
		while found.advance().await? {
			docs.push(found.deserialize_current()?);
		}
		all.push((name, docs));
	}
	Ok(all)
}

async fn restore(guild: &Guild, backup: &[(String, Vec<Document>)]) -> Outcome {
	let data = guild.data().await?;
	for name in data.list_collection_names().await? {
		data.collection::<Document>(&name).delete_many(doc! {}).await?;
	}
	for (name, docs) in backup.iter().filter(|(_, docs)| !docs.is_empty()) {
		data.collection::<Document>(name).insert_many(docs).await?;
	}
	Ok(())
}

async fn apply(guild: &Guild, list: &str) -> Outcome<String> {
	let mut command = guild.stored_command(&["erasures", "apply"]);
	let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
	child.stdin.take().ok_or("no input")?.write_all(list.as_bytes()).await?;
	let output = child.wait_with_output().await?;
	let text = String::from_utf8(output.stdout)?;
	assert!(output.status.success(), "{text}");
	Ok(text)
}

/// Whoever was named owns the workspace again, and not whoever has the highest role in the backup.
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_backup_gets_the_same_owner() -> Outcome {
	let mut guild = Guild::with(1, vec![stored_key()]).await?;
	let office = open(&guild).await?;
	let id = &office.workspace.id;
	for (name, role) in [("bob", Role::Member), ("cara", Role::Admin)] {
		office.person.put_member(id, name, &PutMember::new(name, role)).await?;
	}
	let old = backup(&guild).await?;
	let wanted = CreateErasure { new_owner: Some("bob".into()), ..erase(&office, "alice") };
	person(&guild, "root").create_erasure(&wanted, &random()).await?;
	let (well, list) = guild.command(&["erasures", "export"]).await?;
	assert!(well && !list.contains("bob") && !list.contains("alice"), "{list}");

	guild.replicas[0].kill().await;
	restore(&guild, &old).await?;
	for round in 0..2 {
		let text = apply(&guild, &list).await?;
		assert_eq!(text.contains("is now an owner of"), round == 0, "{text}");
		assert_eq!(holding(&guild, "alice").await?, Vec::<String>::new());
		assert_eq!(guild.all("workspaces").await?[0]["workspace"]["owner"], json!({ "type": "person", "id": "bob" }));
		let members = guild.all("members").await?;
		let of =
			|who: &str| members.iter().find(|doc| doc["member"]["subject"] == who).map(|doc| &doc["member"]["role"]);
		assert_eq!((of("bob"), of("cara")), (Some(&json!("owner")), Some(&json!("admin"))));
	}
	check_records(&guild).await?;
	guild.clean().await
}

/// Guild cannot see where the list is stored. It says how old the last one is that was written.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_watches_guild_sees_that_no_new_list_was_written() -> Outcome {
	let nyxid = nyxid::NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	guild.add().await?;
	let ages = async || -> Outcome<Vec<f64>> {
		let mut ages = vec![];
		for replica in &guild.replicas {
			let metrics = reqwest::get(&replica.metrics).await?.text().await?;
			let age = metrics.lines().find_map(|line| line.strip_prefix("guild_erasure_list_age_seconds "));
			ages.extend(age.and_then(|age| age.parse::<f64>().ok()));
		}
		Ok(ages)
	};
	let all = async |what: &str, right: &dyn Fn(f64) -> bool| {
		until(what, 30, async || {
			Ok(Some(ages().await?).filter(|ages| ages.len() == 2 && ages.iter().all(|age| right(*age))))
		})
		.await
	};
	all("a new installation counts from its start", &|age| age < 60.0).await?;
	let old = jiff::Timestamp::now().as_millisecond() - 27 * 3_600_000;
	guild.edit("erasure_lists", "latest", |doc| doc["written_ms"] = json!(old)).await?;
	all("the last list is 27 hours old", &|age| age > 26.0 * 3600.0).await?;

	let mut unread = guild.stored_command(&["erasures", "export", "--file", "/no such folder/list"]);
	assert!(!unread.output().await?.status.success());
	let written = guild.all("erasure_lists").await?[0]["written_ms"].as_i64();
	assert_eq!(written, Some(old), "a list that was not written counts");
	assert!(guild.command(&["erasures", "export"]).await?.0);
	all("there is a new list", &|age| age < 60.0).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restored_backup_forgets_them_again() -> Outcome {
	let mut guild = Guild::with(1, vec![stored_key()]).await?;
	let office = open(&guild).await?;
	let (id, bob, root) = (&office.workspace.id, person(&guild, "bob"), person(&guild, "root"));
	office.person.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	write(&office, &bob).await?;
	// Only Dora is in this one.
	let [dora, svc] = [person(&guild, "dora"), client(&guild.url, "dev-service-svc")];
	let hers = CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Person("dora".into()),
		name: "Dora's".into(),
		key_prefix: "DD".into(),
		spend_unit: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let hers = dora.create_workspace(&hers, &random()).await?;
	drop(svc);
	let old = backup(&guild).await?;

	take_over(&office, &bob).await?;
	let first = root.create_erasure(&CreateErasure { erase_text: true, ..erase(&office, "alice") }, &random()).await?;
	let whole = CreateErasure {
		workspace_id: hers.id.clone(),
		member: "dora".into(),
		erase_text: false,
		erase_workspace: true,
		new_owner: None,
	};
	let second = root.create_erasure(&whole, &random()).await?;
	let ended = done(&root, &first.id).await?;
	done(&root, &second.id).await?;
	let (well, list) = guild.command(&["erasures", "export"]).await?;
	assert!(well && list.lines().count() == 3, "{list}");
	assert_eq!(serde_json::from_str::<Erasure>(list.lines().next().unwrap())?, ended);
	for word in ["alice", "dora", THEIRS] {
		assert!(!list.contains(word), "{list}");
	}
	let folder = std::env::temp_dir().join(format!("guild-erasures-{}", random()));
	std::fs::create_dir(&folder)?;
	let file = folder.join("list");
	let name = file.to_str().ok_or("not UTF-8")?;
	std::fs::write(&file, "the list of yesterday")?;
	let mut export = guild.stored_command(&["erasures", "export", "--file", name]);
	let other = STANDARD.encode(guild_service::vault::mock_key("other"));
	assert!(!export.env("GUILD_MASTER_KEYS", format!("1:{other}")).output().await?.status.success());
	assert_eq!(std::fs::read_to_string(&file)?, "the list of yesterday");
	assert_eq!(guild.command(&["erasures", "export", "--file", name]).await?, (true, String::new()));
	let in_file = ErasureList::read(&std::fs::read_to_string(&file)?)?;
	assert_eq!(in_file.erasures, ErasureList::read(&list)?.erasures);
	assert_eq!(std::fs::read_dir(&folder)?.count(), 1);

	guild.replicas[0].kill().await;
	restore(&guild, &old).await?;
	assert!(!holding(&guild, "alice").await?.is_empty() && !holding(&guild, "dora").await?.is_empty());
	let from_file = async || guild.stored_command(&["erasures", "apply", "--file", name]).output().await;
	std::fs::write(&file, &list[..list.len() - 9])?;
	let half = from_file().await?;
	assert!(!half.status.success() && String::from_utf8(half.stderr)?.contains("does not end with the number"));
	let (_, rest) = list.split_once('\n').ok_or("one line")?;
	std::fs::write(&file, rest)?;
	let short = from_file().await?;
	assert!(!short.status.success() && String::from_utf8(short.stderr)?.contains("the list has 1 of its 2 erasures"));
	assert!(!holding(&guild, "alice").await?.is_empty(), "half a list was applied");
	std::fs::remove_file(&file)?;
	let none = from_file().await?;
	assert!(!none.status.success() && String::from_utf8(none.stderr)?.contains(name));
	std::fs::write(&file, &list)?;

	// Something stops the command after its first step. Whoever starts Guild now hears what is missing.
	let data = guild.data().await?;
	let mut other = data.client().start_session().await?;
	other.start_transaction().await?;
	let touch = doc! { "$set": { "touched": 1 } };
	data.collection::<Document>("workspaces")
		.update_one(doc! { "_id": id.as_str() }, touch)
		.session(&mut other)
		.await?;
	let stopped = from_file().await?;
	assert!(!stopped.status.success() && String::from_utf8(stopped.stderr)?.contains("are not all raised"));
	other.abort_transaction().await?;
	other.start_transaction().await?;
	data.collection::<Document>("members")
		.update_one(doc! { "_id": format!("{id}/alice") }, doc! { "$set": { "touched": 1 } })
		.session(&mut other)
		.await?;
	let stopped = from_file().await?;
	assert!(!stopped.status.success() && String::from_utf8(stopped.stderr)?.contains("is not finished"));
	other.abort_transaction().await?;
	let started = start_again(&guild).await?;
	let said = String::from_utf8(started.stderr)?;
	assert!(!started.status.success() && said.contains("2 of them are missing"), "{said}");

	for round in 0..2 {
		let text =
			if round == 0 { String::from_utf8(from_file().await?.stdout)? } else { apply(&guild, &list).await? };
		assert!(text.contains("erasures repeated: 2"), "{text}");
		// The second time, one of them is erased.
		assert!(text.contains(&format!("workspaces with raised event numbers: {}", 2 - round)), "{text}");
		// Bob was not an owner yet when the backup was made.
		assert_eq!(text.contains("is now an owner of"), round == 0, "{text}");
		for word in ["alice", "dora", THEIRS] {
			assert_eq!(holding(&guild, word).await?, Vec::<String>::new(), "{word}");
		}
		assert_eq!(holding(&guild, hers.id.as_str()).await?, ["erasures"]);
	}
	let old = ErasureList { erasures: vec![ended], written_at: first.created_at }.write()?;
	std::fs::write(&file, old)?;
	let refused = String::from_utf8(from_file().await?.stderr)?;
	assert!(refused.contains("older than this database") && refused.contains(second.id.as_str()), "{refused}");
	let items = data.collection::<Document>("work_items");
	assert_eq!(
		items.count_documents(doc! { "b": { "$exists": true } }).await?,
		0,
		"the command stored text that is not sealed"
	);

	guild.add().await?;
	let bob = client(&guild.replicas.last().unwrap().url, "dev-person-bob");
	let members = bob.list_members(id, &PageQuery::default()).await?.items;
	assert!(members.iter().any(|m| m.subject == "bob" && m.role == Role::Owner && m.active));
	assert_eq!(members.iter().filter(|m| m.active).count(), 1);
	assert_eq!(bob.list_connections(id, &PageQuery::default()).await?.items, []);
	let known: Vec<Value> = guild.all("erasures").await?;
	assert_eq!(known.len(), 2);
	std::fs::remove_dir_all(&folder)?;
	check_records(&guild).await?;
	guild.clean().await
}

/// It remembers which event had which number, and refuses another event with the same number.
#[derive(Clone, Default)]
struct Memory(Arc<Mutex<Remembered>>);

#[derive(Default)]
struct Remembered {
	events: BTreeMap<u64, String>,
	/// Which event brought an offer, by the work item and the number of the offer.
	offers: BTreeMap<(String, u64), String>,
	refused: usize,
}

impl Memory {
	async fn listen(&self) -> Outcome<String> {
		async fn arrive(State(memory): State<Memory>, Json(events): Json<Vec<Value>>) -> StatusCode {
			let mut memory = memory.0.lock().unwrap();
			for event in events {
				let number = event["sequence"].as_str().unwrap().parse().unwrap();
				let id = event["id"].as_str().unwrap();
				let mut known = memory.events.entry(number).or_insert_with(|| id.to_owned()) == id;
				if let Some(offer) = event["data"]["offer"].as_u64() {
					let offer = (event["subject"].as_str().unwrap().to_owned(), offer);
					known &= memory.offers.entry(offer).or_insert_with(|| id.to_owned()) == id;
				}
				if !known {
					memory.refused += 1;
					return StatusCode::BAD_REQUEST;
				}
			}
			StatusCode::NO_CONTENT
		}
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
		let url = format!("http://{}", listener.local_addr()?);
		let router = Router::new().fallback(post(arrive)).with_state(self.clone());
		tokio::spawn(async move { axum::serve(listener, router).await });
		Ok(url)
	}

	fn highest(&self) -> u64 {
		self.0.lock().unwrap().events.keys().next_back().copied().unwrap_or(0)
	}
}

fn at(position: u64) -> Sequence {
	Sequence::new(position).unwrap()
}

fn stored_key() -> (&'static str, String) {
	("GUILD_MASTER_KEYS", format!("1:{}", STANDARD.encode(guild_service::vault::mock_key("test"))))
}

async fn start_again(guild: &Guild) -> Outcome<std::process::Output> {
	let mut start = guild.stored_command(&["mock", "--listen", "127.0.0.1:0"]);
	let started = start.env("GUILD_MOCK_KEY", "test").kill_on_drop(true).output();
	Ok(tokio::time::timeout(Duration::from_secs(30), started).await.map_err(|_| "it serves")??)
}

/// Every reader outside knows events and offers that the restored database does not have. The same backup comes back
/// twice, so the second time they also know those from after the first time.
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_workspace_gives_no_number_a_second_time() -> Outcome {
	let mut guild = Guild::with(1, vec![stored_key()]).await?;
	let memory = Memory::default();
	let push = Delivery::Push { url: memory.listen().await?, max_batch: None };
	let callers = [person(&guild, "alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, push, 1, 9).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let listener = client(&guild.url, "dev-service-ears");
	let wanted = CreateRuntime {
		name: "Ears".into(),
		principal: Some("ears".into()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let ears = alice.create_runtime(&wanted, &random()).await?.runtime.id;
	alice.put_connection(id, &ears, &PutConnection::new(vec![Scope::WorkspaceRead])).await?;
	office.assign(0).await?;
	settled(&guild, &office).await?;
	let offers: Vec<u64> = memory.0.lock().unwrap().offers.keys().map(|(_, number)| *number).collect();
	assert_eq!(offers, [1]);
	let kept = memory.highest();
	let old = backup(&guild).await?;
	let (well, list) = guild.command(&["erasures", "export"]).await?;
	assert!(well);
	// Everything that nobody has claimed is on offer again then, also the first work item.
	let offer_again = async || -> Outcome {
		for enabled in [false, true] {
			let agent = alice.get_agent(id, &office.agents[0].id, &Default::default()).await?;
			alice.update_agent(id, &agent.id, agent.revision, &UpdateAgent { enabled }, &random()).await?;
		}
		Ok(())
	};
	let after = |number| EventQuery { after: Some(at(number)), ..Default::default() };
	let onwards = |number| StreamQuery { after: Some(at(number)), ..Default::default() };

	for _ in 0..2 {
		let begin = memory.highest();
		let mut page = alice.stream_events(id, &onwards(begin)).await?;
		let mut heard = listener.stream_runtime_events(&ears).await?;
		for _ in 0..3 {
			office.assign(0).await?;
		}
		offer_again().await?;
		settled(&guild, &office).await?;
		let lost = memory.highest();
		assert!(lost > begin);
		for stream in [&mut page, &mut heard] {
			while number(next(stream, 10).await?.ok_or("closed")?.sequence) < lost {}
		}

		guild.replicas.last_mut().ok_or("no replica")?.kill().await;
		restore(&guild, &old).await?;
		let said = apply(&guild, &list).await?;
		assert!(said.contains("workspaces with raised event numbers: 1"), "{said}");
		guild.add().await?;
		// Nothing is left to send, so nobody looks for it again and again.
		settled(&guild, &office).await?;

		// The page has seen what is not there any more, so it has to read everything again.
		let gone = alice.list_events(id, &after(lost)).await.unwrap_err();
		assert_eq!(gone.code(), Some(ErrorCode::EventsGone));
		let gone = gone.events_gone().ok_or("no positions")?;
		assert!(gone.oldest == at(0) && number(gone.newest) > lost, "{gone:?}");
		let mut page = alice.stream_events(id, &onwards(lost)).await?;
		assert_eq!(page.next().await?, Some(Heard::ReadAgain { from: gone.newest }));
		// Someone who saw nothing of that time misses nothing, and neither does who has just read the state.
		let mut calm = alice.stream_events(id, &onwards(kept)).await?;
		assert_eq!(alice.list_events(id, &after(number(gone.newest))).await?.items, []);
		let mut heard = listener.stream_runtime_events(&ears).await?;
		let position = Acknowledge {
			stream_id: heard.stream_id().ok_or("no id")?.clone(),
			workspace_id: id.clone(),
			through: at(lost),
		};
		listener.acknowledge_events(&ears, &position).await?;

		office.assign(0).await?;
		for stream in [&mut page, &mut calm] {
			assert_eq!(number(next(stream, 10).await?.ok_or("closed")?.sequence), number(gone.newest) + 1);
		}
		while number(next(&mut heard, 10).await?.ok_or("closed")?.sequence) <= lost {}
		offer_again().await?;
		settled(&guild, &office).await?;
		assert_eq!(memory.0.lock().unwrap().refused, 0, "a number came with another event");
	}
	let all = alice.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
	let numbers: Vec<u64> = all.items.iter().map(|event| number(event.sequence)).collect();
	assert!(!all.more && numbers.is_sorted() && numbers[0] == 1, "{numbers:?}");
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn guild_starts_only_when_every_workspace_has_new_event_numbers() -> Outcome {
	let mut guild = Guild::with(1, vec![stored_key()]).await?;
	let office = open(&guild).await?;
	guild.replicas[0].kill().await;
	let (_, list) = guild.command(&["erasures", "export"]).await?;
	let data = guild.data().await?;
	let mut other = data.client().start_session().await?;
	other.start_transaction().await?;
	data.collection::<Document>("workspaces")
		.update_one(doc! { "_id": office.workspace.id.as_str() }, doc! { "$set": { "touched": 1 } })
		.session(&mut other)
		.await?;
	let folder = std::env::temp_dir().join(format!("guild-numbers-{}", random()));
	std::fs::write(&folder, &list)?;
	let words = ["erasures", "apply", "--file", folder.to_str().ok_or("not UTF-8")?];
	let stopped = guild.stored_command(&words).output().await?;
	assert!(!stopped.status.success() && String::from_utf8(stopped.stderr)?.contains("are not all raised"));
	other.abort_transaction().await?;
	// A new list changes nothing about it.
	assert!(guild.command(&["erasures", "export"]).await?.0);
	let started = start_again(&guild).await?;
	let said = String::from_utf8(started.stderr)?;
	assert!(!started.status.success() && said.contains("before every workspace had new event numbers"), "{said}");

	let mut last = 0;
	for _ in 0..3 {
		let (well, said) = guild.command(&words).await?;
		assert!(well && said.contains("workspaces with raised event numbers: 1"), "{said}");
		let raised = guild.all("workspaces").await?[0]["sequence"].as_u64().ok_or("no number")?;
		assert!(raised > last && raised < 1 << 53, "{raised} after {last}");
		last = raised;
		let kept = guild.all("kept").await?;
		assert_eq!(kept[0]["passed_over"].as_array().map(Vec::len), Some(1), "{kept:?}");
	}
	std::fs::remove_file(&folder)?;
	guild.add().await?;
	office.assign(0).await?;
	guild.clean().await
}

const ORG: &str = "org-north";

/// A workspace that is open to its organization. Ann made it and Bob is in.
async fn open_to_all() -> Outcome<(nyxid::NyxId, Guild, WorkspaceId)> {
	let nyxid = nyxid::NyxId::start().await?;
	nyxid.allow_roles(true);
	nyxid.make_operator("root");
	nyxid.set_role(ORG, "ann", Some("admin"));
	nyxid.set_role(ORG, "bob", Some("member"));
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	let wanted = CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Organization(ORG.into()),
		name: "North".into(),
		key_prefix: "NORTH".into(),
		spend_unit: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let ann = client(&guild.url, &nyxid.person("ann"));
	let made = async || Ok(ann.create_workspace(&wanted, &random()).await.ok());
	let id = until("the workspace is there", 30, made).await?.id;
	client(&guild.url, &nyxid.person("bob")).get_workspace(&id).await?;
	Ok((nyxid, guild, id))
}

/// Removes Bob and erases him. Returns the list for a restore, in which that was long ago.
async fn erase_bob(nyxid: &nyxid::NyxId, guild: &Guild, id: &WorkspaceId) -> Outcome<(ErasureId, String)> {
	client(&guild.url, &nyxid.person("ann")).remove_member(id, "bob").await?;
	let wanted = CreateErasure {
		workspace_id: id.clone(),
		member: "bob".into(),
		erase_text: false,
		erase_workspace: false,
		new_owner: None,
	};
	let erasure = client(&guild.url, &nyxid.person("root")).create_erasure(&wanted, &random()).await?;
	let (well, list) = guild.command(&["erasures", "export"]).await?;
	assert!(well, "{list}");
	let mut list = ErasureList::read(&list)?;
	list.erasures[0].created_at.0 -= Duration::from_secs(600);
	Ok((erasure.id, list.write()?))
}

/// The list has ids only. The backup says who they are, so the mark is made again.
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_backup_keeps_them_out_again() -> Outcome {
	let (nyxid, mut guild, id) = open_to_all().await?;
	let old = backup(&guild).await?;
	let (_, list) = erase_bob(&nyxid, &guild, &id).await?;

	guild.replicas[0].kill().await;
	restore(&guild, &old).await?;
	for _ in 0..2 {
		apply(&guild, &list).await?;
	}
	guild.add().await?;
	let after = &guild.replicas.last().unwrap().url;
	let [ann, bob] = ["ann", "bob"].map(|name| client(after, &nyxid.person(name)));
	until("Ann is in", 30, async || Ok(ann.get_workspace(&id).await.ok())).await?;
	assert_eq!(code(bob.get_workspace(&id).await), Some(ErrorCode::NotFound));
	assert_eq!(guild.all("kept_out").await?.len(), 1);
	guild.clean().await
}

/// A replica of an older version does not know the mark, and let Bob in while his erasure ran. Nobody can remove
/// him before Guild serves, so the list must not wait for that.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_comes_to_its_end_although_someone_is_back() -> Outcome {
	let (nyxid, mut guild, id) = open_to_all().await?;
	let (erasure, list) = erase_bob(&nyxid, &guild, &id).await?;
	let marks = guild.data().await?.collection::<Document>("kept_out");
	assert_eq!(marks.delete_many(doc! {}).await?.deleted_count, 1);
	client(&guild.url, &nyxid.person("bob")).get_workspace(&id).await?;

	guild.replicas[0].kill().await;
	tokio::time::timeout(Duration::from_secs(60), apply(&guild, &list)).await.map_err(|_| "it never ends")??;
	guild.add().await?;
	let after = &guild.replicas.last().unwrap().url;
	let [bob, root] = ["bob", "root"].map(|name| client(after, &nyxid.person(name)));
	assert_eq!(done(&root, &erasure).await?.state, ErasureState::Done);
	until("Bob is in", 30, async || Ok(bob.get_workspace(&id).await.ok())).await?;
	let find = FindPersonRecords { subject: "bob".into(), limit: None, cursor: None };
	assert_eq!(root.find_person_records(&find).await?.items.len(), 1, "his new record needs an erasure of its own");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_in_no_workspace_can_be_erased() -> Outcome {
	let guild = Guild::start(1).await?;
	let (root, them) = (person(&guild, "root"), person(&guild, THEIRS));
	let runtime = CreateRuntime {
		name: "Own".into(),
		principal: None,
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let runtime = them.create_runtime(&runtime, &random()).await?.runtime;
	assert!(
		root.find_person_records(&FindPersonRecords { subject: THEIRS.into(), limit: None, cursor: None })
			.await?
			.items
			.is_empty()
	);
	let office = open(&guild).await?;
	let id = &office.workspace.id;
	// What they try elsewhere leaves nothing there.
	let them_in = PutMember::new("Someone", Role::Member);
	assert_eq!(code(them.put_member(id, "x", &them_in).await), Some(ErrorCode::NotFound));
	assert_eq!(holding(&guild, THEIRS).await?, ["audit", "runtimes"]);

	let own: CreateWorkspace = serde_json::from_value(json!({
		"name": "Erasures", "key_prefix": "ERASE", "owner": { "type": "person", "id": "root" },
	}))?;
	let desk = root.create_workspace(&own, &random()).await?.id;
	root.put_member(&desk, THEIRS, &them_in).await?;
	root.remove_member(&desk, THEIRS).await?;
	let wanted = CreateErasure {
		workspace_id: desk,
		member: THEIRS.into(),
		erase_text: false,
		erase_workspace: false,
		new_owner: None,
	};
	let erasure = root.create_erasure(&wanted, &random()).await?;
	done(&root, &erasure.id).await?;
	assert_eq!(holding(&guild, THEIRS).await?, Vec::<String>::new());
	assert_eq!(code(them.get_runtime(&runtime.id).await), Some(ErrorCode::NotFound));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sealed_check_report_disappears_from_the_item_graph_and_history() -> Outcome {
	let guild = Guild::with(2, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let o = open(&guild).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let (cid, approval) = workflow::reporting(&guild, &o).await?;
	let checker = serde_json::from_value(json!({"name":"Checker","owner":{"type":"person","id":"alice"},
		"supports":["expected_values","commands","check_reports"],"capabilities":["command:validate"]}))?;
	o.runtime.put_agent(id, &o.runtime_id, "w0", &checker).await?;
	p.approve_contract(id, &cid, 1, &approval).await?;
	let commit = "a".repeat(40);
	let (check, review) = workflow::to_check(&o, &cid, &commit).await?;
	let worker = o.worker(0);
	let run = worker.claim_work_item(id, &check.id, &claim(None), &random()).await?;
	let text = "Only the sealed report contains this sentence";
	let answer = serde_json::from_value(json!({"result":{"summary":"Done","output":{"values":{
		"command":"validate","exit_code":1,"duration_ms":2,"output_sha256":"1".repeat(64),"commit":commit,"report":text
	}}}}))?;
	worker.submit_run(&Held::from(&run), &answer, &random()).await?;
	let other = person(&guild, "bob");
	let briefing = other.claim_work_item(id, &review.id, &claim(None), &random()).await?;
	assert!(briefing.work_item.goal.contains(text));
	let read = async |who: &Client, visible: bool| -> Outcome {
		let item = who.get_work_item(id, check.id.as_str()).await?;
		let graph = who.get_contract_graph(id, &check.root_id).await?;
		let history = who.list_contract_history(id, &check.root_id, &PageQuery::default()).await?;
		for value in [json!(item), json!(graph), json!(history)] {
			assert_eq!(value.to_string().contains(text), visible);
		}
		Ok(())
	};
	read(p, true).await?;
	let data = guild.data().await?;
	for name in data.list_collection_names().await? {
		let mut docs = data.collection::<Document>(&name).find(doc! {}).await?;
		while docs.advance().await? {
			assert!(!holds(docs.current().as_bytes(), text), "{name}");
		}
	}
	p.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	p.put_member(id, "bob", &PutMember::new("Bob", Role::Owner)).await?;
	other.remove_member(id, "alice").await?;
	let admin = person(&guild, "root");
	let job = admin.create_erasure(&CreateErasure { erase_text: true, ..erase(&o, "alice") }, &random()).await?;
	guild.age_erasure(&job.id).await?;
	done(&admin, &job.id).await?;
	read(&other, false).await?;
	assert!(holding(&guild, text).await?.is_empty());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn erasure_clears_the_plan_note_its_copy_and_open_points() -> Outcome {
	let guild =
		Guild::with(2, vec![("GUILD_CONTRACTS", "true".into()), ("GUILD_REVIEWED_CONTRACTS", "true".into())]).await?;
	let o = Office::open_as([person(&guild, "alice"), client(&guild.url, "dev-service-svc")], Delivery::Stream, 5, 2)
		.await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let (cid, mut approval) = reviewed_setup::reviewed(&guild, &o).await?;
	let member = p.put_member(id, "bob", &PutMember::new("Approver", Role::Member)).await?;
	approval.roles.insert("approver".into(), Assignee::Member(member.id));
	let root = reviewed_setup::begin(&o, &cid, &approval, true, true).await?;
	for (n, values) in [(4, reviewed_setup::plan_values()), (1, json!({"approved":true}))] {
		let worker = o.worker(n);
		let step = workflow::children(&o, &root.id).await?.pop().unwrap();
		let held = Held::from(&worker.claim_work_item(id, &step.id, &claim(None), &random()).await?);
		let submit = serde_json::from_value(json!({"result":{"summary":"Plan","output":{"values":values}}}))?;
		worker.submit_run(&held, &submit, &random()).await?;
	}
	let vote = workflow::children(&o, &root.id).await?.pop().unwrap();
	let ask = p.list_asks(id, &AskQuery { work_item_id: Some(vote.id), ..Default::default() }).await?.items.remove(0);
	let note = said(THEIRS, "revise this plan");
	let answer =
		AnswerAsk { answer: Answer::Question { text: "Plan again".into(), note: Some(note.clone()) }, usage: None };
	person(&guild, "bob").answer_ask(id, &ask.id, &answer, &random()).await?;
	let plan = workflow::children(&o, &root.id).await?.pop().unwrap();
	assert!(plan.goal.contains(&note));
	let planner = o.worker(4);
	let held = Held::from(&planner.claim_work_item(id, &plan.id, &claim(None), &random()).await?);
	let failure = Failure { code: "stuck".into(), message: "No plan".into() };
	planner.fail_run(&held, &Fail { failure, retryable: false, usage: None }, &random()).await?;
	assert!(p.get_work_item(id, &root.key).await?.result.is_some());
	assert!(holding(&guild, &note).await?.iter().any(|kind| kind == "asks"));
	let data = guild.data().await?;
	for name in data.list_collection_names().await? {
		let mut docs = data.collection::<Document>(&name).find(doc! {}).await?;
		while docs.advance().await? {
			assert!(!holds(docs.current().as_bytes(), &note), "{name}");
		}
	}
	p.remove_member(id, "bob").await?;
	let admin = person(&guild, "root");
	let job = admin.create_erasure(&CreateErasure { erase_text: true, ..erase(&o, "bob") }, &random()).await?;
	guild.age_erasure(&job.id).await?;
	done(&admin, &job.id).await?;
	assert!(p.get_work_item(id, &root.key).await?.result.is_none());
	assert!(holding(&guild, &note).await?.is_empty());
	guild.clean().await
}

async fn offered(guild: &Guild, office: &Office, recipient: &str) -> Outcome<ContractId> {
	let files = CreateContract::Source { outline: workflow::outline().to_string(), source: "fn draft() {}".into() };
	let cid = office.person.create_contract(&office.workspace.id, &files, &random()).await?.id;
	guild.grant(&office.workspace.id, &cid, &office.workspace.escalation_contact, recipient).await?;
	Ok(cid)
}

#[tokio::test(flavor = "multi_thread")]
async fn build_offers_by_an_erased_giver_go_even_when_the_text_stays() -> Outcome {
	let guild = Guild::with(2, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let office = open(&guild).await?;
	let (id, root) = (&office.workspace.id, person(&guild, "root"));
	let cid = offered(&guild, &office, THEIRS).await?;
	let giver = office.person.put_member(id, "bob", &PutMember::new("Reviewer", Role::Admin)).await?;
	guild.grant(id, &cid, &giver.id, OTHERS).await?;
	office.person.remove_member(id, "bob").await?;
	let job = root.create_erasure(&erase(&office, "bob"), &random()).await?;
	guild.age_erasure(&job.id).await?;
	done(&root, &job.id).await?;
	let grants = guild.all("contract_grants").await?;
	assert_eq!(grants.len(), 1);
	assert_eq!(grants[0]["recipient"], THEIRS);
	assert!(office.person.get_contract_version(id, &cid, 1).await?.source.is_some());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn build_records_follow_erasure_after_a_change_of_owner() -> Outcome {
	let guild = Guild::with(2, vec![("GUILD_CONTRACTS", "true".into()), stored_key()]).await?;
	let office = open(&guild).await?;
	let (id, root) = (&office.workspace.id, person(&guild, "root"));
	let admin = office.person.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	let cid = offered(&guild, &office, THEIRS).await?;
	guild.grant(id, &cid, &admin.id, OTHERS).await?;
	let other = open(&guild).await?;
	guild.build_turns("alice", &[id, &other.workspace.id]).await?;
	let table = guild.data().await?.collection::<Document>("contract_versions");
	let waiting = doc! {"i.waiting": id.as_str()};
	assert_eq!(table.count_documents(waiting.clone()).await?, 1);
	let wanted = CreateErasure { new_owner: Some("bob".into()), erase_text: true, ..erase(&office, "alice") };
	let erasure = root.create_erasure(&wanted, &random()).await?;
	guild.age_erasure(&erasure.id).await?;
	done(&root, &erasure.id).await?;
	let next = person(&guild, "bob");
	assert_eq!(next.get_workspace(id).await?.owner, Owner::Person("bob".into()));
	assert!(next.get_contract_version(id, &cid, 1).await?.source.is_none());
	assert_eq!(table.count_documents(waiting).await?, 0);
	let turns = guild.all("build_turns").await?;
	assert_eq!(turns.len(), 1);
	assert_eq!(turns[0]["workspaces"], json!({other.workspace.id.as_str(): 2}));
	assert!(guild.all("contract_grants").await?.is_empty());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn build_records_of_an_erased_workspace_leave_other_turns_and_withdrawals_alone() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into()), stored_key()]).await?;
	let (one, two) = (open(&guild).await?, open(&guild).await?);
	let root = person(&guild, "root");
	offered(&guild, &one, THEIRS).await?;
	offered(&guild, &two, OTHERS).await?;
	guild.build_turns("alice", &[&one.workspace.id, &two.workspace.id]).await?;
	let image = "a".repeat(40);
	assert!(guild.command(&["builder", "withdraw", &image]).await?.0);
	let wanted = CreateErasure { erase_workspace: true, ..erase(&one, "alice") };
	let erasure = root.create_erasure(&wanted, &random()).await?;
	guild.age_erasure(&erasure.id).await?;
	done(&root, &erasure.id).await?;
	let turns = guild.all("build_turns").await?;
	assert_eq!(turns.len(), 1);
	assert_eq!(turns[0]["workspaces"], json!({two.workspace.id.as_str(): 2}));
	let grants = guild.all("contract_grants").await?;
	assert_eq!(grants.len(), 1);
	assert_eq!(grants[0]["recipient"], OTHERS);
	assert_eq!(guild.command(&["builder", "list"]).await?, (true, format!("{image}\n")));
	guild.clean().await
}

async fn erase_outsider(guild: &Guild) -> Outcome {
	let root = person(guild, "root");
	let desk: CreateWorkspace = serde_json::from_value(json!({
		"name":"Erasures", "key_prefix":"ERASE", "owner":{"type":"person","id":"root"}
	}))?;
	let workspace_id = root.create_workspace(&desk, &random()).await?.id;
	root.put_member(&workspace_id, THEIRS, &PutMember::new("Guest", Role::Member)).await?;
	root.remove_member(&workspace_id, THEIRS).await?;
	let wanted = CreateErasure {
		workspace_id,
		member: THEIRS.into(),
		erase_text: false,
		erase_workspace: false,
		new_owner: None,
	};
	let erasure = root.create_erasure(&wanted, &random()).await?;
	guild.age_erasure(&erasure.id).await?;
	done(&root, &erasure.id).await?;
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn build_grants_on_backups_before_and_after_an_outside_recipient_is_erased() -> Outcome {
	let mut guild = Guild::with(1, vec![stored_key(), ("GUILD_CONTRACTS", "true".into())]).await?;
	let office = open(&guild).await?;
	let cid = offered(&guild, &office, THEIRS).await?;
	guild.grant(&office.workspace.id, &cid, &office.workspace.escalation_contact, OTHERS).await?;
	let before = backup(&guild).await?;
	erase_outsider(&guild).await?;
	let (ok, list) = guild.command(&["erasures", "export"]).await?;
	assert!(ok && !list.contains(THEIRS));
	let after = backup(&guild).await?;
	let check = async |guild: &Guild| {
		let grants = guild.all("contract_grants").await?;
		assert_eq!(grants.len(), 1);
		assert_eq!(grants[0]["recipient"], OTHERS);
		Outcome::Ok(())
	};
	check(&guild).await?;
	guild.replicas[0].kill().await;
	restore(&guild, &after).await?;
	apply(&guild, &list).await?;
	check(&guild).await?;
	restore(&guild, &before).await?;
	apply(&guild, &list).await?;
	assert_eq!(guild.all("contract_grants").await?.len(), 2);
	guild.add().await?;
	erase_outsider(&guild).await?;
	check(&guild).await?;
	guild.clean().await
}
