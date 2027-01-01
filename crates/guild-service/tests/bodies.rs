//! The text of work is stored sealed. Someone who reads the database learns ids, states and times.

mod support;

use std::{
	process::Stdio,
	sync::{Arc, Mutex},
};

use guild_client::{
	Client, Held,
	contract::{ask::*, common::*, inbox::*, lifecycle::Status, org::*, runtime::*, work::*},
};
use mongodb::bson::{Document, doc};
use serde_json::json;
use support::*;
use tokio::process::Command;

/// In every text that people and agents write here.
const WORD: &str = "zanzibar";

fn people(guild: &Guild) -> [Client; 2] {
	[client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")]
}

async fn open(guild: &Guild) -> Outcome<Office> {
	Office::open_as(people(guild), Delivery::Stream, 2, 9).await
}

/// How many stored documents hold this text in a body, a search field or a key.
async fn holding(guild: &Guild, text: &str) -> Outcome<Vec<String>> {
	let data = guild.data().await?;
	let mut holding = vec![];
	for name in data.list_collection_names().await? {
		let mut found = data.collection::<Document>(&name).find(doc! {}).await?;
		while found.advance().await? {
			let raw = found.current().as_bytes();
			if raw.to_ascii_lowercase().windows(text.len()).any(|part| part == text.as_bytes()) {
				holding.push(name.clone());
			}
		}
	}
	Ok(holding)
}

/// How many documents of the kinds that can hold text are stored as they are.
async fn plain(guild: &Guild) -> Outcome<usize> {
	let data = guild.data().await?;
	let mut count = 0;
	for name in data.list_collection_names().await? {
		let no_text =
			["replays", "outages", "data_keys", "sealing", "board_sessions", "owners", "erasure_lists", "key_uses"];
		if !no_text.contains(&&*name) {
			count += data.collection::<Document>(&name).count_documents(doc! { "b": { "$exists": true } }).await?;
		}
	}
	Ok(count as usize)
}

fn text(what: &str) -> String {
	format!("{what} {WORD}")
}

/// Uses every operation that takes text.
async fn write_everything(guild: &Guild, office: &Office) -> Outcome {
	let (id, alice) = (&office.workspace.id, &office.person);
	let bag: Extensions = serde_json::from_value(json!({ "test.dev/bag": { "note": text("extra") } }))?;
	let limits = WorkspaceLimits::default();
	let wanted = CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Person("alice".into()),
		name: text("workspace"),
		key_prefix: "ZZ".into(),
		spend_unit: Some("usd".into()),
		limits,
		external_id: None,
		extensions: bag.clone(),
	};
	alice.create_workspace(&wanted, &random()).await?;
	let member = PutMember::new(text("Bob"), Role::Member);
	let bob = alice.put_member(id, "bob", &member).await?;
	let link = ResourceRef {
		kind: "document".into(),
		uri: format!("https://example.com/{WORD}"),
		name: text("doc"),
		version: None,
	};
	let agent = PutAgent {
		name: text("worker"),
		description: text("does"),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: None,
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(9),
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![link.clone()],
		extensions: bag.clone(),
	};
	for name in ["w0", "w1"] {
		office.runtime.put_agent(id, &office.runtime_id, name, &agent).await?;
	}
	let project = CreateProject {
		name: text("launch"),
		description: text("soon"),
		lead: None,
		resources: vec![link.clone()],
		extensions: bag.clone(),
	};
	let project = alice.create_project(id, &project, &random()).await?;
	let department = CreateDepartment {
		name: text("research"),
		description: text("looks"),
		instructions: text("cite"),
		leader: Leader::Agent(office.agents[0].id.clone()),
		members: vec![],
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: bag.clone(),
	};
	let department = alice.create_department(id, &department, &random()).await?;
	let task = CreateWorkItem {
		title: text("title"),
		goal: text("goal"),
		acceptance_criteria: vec![text("criterion")],
		expected_values: vec![],
		labels: vec![WORD.into()],
		project_id: Some(project.id.clone()),
		department_id: Some(department.id.clone()),
		resources: vec![link],
		input: Some(json!({ "ask": text("input") })),
		extensions: bag.clone(),
		..office.task(0)
	};
	let item = alice.create_work_item(id, &task, &random()).await?;
	let listening = Claim { accepts_guidance: true, ..claim(None) };
	let worker = office.worker(0);
	let run = Held::from(&worker.claim_work_item(id, &item.id, &listening, &random()).await?);
	let beat = Heartbeat { progress: Some(text("reading")), continuation: Some(text("saved")), ..Default::default() };
	worker.heartbeat_run(&run, &beat).await?;
	let holding = worker.during(&run);
	let comment = CreateComment {
		text: text("comment"),
		reply_to: None,
		mentions: vec![bob.id.clone()],
		mentioned_agents: vec![],
	};
	alice.create_comment(id, &item.id, &comment, &random()).await?;
	let message = SendGuidance { text: text("message"), to: Recipient::Worker, restart: false };
	alice.send_guidance(id, &item.id, &message, &random()).await?;
	let question = CreateAsk {
		to: Party::Agent(office.agents[1].id.clone()),
		text: text("question"),
		choices: vec![text("choice")],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = holding.create_ask(id, &item.id, &question, &random()).await?;
	let answer = AnswerAsk { answer: Answer::Question { text: text("answer"), note: None }, usage: None };
	office.worker(1).answer_ask(id, &ask.id, &answer, &random()).await?;
	let artifact = |name: &str| NewArtifact {
		name: text(name),
		uri: format!("https://example.com/{WORD}/{name}"),
		media_type: None,
		size_bytes: None,
		sha256: None,
		extensions: bag.clone(),
	};
	holding.create_artifact(id, &item.id, &artifact("one"), &random()).await?;
	let change = UpdateWorkItem { title: Some(text("better title")), ..Default::default() };
	let now = alice.get_work_item(id, item.id.as_str()).await?.revision;
	alice.update_work_item(id, &item.id, now, &change, &random()).await?;
	let to = Assignee::Agent(office.agents[1].id.clone());
	worker.hand_off_run(&run, &HandOff { to, note: text("note"), usage: None }, &random()).await?;
	let second = office.worker(1);
	let run = Held::from(&second.claim_work_item(id, &item.id, &claim(None), &random()).await?);
	let result = Submission { summary: text("done"), output: Some(json!({ "values": { WORD: text("output") } })) };
	let submit = Submit {
		result,
		artifacts: vec![artifact("two")],
		model: None,
		usage: None,
		continuation: Some(text("later")),
	};
	assert_eq!(second.submit_run(&run, &submit, &random()).await?.status, Status::Completed);
	let failing = alice.create_work_item(id, &task, &random()).await?;
	let run = Held::from(&worker.claim_work_item(id, &failing.id, &claim(None), &random()).await?);
	let failure = Failure { code: "broken".into(), message: text("failure") };
	worker.fail_run(&run, &Fail { failure, retryable: false, usage: None }, &random()).await?;

	// It reads as before, through both replicas, and the title is still found.
	for replica in &guild.replicas {
		let alice = client(&replica.url, "dev-person-alice");
		let read = alice.get_work_item(id, item.id.as_str()).await?;
		assert_eq!((read.title, read.goal), (text("better title"), text("goal")));
		let query = WorkItemQuery { q: Some("Better Zanzibar".into()), ..Default::default() };
		assert_eq!(alice.list_work_items(id, &query).await?.items.len(), 1);
		assert_eq!(alice.list_comments(id, &item.id, &CommentQuery::default()).await?.items[0].text, text("comment"));
	}
	Ok(())
}

/// Everything that anyone sends to this Valkey.
async fn overhear(valkey: &OwnValkey) -> Outcome<(tokio::process::Child, Arc<Mutex<Vec<u8>>>)> {
	let monitor = ["exec", &valkey.name, "valkey-cli", "--tls", "--cacert", "/tls/ca.crt", "-p", "28201"];
	let mut child = Command::new("docker")
		.args(monitor)
		.args(["-a", "development", "--no-auth-warning", "monitor"])
		.stdout(Stdio::piped())
		.kill_on_drop(true)
		.spawn()?;
	let heard: Arc<Mutex<Vec<u8>>> = Arc::default();
	let (mut output, kept) = (child.stdout.take().ok_or("no output")?, heard.clone());
	tokio::spawn(async move {
		let mut part = [0; 65_536];
		while let Ok(length @ 1..) = tokio::io::AsyncReadExt::read(&mut output, &mut part).await {
			kept.lock().unwrap().extend(&part[..length]);
		}
	});
	until("it listens", 20, async || Ok(heard.lock().unwrap().starts_with(b"OK").then_some(()))).await?;
	Ok((child, heard))
}

#[tokio::test(flavor = "multi_thread")]
async fn no_text_is_readable_in_the_database_valkey_or_the_logs() -> Outcome {
	let valkey = OwnValkey::start().await?;
	let (_monitor, heard) = overhear(&valkey).await?;
	let settings = vec![("GUILD_VALKEY_URL", valkey.url.clone()), ("GUILD_LOG", "debug".into())];
	let guild = Guild::with(2, settings).await?;
	let office = open(&guild).await?;
	write_everything(&guild, &office).await?;
	assert_eq!(holding(&guild, WORD).await?, Vec::<String>::new());
	assert_eq!(plain(&guild).await?, 0);
	let heard = heard.lock().unwrap().to_ascii_lowercase();
	let said = |text: &str| heard.windows(text.len()).any(|part| part == text.as_bytes());
	// Each search finds what is there.
	assert!(said("guild:") && !said(WORD), "{} bytes went to Valkey", heard.len());
	assert!(guild.logged("DEBUG") > 0 || guild.logged("INFO") > 0);
	assert!(!guild.log().iter().any(|line| line.to_lowercase().contains(WORD)), "a log holds text");
	assert!(!holding(&guild, &office.workspace.id.to_string()).await?.is_empty());
	guild.make_old().await?;
	let old = holding(&guild, WORD).await?;
	for kind in ["workspaces", "members", "agents", "departments", "projects", "work_items", "runs", "asks", "guidance"]
	{
		assert!(old.iter().any(|name| name == kind), "the test wrote no text to {kind}");
	}
	for kind in ["comments", "artifacts", "history", "events"] {
		assert!(old.iter().any(|name| name == kind), "the test wrote no text to {kind}");
	}
	guild.clean().await
}

/// The two steps of a deployment that already has data, with work going on and a crash in the middle.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_with_data_is_sealed_while_work_goes_on() -> Outcome {
	let mut guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 2, 9).await?;
	let mut known = few_at_a_time((0..300).map(|_| office.assign(0))).await?;
	for replica in &mut guild.replicas {
		replica.kill().await;
	}
	guild.make_old().await?;

	// The new version alone changes nothing, so older replicas can read what it writes.
	guild.add().await?;
	guild.add().await?;
	known.push(office.assign(0).await?);
	let last = |item: &WorkItem| format!("{}/{}", item.workspace_id, item.id);
	let row = |key: String| {
		let guild = &guild;
		async move {
			let table = guild.data().await?.collection::<Document>("work_items");
			Outcome::Ok(table.find_one(doc! { "_id": key }).await?.ok_or("it is not stored")?)
		}
	};
	assert!(row(last(&known[300])).await?.contains_key("b"));
	assert!(guild.all("sealing").await?.is_empty());
	assert_eq!(guild.logged("stored as plain text"), 2);
	for replica in &mut guild.replicas {
		replica.kill().await;
	}

	// Then the setting. Every replica hears of the start long before it.
	guild.settings.push(("GUILD_SEAL_TEXT", "true".into()));
	guild.settings.push(("GUILD_LOG", "info".into()));
	guild.add().await?;
	guild.add().await?;
	let state = until("a start is set", 30, async || Ok(guild.all("sealing").await?.pop())).await?;
	let ahead = state["starts_ms"].as_i64().unwrap() - jiff::Timestamp::now().as_millisecond();
	assert!((8 * 60_000..=10 * 60_000).contains(&ahead), "{state}");
	assert!(!guild.check_keys().await?.0, "it calls plain documents sealed");
	known.push(office.assign(0).await?);
	let table = guild.data().await?.collection::<Document>("work_items");
	let newest = table.find_one(doc! { "_id": last(&known[301]) }).await?.ok_or("it is not stored")?;
	assert!(newest.contains_key("b"), "it was sealed before the start");

	// Ten minutes pass, and the setting is no longer needed.
	guild.edit("sealing", "all", |state| state["starts_ms"] = 1.into()).await?;
	guild.edit("data_keys", "000001", |key| key["starts_ms"] = 1.into()).await?;
	guild.settings.retain(|(name, _)| *name != "GUILD_SEAL_TEXT");
	for replica in &mut guild.replicas {
		replica.kill().await;
	}
	guild.add().await?;
	until("some are sealed", 30, async || {
		Ok((table.count_documents(doc! { "s": { "$exists": true } }).await? > 0).then_some(()))
	})
	.await?;
	guild.replicas.last_mut().unwrap().kill().await;
	guild.add().await?;
	guild.add().await?;
	let mut work = vec![];
	for _ in 0..40 {
		let item = office.assign(1).await?;
		let briefing = office.worker(1).claim_work_item(&item.workspace_id, &item.id, &claim(None), &random()).await?;
		let result = Submission { summary: "Done".into(), output: None };
		let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
		office.worker(1).submit_run(&Held::from(&briefing), &submit, &random()).await?;
		work.push(item);
	}
	until("everything is sealed", 60, async || {
		let state = guild.all("sealing").await?.pop().ok_or("no state")?;
		Ok((!state["complete_for"].is_null()).then_some(()))
	})
	.await?;
	assert_eq!(plain(&guild).await?, 0);
	for item in known.iter().step_by(50) {
		assert_eq!(office.person.get_work_item(&item.workspace_id, item.id.as_str()).await?.goal, item.goal);
	}
	for item in &work {
		let read = office.person.get_work_item(&item.workspace_id, item.id.as_str()).await?;
		assert_eq!(read.status, Status::Completed);
	}
	settled(&guild, &office).await?;
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_body_opens_only_in_its_own_record_and_with_the_right_key() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let (one, two) = (office.assign(0).await?, office.assign(0).await?);
	let table = guild.data().await?.collection::<Document>("work_items");
	let key = |item: &WorkItem| doc! { "_id": format!("{}/{}", item.workspace_id, item.id) };
	let first = table.find_one(key(&one)).await?.ok_or("it is not stored")?;
	let moved = doc! { "$set": { "s": first.get("s").unwrap(), "k": first.get("k").unwrap() } };
	table.update_one(key(&two), moved).await?;
	let id = &office.workspace.id;
	office.person.get_work_item(id, one.id.as_str()).await?;
	let refused = office.person.get_work_item(id, two.id.as_str()).await.expect_err("it opened in another record");
	assert!(!format!("{refused:?}").contains(&one.goal), "{refused:?}");

	// A copy of the database opens with the outside key and with no other.
	let copy = Guild::with(0, vec![]).await?;
	let (from, to) = (guild.data().await?, copy.data().await?);
	table.delete_one(key(&two)).await?;
	for replica in &mut guild.replicas {
		replica.kill().await;
	}
	for name in from.list_collection_names().await? {
		let mut rows = vec![];
		let mut found = from.collection::<Document>(&name).find(doc! {}).await?;
		while found.advance().await? {
			rows.push(found.deserialize_current()?);
		}
		if !rows.is_empty() {
			to.collection::<Document>(&name).insert_many(rows).await?;
		}
	}
	let mut wrong = copy;
	wrong.settings.push(("GUILD_MOCK_KEY", "another".into()));
	assert!(wrong.add().await.is_err(), "it started with another key");
	wrong.settings.clear();
	wrong.add().await?;
	let read = client(&wrong.url, "dev-person-alice").get_work_item(id, one.id.as_str()).await?;
	assert_eq!(read.goal, one.goal);
	wrong.clean().await?;
	guild.clean().await
}

/// `guild show` is for whoever helps a user. The workspace can see that they looked.
#[tokio::test(flavor = "multi_thread")]
async fn support_can_open_one_document_and_leaves_a_record() -> Outcome {
	let nyxid = nyxid::NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	let alice = client(&guild.url, &nyxid.person("alice"));
	let wanted = CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Person("alice".into()),
		name: text("workspace"),
		key_prefix: "ZZ".into(),
		spend_unit: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let workspace = alice.create_workspace(&wanted, &random()).await?;
	assert_eq!(holding(&guild, WORD).await?, Vec::<String>::new());
	let key = workspace.id.to_string();
	let (shown, output) = guild.command(&["show", "--kind", "workspaces", "--key", &key, "--by", "helper"]).await?;
	assert!(shown && output.contains(WORD), "{output}");
	let audit = alice.list_audit(&workspace.id, &PageQuery::default()).await?.items;
	let look = audit.iter().find(|record| record.operation == "guild show").ok_or("nothing is on record")?;
	assert_eq!((look.subject.as_str(), look.target.clone()), ("helper", format!("workspaces/{key}")));
	assert_eq!(look.outcome, AuditOutcome::Allowed);
	let (shown, output) = guild.command(&["show", "--kind", "workspaces", "--key", "none", "--by", "helper"]).await?;
	assert!(!shown && output.is_empty(), "{output}");
	guild.clean().await
}

/// `GUILD_TEST_PLAIN=<program> cargo test -p guild-service --test bodies older_build -- --ignored`
#[ignore = "needs a build that seals no whole documents"]
#[tokio::test(flavor = "multi_thread")]
async fn an_older_build_and_this_one_read_what_the_other_wrote() -> Outcome {
	let mut guild = Guild::with(0, vec![]).await?;
	guild.program = Some(std::env::var("GUILD_TEST_PLAIN")?);
	guild.add().await?;
	let office = open(&guild).await?;
	guild.program = None;
	guild.add().await?;
	let [before, after] = [0, 1].map(|n| client(&guild.replicas[n].url, "dev-person-alice"));
	for (writer, reader) in [(&before, &after), (&after, &before)] {
		for _ in 0..20 {
			let item = writer.create_work_item(&office.workspace.id, &office.task(0), &random()).await?;
			assert_eq!(reader.get_work_item(&item.workspace_id, item.id.as_str()).await?.goal, item.goal);
			let worker = client(&guild.url, "dev-service-svc").as_agent(&office.agents[0].id);
			worker.claim_work_item(&item.workspace_id, &item.id, &claim(None), &random()).await.err();
		}
	}
	tokio::time::sleep(std::time::Duration::from_secs(17)).await;
	assert!(guild.all("sealing").await?.is_empty());
	guild.clean().await
}
