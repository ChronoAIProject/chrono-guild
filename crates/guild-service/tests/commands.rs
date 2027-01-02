//! How often Guild asks the database. The commands of a transaction go one after the other, so each of them makes
//! the caller wait for the way to the database and back. What a replica asks for by itself adds up over the day.

mod support;

use std::{collections::BTreeMap, time::Duration};

use guild_client::{
	Client, Held,
	contract::{
		ask::*,
		common::{Assignee, Limits, PageQuery, Party},
		ids::WorkItemId,
		lifecycle::Status,
		org::{PutMember, Role},
		runtime::*,
		work::*,
	},
};
use guild_valkey::{Settings, Shards, Valkey};
use serde_json::json;
use support::*;
use tokio::time::Instant;

/// What the transaction asked for that stored the answer to the last request.
fn asked(line: &Line) -> Outcome<Vec<String>> {
	let heard = line.heard();
	let answered = heard.iter().rfind(|asked| asked.what.starts_with("bulkWrite") && asked.names("replays"));
	let own = answered.and_then(|asked| asked.transaction.as_ref()).ok_or("no request stored its answer")?;
	Ok(heard.iter().filter(|asked| asked.transaction.as_ref() == Some(own)).map(|asked| asked.what.clone()).collect())
}

/// The size of a page that only the lists of these tests have. The background worker reads the same collections at the
/// same time, so a request is known by this size alone.
const PAGE: u32 = 87;

/// What the transaction asked for that read the last such page. Guild reads one more, to know whether there is a next.
fn asked_for_page(line: &Line) -> Outcome<Vec<String>> {
	let heard = line.heard();
	let of_page = heard.iter().rfind(|asked| asked.limit == Some(i64::from(PAGE) + 1));
	let own = of_page.and_then(|asked| asked.transaction.as_ref()).ok_or("no transaction read such a page")?;
	Ok(heard.iter().filter(|asked| asked.transaction.as_ref() == Some(own)).map(|asked| asked.what.clone()).collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn unavailable_contract_calls_leave_no_work_history_audit_or_replay() -> Outcome {
	use guild_client::contract::error::{ErrorCode, Problem};
	use reqwest::Method;

	for enabled in [false, true] {
		let guild = Guild::with(1, vec![("GUILD_CONTRACTS", enabled.to_string())]).await?;
		let token = "dev-person-owner";
		let owner = client(&guild.url, token);
		let space = json!({"owner":{"type":"person","id":"owner"},"name":"Test","key_prefix":"EX"});
		let id = &owner.create_workspace(&serde_json::from_value(space)?, &random()).await?.id;
		let task = serde_json::from_value(json!({"title":"Test","goal":"Check","start":false}))?;
		let item = owner.create_work_item(id, &task, &random()).await?;
		let workspace = format!("{}/v1/workspaces/{id}", guild.url);
		let contracts = format!("{workspace}/contracts");
		let contract = format!("{contracts}/ctr_01kd2yq6v8w3x5z7a9b1c2d3e4");
		let versions = format!("{contract}/versions");
		let run = format!("{workspace}/work-items/{}/contract", item.id);
		let source = json!({"built_in":"example"});
		let approval = json!({"hash":"ab".repeat(32),"roles":{},"checks":{}});
		let key = random();
		let http = reqwest::Client::new();
		let records = [
			"contracts",
			"contract_versions",
			"contract_runs",
			"contract_history",
			"work_items",
			"events",
			"history",
			"audit",
			"replays",
		];
		let before = guild.snapshot(records).await?;
		let mut calls = vec![
			(Method::GET, format!("{}/v1/built-in-contracts", guild.url), None),
			(Method::GET, contracts.clone(), None),
			(Method::POST, contracts, Some(source.clone())),
			(Method::GET, contract.clone(), None),
			(Method::GET, versions.clone(), None),
			(Method::POST, versions.clone(), Some(source)),
			(Method::GET, format!("{versions}/1"), None),
			(Method::PUT, format!("{versions}/1/approval"), Some(approval)),
			(Method::DELETE, format!("{versions}/1/approval"), None),
			(Method::POST, format!("{contract}/runs"), Some(json!({"needs":{}}))),
			(Method::GET, run.clone(), None),
			(Method::GET, format!("{run}/history"), None),
			(Method::GET, format!("{run}/graph"), None),
			(Method::GET, format!("{run}/verification"), None),
		];
		if enabled {
			calls.clear();
		}
		calls.extend([(Method::POST, format!("{run}/move"), Some(json!({"to_version":2})))]);
		let detail =
			if enabled { "Moving a contract run is not available yet." } else { "Contracts are switched off." };
		for (method, url, body) in calls {
			let mut request = http.request(method.clone(), &url).bearer_auth(token);
			if method == Method::POST {
				request = request.header("Idempotency-Key", &key);
			}
			if let Some(body) = body {
				request = request.header("Content-Type", "application/json").body(body.to_string());
			}
			let response = request.send().await?;
			assert_eq!(response.status(), 404, "{method} {url}");
			let problem: Problem = serde_json::from_slice(&response.bytes().await?)?;
			assert_eq!(problem.code, ErrorCode::NotFound);
			assert_eq!(problem.detail, detail, "{method} {url}");
		}
		assert_eq!(guild.snapshot(records).await?, before);
		let created = owner.create_work_item(id, &task, &key).await?;
		assert!(created.contract.is_none() && created.step.is_none());
		guild.clean().await?;
	}
	Ok(())
}

/// The work that happens most: it starts, an agent claims it, and the agent hands in its result.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_asks_the_database_only_as_often_as_it_must() -> Outcome {
	for enabled in [false, true] {
		count_writes(enabled).await?;
	}
	Ok(())
}

async fn count_writes(enabled: bool) -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url), ("GUILD_CONTRACTS", enabled.to_string())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	let (id, worker) = (&office.workspace.id, office.worker(0));
	let result = Submission { summary: "Done".into(), output: None };
	let result = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	let mut rounds = vec![];
	// A write that has to run again first locks what it lost before. One of these has nothing in its way.
	for _ in 0..3 {
		line.heard();
		let item = office.assign(0).await?;
		let create = asked(&line)?;
		let run = worker.claim_work_item(id, &item.id, &claim(None), &random()).await?;
		let claim = asked(&line)?;
		worker.submit_run(&Held::from(&run), &result, &random()).await?;
		rounds.push([create, claim, asked(&line)?]);
	}
	for (n, (name, most)) in [("create", 12), ("claim", 17), ("submit", 13)].into_iter().enumerate() {
		let least = rounds.iter().map(|round| &round[n]).min_by_key(|asked| asked.len()).ok_or("no round")?;
		assert_eq!(least.len(), most, "a {name} asks for {least:#?}");
	}
	guild.clean().await
}

/// Work for a department looks at everyone in it, with one read for the agents, one for the people and one for the
/// connections. Here each agent has a runtime of its own.
#[tokio::test(flavor = "multi_thread")]
async fn work_for_a_large_department_asks_the_database_no_more_often() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let mut members = vec![];
	for n in 0..12 {
		let wanted = json!({ "name": "Own", "principal": "svc", "delivery": { "type": "stream" } });
		let runtime = person.create_runtime(&serde_json::from_value(wanted)?, &random()).await?.runtime.id;
		let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
		person.put_connection(id, &runtime, &scopes).await?;
		let wanted = json!({ "name": "worker", "owner": { "type": "person", "id": "alice" } });
		let agent = office.runtime.put_agent(id, &runtime, &n.to_string(), &serde_json::from_value(wanted)?).await?;
		members.push(Party::Agent(agent.id));
	}
	for n in 0..12 {
		let member = person.put_member(id, &format!("p{n}"), &PutMember::new("someone", Role::Member)).await?;
		members.push(Party::Member(member.id));
	}
	let mut costs = vec![];
	for (name, some) in [("Small", [&members[..2], &members[12..14]].concat()), ("Large", members.clone())] {
		let wanted = json!({ "name": name, "leader": members[0], "members": some, "routing": "open" });
		let team = person.create_department(id, &serde_json::from_value(wanted)?, &random()).await?;
		let mut least = usize::MAX;
		for _ in 0..3 {
			line.heard();
			let assignee = Some(Assignee::from(team.id.clone()));
			person.create_work_item(id, &CreateWorkItem { assignee, ..office.task(0) }, &random()).await?;
			least = least.min(asked(&line)?.len());
		}
		costs.push(least);
	}
	assert_eq!(costs[0], costs[1], "4 and 24 members");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn review_reads_cost_the_same_with_and_without_questions() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 2, 9).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let question = CreateAsk {
		to: Party::Member(person.get_me().await?.memberships[0].member_id.clone()),
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let mut costs = vec![];
	for count in [0, 120] {
		let parent = office.assign(0).await?;
		let task = CreateWorkItem { parent_id: Some(parent.id.clone()), ..office.task(1) };
		let child = person.create_work_item(id, &task, &random()).await?;
		few_at_a_time((0..count).map(|_| async { person.create_ask(id, &child.id, &question, &random()).await }))
			.await?;
		line.heard();
		let item = person.get_work_item(id, child.id.as_str()).await?;
		assert_eq!(item.reviews, Some(vec![]));
		let heard = line.heard();
		let read =
			heard.iter().find(|a| a.what == "find work_items" && a.command().to_string().contains(child.id.as_str()));
		let own = read.and_then(|a| a.transaction.as_ref()).ok_or("no read of the child")?;
		let get = heard.iter().filter(|a| a.transaction.as_ref() == Some(own)).count();
		let briefing = office.worker(0).claim_work_item(id, &parent.id, &claim(None), &random()).await?;
		assert_eq!(briefing.related[0].reviews, Some(vec![]));
		costs.push((get, asked(&line)?.len()));
	}
	println!("Review (read, claim): {costs:?}");
	assert_eq!(costs[0], costs[1], "(read, claim)");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn review_notes_use_the_blockers_already_read() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 3, 9).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let task = CreateWorkItem {
		goal: "字".repeat(20_000),
		input: Some(json!("x".repeat(65_000))),
		review: ReviewPolicy::Reviewer { reviewer: Party::Agent(office.agents[1].id.clone()) },
		..office.task(0)
	};
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	let blocker = async || -> Outcome<WorkItemId> {
		let item = person.create_work_item(id, &task, &random()).await?;
		let run = worker.claim_work_item(id, &item.id, &claim(None), &random()).await?;
		worker.submit_run(&Held::from(&run), &submit, &random()).await?;
		Ok(item.id)
	};
	let blocked_by = few_at_a_time((0..50).map(|_| blocker())).await?;
	let mut costs = vec![];
	for (agent, notes) in [(2, 0), (1, 50)] {
		let wanted = CreateWorkItem { blocked_by: blocked_by.clone(), ..office.task(agent) };
		line.heard();
		let made = person.create_work_item(id, &wanted, &random()).await?;
		assert_eq!(made.notes.len(), notes);
		costs.push(asked(&line)?.len());
	}
	println!("Review notes: {costs:?}");
	assert_eq!(costs[0], costs[1], "without and with notes");
	guild.clean().await
}

/// Each open question is about other work, and to know who may see it, Guild looks at that work, at the work above it
/// and at who holds that. It does so for all of them together.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_many_questions_asks_the_database_no_more_often() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 2, 60).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let to = Party::Member(person.get_me().await?.memberships[0].member_id.clone());
	let wanted = CreateAsk {
		to,
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let (holder, other) = (office.worker(0), office.worker(1));
	let part = async || -> Outcome {
		let whole = office.assign(0).await?.id;
		holder.claim_work_item(id, &whole, &claim(None), &random()).await?;
		let part = CreateWorkItem { parent_id: Some(whole), assignee: None, start: false, ..office.task(0) };
		let part = person.create_work_item(id, &part, &random()).await?.id;
		person.create_ask(id, &part, &wanted, &random()).await?;
		Ok(())
	};
	let query = AskQuery { state: Some(AskState::Open), limit: Some(PAGE), ..Default::default() };
	let list = async |caller: &Client, sees: usize| -> Outcome<Vec<String>> {
		line.heard();
		assert_eq!(caller.list_asks(id, &query).await?.items.len(), sees);
		asked_for_page(&line)
	};
	let mut costs = vec![];
	for (more, all) in [(2, 2), (43, 45)] {
		few_at_a_time((0..more).map(|_| part())).await?;
		costs.push([list(&other, 0).await?, list(&holder, all).await?, list(person, all).await?]);
	}
	assert_eq!(costs[0], costs[1]);
	let [hidden, held, _] = &costs[1];
	println!("{hidden:?}");
	assert_eq!(hidden, held);
	guild.clean().await
}

/// Each of these is held by a limit, and to say which one, Guild looks at everything above it. Each has a parent, a root
/// and a department of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_much_held_work_asks_the_database_no_more_often() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 100).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let one = Limits { max_runs_per_period: Some(1), ..Default::default() };
	let part = async |n: usize| -> Outcome {
		let wanted = json!({ "name": format!("Team {n}"), "leader": Party::Agent(office.agents[0].id.clone()), "routing": "open" });
		let department = person.create_department(id, &serde_json::from_value(wanted)?, &random()).await?.id;
		let root = CreateWorkItem { department_id: Some(department), limits: one.clone(), ..office.task(0) };
		let root = person.create_work_item(id, &root, &random()).await?.id;
		office.worker(0).claim_work_item(id, &root, &claim(None), &random()).await?;
		let whole = CreateWorkItem { parent_id: Some(root), limits: one.clone(), start: false, ..office.task(0) };
		let whole = person.create_work_item(id, &whole, &random()).await?.id;
		let part = CreateWorkItem { parent_id: Some(whole), ..office.task(0) };
		person.create_work_item(id, &part, &random()).await?;
		Ok(())
	};
	let query = WorkItemQuery { status: Some(Status::Queued), limit: Some(PAGE), ..Default::default() };
	let list = async |held: usize| -> Outcome<Vec<String>> {
		line.heard();
		let items = person.list_work_items(id, &query).await?.items;
		assert_eq!(items.iter().filter(|item| item.used_up_limit.is_some()).count(), held);
		let mut asked = asked_for_page(&line)?;
		// MongoDB sends 51 documents of a page at once. Of what is above them, it sends the first 101 and then all others.
		let whole = asked.len();
		asked.retain(|what| what != "getMore");
		assert!(whole - asked.len() <= 2, "more than one second part of each");
		Ok(asked)
	};
	let mut costs = vec![];
	for (more, all) in [(1, 1), (59, 60)] {
		few_at_a_time((0..more).map(|n| part(all + n))).await?;
		costs.push(list(all).await?);
	}
	println!("{:#?}", costs[1]);
	assert_eq!(costs[0], costs[1]);
	guild.clean().await
}

/// The same for a tree. Every part of it is a part of other work, and waits for a part of work in another tree.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_tree_asks_the_database_no_more_often() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 2, 100).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let (holder, other) = (office.worker(0), office.worker(1));
	let make = async |parent: Option<&WorkItemId>, agent: Option<usize>, blocked_by: Vec<WorkItemId>| {
		let assignee = agent.map(|n| Assignee::Agent(office.agents[n].id.clone()));
		let start = agent.is_some();
		let task = CreateWorkItem { parent_id: parent.cloned(), assignee, start, blocked_by, ..office.task(0) };
		Outcome::Ok(person.create_work_item(id, &task, &random()).await?.id)
	};
	let held = async |parent: Option<&WorkItemId>| {
		let item = make(parent, Some(0), vec![]).await?;
		holder.claim_work_item(id, &item, &claim(None), &random()).await?;
		Outcome::Ok(item)
	};
	let root = held(None).await?;
	let seen_by_other = make(Some(&root), Some(1), vec![]).await?;
	let part = async || -> Outcome {
		let elsewhere = held(None).await?;
		let blocker = make(Some(&elsewhere), None, vec![]).await?;
		let whole = held(Some(&root)).await?;
		make(Some(&whole), None, vec![blocker]).await?;
		Ok(())
	};
	let show = async |caller: &Client, sees: usize, outside: usize| -> Outcome<Vec<String>> {
		line.heard();
		let page = PageQuery { limit: Some(PAGE), cursor: None };
		let tree = caller.get_work_tree(id, seen_by_other.as_str(), &page).await?;
		let titles = tree.outside.iter().filter(|blocker| blocker.title.is_some()).count();
		assert_eq!((tree.items.len(), tree.outside.len(), titles), (sees, outside, outside));
		asked_for_page(&line)
	};
	let mut costs = vec![];
	for (more, all) in [(2, 2), (16, 18)] {
		few_at_a_time((0..more).map(|_| part())).await?;
		let everything = 2 + 2 * all;
		costs.push([
			show(&other, 1, 0).await?,
			show(&holder, everything, all).await?,
			show(person, everything, all).await?,
		]);
	}
	println!("{:#?}", costs[1]);
	assert_eq!(costs[0], costs[1]);
	guild.clean().await
}

/// Work that waits for a time is looked for rarely and without a transaction, because a commit or a signal
/// brings the next look forward.
#[tokio::test(flavor = "multi_thread")]
async fn an_idle_replica_asks_little() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	let item = office.assign(0).await?;
	office.worker(0).claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?;
	tokio::time::sleep(Duration::from_secs(6)).await;
	line.heard();
	tokio::time::sleep(Duration::from_secs(12)).await;
	let heard = line.heard();
	// Each kind of such work has a search field with the time, or with a mark that something waits.
	for field in ["lease", "wake", "late", "due", "sweep", "fire", "retry"] {
		let looks: Vec<_> = heard.iter().filter(|asked| asked.what.starts_with("find") && asked.names(field)).collect();
		assert!(!looks.is_empty(), "a signal can get lost, and nobody looks for {field}");
		assert!(looks.len() <= 6, "{} looks for {field}", looks.len());
		assert!(looks.iter().all(|asked| asked.transaction.is_none()), "a transaction only to look for {field}");
	}
	let mut counts = BTreeMap::<_, usize>::new();
	heard.iter().for_each(|asked| *counts.entry((&asked.what, asked.transaction.is_some())).or_default() += 1);
	println!("{} commands: {counts:#?}", heard.len());
	assert!(heard.len() <= 170, "{} commands: {counts:#?}", heard.len());
	guild.clean().await
}

/// Another replica stored something that may be due soon. This one hears of it, and looks long before it would
/// look by itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_signal_brings_the_next_look_forward() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let valkey = Valkey::new(Settings {
		address: format!("rediss://localhost:{}", valkey_port()),
		user: Some("guild".into()),
		password: Some("development".into()),
		authority: Some(std::fs::read_to_string(format!("{TLS}/ca.crt"))?),
		environment: guild.database.clone(),
	})?;
	valkey.connect(Duration::from_secs(10)).await.map_err(|_| "Valkey is down")?;
	let other = Shards::new(Some(valkey), "other".into());
	let started = Instant::now();
	for _ in 0..4 {
		tokio::time::sleep(Duration::from_millis(500)).await;
		line.heard();
		other.tell("wsp_1").await.map_err(|_| "Valkey is down")?;
		until("the replica looks", 10, async || {
			Ok(line.heard().iter().any(|asked| asked.names("lease")).then_some(()))
		})
		.await?;
	}
	// By itself it looks every 5 seconds.
	assert!(started.elapsed() < Duration::from_secs(9), "4 looks took {:?}", started.elapsed());
	guild.clean().await
}
