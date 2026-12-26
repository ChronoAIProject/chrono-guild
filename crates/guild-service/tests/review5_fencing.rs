//! Review 5. Whether a worker whose run ended can still change anything, and whether a repeated request
//! can start or change work that someone else holds now.

mod support;

use std::{
	collections::BTreeMap,
	sync::{Arc, Mutex},
	time::Duration,
};

use guild_client::{
	Client, Error, Held,
	contract::{
		common::*,
		error::ErrorCode,
		ids::{WorkItemId, WorkspaceId},
		lifecycle::Status,
		work::*,
	},
};
use mongodb::bson::doc;
use serde_json::{Value, json};
use support::*;
use tokio::{task::JoinSet, time::Instant};

fn submission() -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

fn beat() -> Heartbeat {
	Heartbeat { lease_seconds: None, progress: None, percent: None, model: None, usage: None, continuation: None }
}

fn release() -> Release {
	Release { reason: String::new(), counts: false, continuation: None, usage: None }
}

fn failure(retryable: bool) -> Fail {
	Fail { failure: Failure { code: "test".into(), message: "Stopped".into() }, retryable, usage: None }
}

/// What Guild said. A stale call must never get the first one.
fn said<T>(answer: Result<T, Error>) -> String {
	match answer {
		Ok(_) => "ACCEPTED".into(),
		Err(error) => error.code().map_or_else(|| format!("{error:?}"), |code| format!("{code:?}")),
	}
}

/// A run that is over, and the one that holds the work item now, if there is one.
struct Case {
	name: &'static str,
	item: WorkItemId,
	old: Held,
	new: Option<Held>,
	/// The new run belongs to another agent.
	others: bool,
	child: Option<WorkItemId>,
}

struct Desk<'a> {
	guild: &'a Guild,
	office: &'a Office,
}

impl Desk<'_> {
	fn workspace(&self) -> &WorkspaceId {
		&self.office.workspace.id
	}

	/// An agent of the runtime through one replica.
	fn worker(&self, replica: usize, agent: usize) -> Client {
		client(&self.guild.replicas[replica].url, "dev-service-svc").as_agent(&self.office.agents[agent].id)
	}

	async fn start(&self, agent: usize) -> Outcome<(WorkItemId, Held)> {
		let item = self.office.assign(agent).await?;
		let run =
			self.worker(0, agent).claim_work_item(self.workspace(), &item.id, &claim(Some(30)), &random()).await?;
		Ok((item.id, Held::from(&run)))
	}

	async fn child(&self, agent: usize, item: &WorkItemId, run: &Held) -> Outcome<WorkItemId> {
		let child = CreateWorkItem { parent_id: Some(item.clone()), start: false, ..self.office.task(agent) };
		Ok(self.worker(0, agent).during(run).create_work_item(self.workspace(), &child, &random()).await?.id)
	}

	/// With a long lease, so that this run lives to the end of the test.
	async fn claim_again(&self, agent: usize, item: &WorkItemId) -> Outcome<Held> {
		until("the work item is on offer again", 40, async || {
			match self.worker(0, agent).claim_work_item(self.workspace(), item, &claim(Some(900)), &random()).await {
				Ok(briefing) => Ok(Some(Held::from(&briefing))),
				Err(error) if error.code() == Some(ErrorCode::NotClaimable) => Ok(None),
				Err(error) => Err(error.into()),
			}
		})
		.await
	}

	/// What the stale calls must leave as it is.
	async fn state(&self, case: &Case) -> Outcome<Value> {
		let runs = self.guild.all("runs").await?;
		let mine = |held: &Held| runs.iter().find(|run| run["run"]["id"] == held.run_id.as_str()).cloned();
		let items = self.guild.all("work_items").await?;
		let item = items.iter().find(|doc| doc["item"]["id"] == case.item.as_str()).ok_or("no item")?;
		let kept = ["status", "run_id", "fence", "result", "failure", "assignee", "closed_at", "usage", "attempts"];
		let item: BTreeMap<&str, &Value> = kept.iter().map(|name| (*name, &item["item"][*name])).collect();
		let children: Vec<(&Value, &Value)> = items
			.iter()
			.filter(|doc| doc["item"]["parent_id"] == case.item.as_str())
			.map(|doc| (&doc["item"]["status"], &doc["item"]["assignee"]))
			.collect();
		Ok(
			json!({ "old run": mine(&case.old), "new run": case.new.as_ref().and_then(mine), "item": item, "children": children }),
		)
	}

	/// Everything a worker can send about a run that is over, through the other replica.
	async fn stale_calls(&self, case: &Case) -> Vec<(String, String)> {
		let (workspace, stale) = (self.workspace(), self.worker(1, 0));
		let mut tries = vec![("its old run and fence", case.old.clone())];
		if let Some(new) = &case.new {
			tries.push(("its old run with the new fence", Held { fence: new.fence, ..case.old.clone() }));
			tries.push(("the new run with its old fence", Held { fence: case.old.fence, ..new.clone() }));
			if case.others {
				tries.push(("the other agent's run and fence", new.clone()));
			}
		}
		let mut answers = vec![];
		for (which, held) in &tries {
			let longer = Heartbeat { lease_seconds: Some(900), progress: Some("still here".into()), ..beat() };
			let spent =
				Heartbeat { usage: Some(Usage { input_tokens: 1, output_tokens: 1, spend_micros: 5 }), ..beat() };
			let calls = [
				("heartbeat", said(stale.heartbeat_run(held, &beat()).await)),
				("heartbeat for a longer lease", said(stale.heartbeat_run(held, &longer).await)),
				("heartbeat with usage", said(stale.heartbeat_run(held, &spent).await)),
				("submit", said(stale.submit_run(held, &submission(), &random()).await)),
				("release", said(stale.release_run(held, &release(), &random()).await)),
				("fail for good", said(stale.fail_run(held, &failure(false), &random()).await)),
				("fail to try again", said(stale.fail_run(held, &failure(true), &random()).await)),
			];
			answers.extend(calls.map(|(call, answer)| (format!("{call} with {which}"), answer)));
		}
		let mut acting = vec![("its old run", stale.during(&case.old))];
		if let Some(new) = case.new.as_ref().filter(|_| case.others) {
			acting.push(("the other agent's run", stale.during(new)));
		}
		for (which, agent) in &acting {
			let wanted = CreateWorkItem { parent_id: Some(case.item.clone()), ..self.office.task(0) };
			let made = agent.create_work_item(workspace, &wanted, &random()).await;
			answers.push((format!("create a child, acting in {which}"), said(made)));
			if let Some(child) = &case.child {
				let to =
					Assign { assignee: Some(Assignee::Agent(self.office.agents[0].id.clone())), note: String::new() };
				let assigned = agent.assign_work_item(workspace, child, &to, &random()).await;
				answers.push((format!("assign the child, acting in {which}"), said(assigned)));
				let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
				let closed = agent.close_work_item(workspace, child, &close, &random()).await;
				answers.push((format!("close the child, acting in {which}"), said(closed)));
			}
		}
		answers
	}
}

/// W6 and W8: both headers get `stale_fence` once the run is over, even if the same agent has claimed the
/// work item again, and the run can never become valid again.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_whose_run_ended_changes_nothing() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 2, 20).await?;
	let desk = Desk { guild: &guild, office: &office };
	let (workspace, person) = (desk.workspace(), &office.person);
	let mut cases = vec![];

	// The lease of this one runs out while the others are prepared.
	let (lost_item, lost) = desk.start(0).await?;
	let lost_child = desk.child(0, &lost_item, &lost).await?;
	let lost_at = Instant::now();

	let (item, old) = desk.start(0).await?;
	desk.worker(0, 0).submit_run(&old, &submission(), &random()).await?;
	cases.push(Case { name: "submitted", item, old, new: None, others: false, child: None });

	let (item, old) = desk.start(0).await?;
	let child = Some(desk.child(0, &item, &old).await?);
	desk.worker(0, 0).release_run(&old, &release(), &random()).await?;
	let new = Some(desk.claim_again(0, &item).await?);
	cases.push(Case { name: "released, and the same agent claimed again", item, old, new, others: false, child });

	let (item, old) = desk.start(0).await?;
	let child = Some(desk.child(0, &item, &old).await?);
	desk.worker(0, 0).fail_run(&old, &failure(false), &random()).await?;
	cases.push(Case { name: "failed for good", item, old, new: None, others: false, child });

	let (item, old) = desk.start(0).await?;
	desk.worker(0, 0).fail_run(&old, &failure(true), &random()).await?;
	cases.push(Case { name: "failed, to be tried again", item, old, new: None, others: false, child: None });

	let (item, old) = desk.start(0).await?;
	let child = Some(desk.child(0, &item, &old).await?);
	let to = Assign { assignee: Some(Assignee::Agent(office.agents[1].id.clone())), note: String::new() };
	person.assign_work_item(workspace, &item, &to, &random()).await?;
	let new = Some(desk.claim_again(1, &item).await?);
	cases.push(Case { name: "given to another agent, who claimed", item, old, new, others: true, child });

	let (item, old) = desk.start(0).await?;
	let child = Some(desk.child(0, &item, &old).await?);
	let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
	person.close_work_item(workspace, &item, &close, &random()).await?;
	cases.push(Case { name: "closed by a person", item, old, new: None, others: false, child });

	let expired = until("the lease runs out", 60, async || {
		Ok((person.get_run(workspace, &lost.run_id).await?.state == RunState::Expired).then(|| lost_at.elapsed()))
	})
	.await?;
	println!("a lease of 30 s was ended {:.1} s after the claim", expired.as_secs_f64());
	let new = Some(desk.claim_again(0, &lost_item).await?);
	let name = "lease ran out, and the same agent claimed again";
	cases.push(Case { name, item: lost_item, old: lost, new, others: false, child: Some(lost_child) });

	let mut wrong = vec![];
	for case in &cases {
		let before = desk.state(case).await?;
		let answers = desk.stale_calls(case).await;
		let after = desk.state(case).await?;
		let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
		for (_, answer) in &answers {
			*counts.entry(answer).or_default() += 1;
		}
		println!("{}: {} stale calls, answers {counts:?}", case.name, answers.len());
		for (call, answer) in
			answers.iter().filter(|(_, answer)| !["StaleFence", "Forbidden", "NotFound"].contains(&answer.as_str()))
		{
			println!("  {call}: {answer}");
			wrong.push(format!("{}: {call}: {answer}", case.name));
		}
		if before != after {
			println!("  CHANGED\n  before {before}\n  after  {after}");
			wrong.push(format!("{}: the records changed", case.name));
		}
	}
	// Whoever holds a work item now can still finish it.
	for case in cases.iter().filter(|case| case.new.is_some()) {
		let (new, agent) = (case.new.as_ref().unwrap(), usize::from(case.others));
		let children = guild.all("work_items").await?;
		for child in children
			.iter()
			.filter(|doc| doc["item"]["parent_id"] == case.item.as_str() && doc["item"]["closed_at"].is_null())
		{
			let id = WorkItemId::try_from(child["item"]["id"].as_str().unwrap().to_owned()).map_err(|_| "id")?;
			let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
			person.close_work_item(workspace, &id, &close, &random()).await?;
		}
		desk.worker(1, agent).heartbeat_run(new, &beat()).await?;
		let done = desk.worker(1, agent).submit_run(new, &submission(), &random()).await?;
		assert_eq!(done.status, Status::Completed, "{}", case.name);
	}
	assert!(wrong.is_empty(), "{wrong:#?}");
	check_records(&guild).await?;
	guild.clean().await
}

/// A claim that is sent again gets its own run back only while that run is active. Afterwards it gets
/// `stale_fence`, whoever holds the work item by then.
#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_request_never_reaches_work_that_went_on() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 2, 20).await?;
	let desk = Desk { guild: &guild, office: &office };
	let workspace = desk.workspace();
	let code = |answer: Result<Briefing, Error>| answer.map(|b| b.run.id.to_string()).map_err(|e| e.code());
	let item = office.assign(0).await?.id;
	let key = random();
	let again = async |replica: usize, lease: u32, key: &str| {
		code(desk.worker(replica, 0).claim_work_item(workspace, &item, &claim(Some(lease)), key).await)
	};
	let first = desk.worker(0, 0).claim_work_item(workspace, &item, &claim(Some(30)), &key).await?;
	let mut table = vec![];
	let own = Ok(first.run.id.to_string());
	table.push(("while its run is active, through the other replica", again(1, 30, &key).await, own.clone()));
	table.push(("with another body", again(1, 60, &key).await, Err(Some(ErrorCode::IdempotencyConflict))));

	let another = Held { fence: Fence(first.run.fence.0 + 1), ..Held::from(&first) };
	let wrong = desk.worker(0, 0).release_run(&another, &release(), &random()).await;
	let Err(Error::Refused(wrong)) = wrong else { return Err("it took the fence of another run".into()) };
	assert_eq!((wrong.problem.code, wrong.problem.conflict), (ErrorCode::StaleFence, None), "this run goes on");
	desk.worker(0, 0).release_run(&Held::from(&first), &release(), &random()).await?;
	let stale = Err(Some(ErrorCode::StaleFence));
	table.push(("after its run was released", again(1, 30, &key).await, stale.clone()));
	// A refusal is stored under its key too, so a claim that came too early needs a new key.
	let mut second_key = random();
	let second = until("the work item is on offer again", 40, async || {
		match desk.worker(0, 0).claim_work_item(workspace, &item, &claim(Some(30)), &second_key).await {
			Ok(briefing) => Ok(Some(briefing)),
			Err(error) if error.code() == Some(ErrorCode::NotClaimable) => {
				second_key = random();
				Ok(None)
			}
			Err(error) => Err(error.into()),
		}
	})
	.await?;
	table.push(("after the same agent claimed again with a new key", again(1, 30, &key).await, stale.clone()));

	let to = Assign { assignee: Some(Assignee::Agent(office.agents[1].id.clone())), note: String::new() };
	office.person.assign_work_item(workspace, &item, &to, &random()).await?;
	// The other agent uses the very same key text. It is another caller, so this is its own claim.
	let third = until("the other agent can claim", 40, async || {
		match desk.worker(1, 1).claim_work_item(workspace, &item, &claim(Some(30)), &key).await {
			Ok(briefing) => Ok(Some(briefing)),
			Err(error) if error.code() == Some(ErrorCode::NotClaimable) => {
				Err("refused, and the refusal is stored".into())
			}
			Err(error) => Err(error.into()),
		}
	})
	.await?;
	table.push(("its first key, while another agent holds the work item", again(1, 30, &key).await, stale.clone()));
	table.push(("its first key, through the first replica", again(0, 30, &key).await, stale.clone()));
	table.push((
		"its second key, while another agent holds the work item",
		again(0, 30, &second_key).await,
		stale.clone(),
	));
	let runtime = client(&guild.replicas[1].url, "dev-service-svc");
	let bare = code(runtime.claim_work_item(workspace, &item, &claim(Some(30)), &key).await);
	// The runtime itself sees no work item, so it learns nothing about this one.
	table.push(("the same key from the runtime without an agent", bare, Err(Some(ErrorCode::NotFound))));

	let (held, done_key) = (Held::from(&third), random());
	let other = desk.worker(0, 1);
	let done = other.submit_run(&held, &submission(), &done_key).await?;
	let item_code =
		|answer: Result<WorkItem, Error>| answer.map(|item| format!("{:?}", item.status)).map_err(|e| e.code());
	let mut finish = vec![];
	finish.push((
		"the submit once more",
		item_code(other.submit_run(&held, &submission(), &done_key).await),
		Ok("Completed".to_owned()),
	));
	let mut changed = submission();
	changed.result.summary = "Something else".into();
	let conflict = Err(Some(ErrorCode::IdempotencyConflict));
	finish.push((
		"its key with another body",
		item_code(other.submit_run(&held, &changed, &done_key).await),
		conflict.clone(),
	));
	finish.push((
		"its key for a release",
		item_code(other.release_run(&held, &release(), &done_key).await),
		conflict.clone(),
	));
	let fence = Held { fence: second.run.fence, ..held.clone() };
	finish.push((
		"its key with another fence",
		item_code(other.submit_run(&fence, &submission(), &done_key).await),
		conflict,
	));
	let first_agent = desk.worker(1, 0);
	let stolen = item_code(first_agent.submit_run(&held, &submission(), &done_key).await);
	finish.push(("its key from the first agent", stolen, Err(Some(ErrorCode::Forbidden))));
	assert_eq!(done.status, Status::Completed);

	println!("A claim that is sent again");
	let mut wrong = 0;
	for (what, got, expected) in &table {
		println!("  {what}: {got:?}{}", if got == expected { "" } else { ". DIFFERS" });
		wrong += usize::from(got != expected);
	}
	println!("A submit that is sent again");
	for (what, got, expected) in &finish {
		println!("  {what}: {got:?}{}", if got == expected { "" } else { ". DIFFERS" });
		wrong += usize::from(got != expected);
	}
	let runs = guild.all("runs").await?;
	let states: Vec<(u64, &str)> =
		runs.iter().map(|run| (run["run"]["fence"].as_u64().unwrap(), run["run"]["state"].as_str().unwrap())).collect();
	println!("runs of the work item, as (fence, state): {states:?}");
	assert_eq!(states.len(), 3, "a repeat started a run");
	assert_eq!(wrong, 0);
	check_records(&guild).await?;
	guild.clean().await
}

type Ended = Arc<Mutex<Vec<(usize, WorkItemId, Held, String)>>>;

/// Random work, workers that vanish, and callers that go on sending for runs that are over. In the
/// middle one replica dies and the database gets a new primary.
///
/// It changes the primary of the database it is pointed at. So it runs only against one of its own.
#[tokio::test(flavor = "multi_thread")]
async fn ended_runs_stay_ended_through_a_lost_replica_and_a_new_primary() -> Outcome {
	if !mongodb_url().contains("replicaSet=review5") {
		println!("skipped: point GUILD_TEST_MONGODB_URL at a replica set of your own that is named review5");
		return Ok(());
	}
	let mut guild = Guild::start(2).await?;
	let receiver = Receiver::start().await?;
	let office = Arc::new(Office::open(&guild, &receiver, 3, 3).await?);
	let (ended, lost): (Ended, Ended) = Default::default();
	let wrong: Arc<Mutex<Vec<String>>> = Default::default();
	let counts: Arc<Mutex<BTreeMap<String, usize>>> = Default::default();
	let ends = Instant::now() + Duration::from_secs(45);
	let mut people = JoinSet::new();
	for _ in 0..6 {
		let (office, ended, lost) = (office.clone(), ended.clone(), lost.clone());
		people.spawn(async move {
			let mut held = vec![];
			while Instant::now() < ends {
				work(&office, &mut held, &ended, &lost).await;
			}
			lost.lock().unwrap().extend(held);
		});
	}
	for _ in 0..3 {
		let (office, ended, lost) = (office.clone(), ended.clone(), lost.clone());
		let (wrong, counts) = (wrong.clone(), counts.clone());
		people.spawn(async move {
			while Instant::now() < ends {
				haunt(&office, &ended, &lost, &wrong, &counts).await;
			}
		});
	}
	let admin = mongodb::Client::with_uri_str(mongodb_url()).await?.database("admin");
	let primary = async || {
		Outcome::Ok(admin.run_command(doc! { "hello": 1 }).await?.get_str("primary").unwrap_or("none").to_owned())
	};
	tokio::time::sleep(Duration::from_secs(10)).await;
	guild.replicas[1].kill().await;
	guild.add().await?;
	println!("after 10 s the second replica was killed and a third one started");
	tokio::time::sleep(Duration::from_secs(8)).await;
	let before = primary().await?;
	let _ = admin.run_command(doc! { "replSetStepDown": 30, "force": true }).await;
	let after = until("another node is primary", 30, async || {
		Ok(primary().await.ok().filter(|now| now != "none" && *now != before))
	})
	.await?;
	println!("after 18 s the primary changed from {before} to {after}");
	people.join_all().await;

	// Every run that was left alone has run out by now, or does so soon.
	until("every lost run is over", 60, async || {
		Ok(guild.all("runs").await?.iter().all(|run| run["run"]["state"] != "active").then_some(()))
	})
	.await?;
	let (runs, items) = (guild.all("runs").await?, guild.all("work_items").await?);
	let mut states: BTreeMap<&str, usize> = BTreeMap::new();
	let mut by_item: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
	for run in &runs {
		*states.entry(run["run"]["state"].as_str().unwrap()).or_default() += 1;
		by_item.entry(run["run"]["work_item_id"].as_str().unwrap()).or_default().push(run);
	}
	let at = |time: &Value| time.as_str().map(|text| text.parse::<jiff::Timestamp>().unwrap().as_millisecond());
	let mut overlaps = vec![];
	for (item, runs) in &mut by_item {
		runs.sort_by_key(|run| run["run"]["fence"].as_u64());
		for pair in runs.windows(2) {
			let (ended, started) = (at(&pair[0]["run"]["ended_at"]), at(&pair[1]["run"]["started_at"]));
			if ended.is_none() || ended > started {
				overlaps.push(format!(
					"{item}: fence {} ended {ended:?}, the next started {started:?}",
					pair[0]["run"]["fence"]
				));
			}
		}
	}
	println!("{} work items, {} runs by state {states:?}", items.len(), runs.len());
	println!("calls for runs that were over, by answer: {:?}", counts.lock().unwrap());
	let wrong = wrong.lock().unwrap().clone();
	assert!(overlaps.is_empty(), "two runs held one work item: {overlaps:#?}");
	assert!(
		wrong.is_empty(),
		"{} calls for a run that was over were accepted, such as {:#?}",
		wrong.len(),
		&wrong[..wrong.len().min(5)]
	);
	assert!(runs.len() > 50 && states.get("expired").is_some_and(|n| *n > 0), "too little happened to say anything");
	check_records(&guild).await?;
	guild.clean().await
}

/// One step of a worker. It forgets a run when Guild says that it ended, and sometimes it just walks away.
async fn work(office: &Office, held: &mut Vec<(usize, WorkItemId, Held, String)>, ended: &Ended, lost: &Ended) {
	let workspace = &office.workspace.id;
	let agent = pick(3);
	let key = random();
	let over = |error: &Error| {
		matches!(error.code(), Some(ErrorCode::StaleFence | ErrorCode::Forbidden | ErrorCode::NotFound))
	};
	match pick(12) {
		0..3 => {
			let _ = office.person.create_work_item(workspace, &office.task(agent), &key).await;
		}
		3..6 => {
			let query = WorkItemQuery { claimable: Some(true), ..Default::default() };
			let Ok(open) = office.worker(agent).list_work_items(workspace, &query).await else { return };
			if open.items.is_empty() {
				return;
			}
			let item = &open.items[pick(open.items.len())].id;
			if let Ok(run) = office.worker(agent).claim_work_item(workspace, item, &claim(Some(30)), &key).await {
				held.push((agent, item.clone(), Held::from(&run), key));
			}
		}
		6 => {
			let Ok(items) = office.person.list_work_items(workspace, &Default::default()).await else { return };
			if items.items.is_empty() {
				return;
			}
			let item = &items.items[pick(items.items.len())].id;
			let to = Assign { assignee: Some(Assignee::Agent(office.agents[agent].id.clone())), note: String::new() };
			let _ = office.person.assign_work_item(workspace, item, &to, &key).await;
		}
		_ if held.is_empty() => {}
		choice => {
			let entry = held.swap_remove(pick(held.len()));
			let worker = office.worker(entry.0);
			let answer = match choice {
				7 | 8 => worker.heartbeat_run(&entry.2, &beat()).await.map(drop),
				9 => worker.release_run(&entry.2, &release(), &key).await.map(drop),
				10 => worker.submit_run(&entry.2, &submission(), &key).await.map(drop),
				_ => {
					// The worker vanishes and its lease runs out.
					lost.lock().unwrap().push(entry);
					return;
				}
			};
			match answer {
				Ok(()) if choice < 9 => held.push(entry),
				Ok(()) => ended.lock().unwrap().push(entry),
				Err(error) if over(&error) => ended.lock().unwrap().push(entry),
				// Nobody knows whether it ended.
				Err(_) => lost.lock().unwrap().push(entry),
			}
		}
	}
}

/// One call for a run that is over.
async fn haunt(
	office: &Office,
	ended: &Ended,
	lost: &Ended,
	wrong: &Mutex<Vec<String>>,
	counts: &Mutex<BTreeMap<String, usize>>,
) {
	let workspace = &office.workspace.id;
	// One lost run is looked at each time, and it goes to the end of the line if it is still active.
	let waiting = {
		let mut lost = lost.lock().unwrap();
		if lost.is_empty() { None } else { Some(lost.remove(0)) }
	};
	if let Some(entry) = waiting {
		let over =
			office.person.get_run(workspace, &entry.2.run_id).await.is_ok_and(|run| run.state != RunState::Active);
		if over {
			ended.lock().unwrap().push(entry);
		} else {
			lost.lock().unwrap().push(entry);
		}
	}
	let entry = {
		let ended = ended.lock().unwrap();
		if ended.is_empty() { None } else { Some(ended[pick(ended.len())].clone()) }
	};
	let Some((agent, item, run, key)) = entry else {
		tokio::time::sleep(Duration::from_millis(20)).await;
		return;
	};
	let worker = office.worker(agent);
	let (call, answer) = match pick(6) {
		0 => ("heartbeat", said(worker.heartbeat_run(&run, &beat()).await)),
		1 => ("submit", said(worker.submit_run(&run, &submission(), &random()).await)),
		2 => ("release", said(worker.release_run(&run, &release(), &random()).await)),
		3 => ("fail", said(worker.fail_run(&run, &failure(true), &random()).await)),
		4 => {
			let child = CreateWorkItem { parent_id: Some(item.clone()), ..office.task(agent) };
			("create a child", said(worker.during(&run).create_work_item(workspace, &child, &random()).await))
		}
		_ => ("the claim once more", said(worker.claim_work_item(workspace, &item, &claim(Some(30)), &key).await)),
	};
	if answer == "ACCEPTED" {
		wrong.lock().unwrap().push(format!("{call} for run {} with fence {}", run.run_id, run.fence.0));
	}
	let short = if answer.len() > 40 { "no answer or a server error".to_owned() } else { answer };
	*counts.lock().unwrap().entry(short).or_default() += 1;
}
