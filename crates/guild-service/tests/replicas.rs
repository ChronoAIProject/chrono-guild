//! What must hold when several replicas share one database and one of them can die at any moment.

mod support;

use std::{future::Future, future::IntoFuture, sync::atomic::Ordering, task::Poll, time::Duration};

use guild_client::{
	Error, Held,
	contract::{ask::*, common::*, error::ErrorCode, ids::WorkItemId, lifecycle::Status, work::*},
};
use guild_service::store::{Doc, Scalar, Store};
use mongodb::bson::{Document, doc};
use support::*;
use tokio::task::JoinSet;

fn submission() -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

fn spent(spend_micros: u64) -> Option<Usage> {
	Some(Usage { input_tokens: 0, output_tokens: 0, spend_micros })
}

fn beat() -> Heartbeat {
	Heartbeat { lease_seconds: None, progress: None, percent: None, model: None, usage: None, continuation: None }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_conformance_check_passes_across_two_replicas() -> Outcome {
	let guild = Guild::start(2).await?;
	// The built program, because a cargo that a test starts takes any compiler that it finds.
	let checks = std::path::Path::new(env!("CARGO_BIN_EXE_guild")).with_file_name("guild-conformance");
	let run = tokio::process::Command::new(checks).args(["--url", &guild.url]).output().await?;
	assert!(run.status.success(), "{run:?}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn many_claims_through_both_replicas_give_one_run() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 50).await?;
	for _ in 0..5 {
		let item = office.assign(0).await?;
		let mut claims = JoinSet::new();
		for _ in 0..20 {
			let (worker, workspace, id) = (office.worker(0), office.workspace.id.clone(), item.id.clone());
			claims.spawn(async move { worker.claim_work_item(&workspace, &id, &claim(None), &random()).await });
		}
		let (won, lost): (Vec<_>, Vec<_>) = claims.join_all().await.into_iter().partition(Result::is_ok);
		assert_eq!(won.len(), 1);
		for refusal in lost {
			assert_eq!(refusal.unwrap_err().code(), Some(ErrorCode::NotClaimable));
		}
	}
	guild.clean().await
}

/// The database is so slow that the last one would wait too long if they looked one after the other.
#[tokio::test(flavor = "multi_thread")]
async fn those_who_lose_a_claim_do_not_wait_for_each_other() -> Outcome {
	let line = Line::to(mongodb_port()).await?;
	let mut guild = Guild::start(0).await?;
	guild.settings = vec![("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port))];
	guild.add().await?;
	guild.add().await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 50).await?;
	let item = office.assign(0).await?;
	line.slow(Duration::from_millis(50));
	let mut claims = JoinSet::new();
	for _ in 0..20 {
		let (worker, workspace, id) = (office.worker(0), office.workspace.id.clone(), item.id.clone());
		claims.spawn(async move { worker.claim_work_item(&workspace, &id, &claim(None), &random()).await });
	}
	let (won, lost): (Vec<_>, Vec<_>) = claims.join_all().await.into_iter().partition(Result::is_ok);
	line.slow(Duration::ZERO);
	assert_eq!(won.len(), 1);
	for refusal in lost {
		let refusal = refusal.unwrap_err();
		assert_eq!(refusal.code(), Some(ErrorCode::NotClaimable), "{refusal}");
	}
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_never_holds_more_than_its_limit() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 2).await?;
	let mut claims = JoinSet::new();
	for _ in 0..8 {
		let item = office.assign(0).await?;
		let (worker, workspace) = (office.worker(0), office.workspace.id.clone());
		claims.spawn(async move { worker.claim_work_item(&workspace, &item.id, &claim(None), &random()).await });
	}
	assert_eq!(claims.join_all().await.iter().filter(|c| c.is_ok()).count(), 2);
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn one_key_sent_to_both_replicas_at_once_does_the_work_once() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 1).await?;
	for _ in 0..5 {
		let (key, task) = (random(), office.task(0));
		let mut sent = JoinSet::new();
		for replica in guild.replicas.iter().cycle().take(6) {
			let person = client(&replica.url, "dev-person-alice");
			let (workspace, task, key) = (office.workspace.id.clone(), task.clone(), key.clone());
			sent.spawn(async move { person.create_work_item(&workspace, &task, &key).await });
		}
		let made: Vec<WorkItem> = sent.join_all().await.into_iter().collect::<Result<_, _>>()?;
		assert!(made.iter().all(|item| *item == made[0]));
	}
	assert_eq!(guild.all("work_items").await?.len(), 5);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_replica_and_a_lost_worker_leave_work_that_others_finish() -> Outcome {
	let mut guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 1).await?;
	let item = office.assign(0).await?;
	let worker = office.worker(0);
	let first = worker.claim_work_item(&office.workspace.id, &item.id, &claim(Some(30)), &random()).await?;
	guild.replicas[0].kill().await;
	let mut key = random();
	let second = until("the work is on offer again", 60, async || {
		match worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &key).await {
			Ok(briefing) => Ok(Some(briefing)),
			Err(error) if error.code() == Some(ErrorCode::NotClaimable) => {
				key = random();
				Ok(None)
			}
			// The replica died with the request. Nobody knows whether it did the work, so the key stays.
			Err(error) if error.repeat().is_some() => Ok(None),
			Err(error) => Err(error.into()),
		}
	})
	.await?;
	assert_eq!(second.run.fence.0, first.run.fence.0 + 1);
	assert_eq!(second.earlier_runs[0].state, RunState::Expired);
	let (old, new) = (Held::from(&first), Held::from(&second));
	let refusals = [
		worker.heartbeat_run(&old, &beat()).await.err(),
		worker.submit_run(&old, &submission(), &random()).await.err(),
		worker
			.release_run(
				&old,
				&Release { reason: String::new(), counts: true, continuation: None, usage: None },
				&random(),
			)
			.await
			.err(),
	];
	for refusal in refusals {
		assert_eq!(refusal.as_ref().and_then(Error::code), Some(ErrorCode::StaleFence));
	}
	assert_eq!(worker.submit_run(&new, &submission(), &random()).await?.status, Status::Completed);
	check_records(&guild).await?;
	guild.clean().await
}

/// The only replica dies after it stored a batch and before anyone accepted it. The next one sends the
/// same bytes under the same id, and then everything after them.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_between_commit_and_send_loses_no_event() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 1).await?;
	office.assign(0).await?;
	settled(&guild, &office).await?;
	receiver.accepts.store(false, Ordering::Relaxed);
	let item = office.assign(0).await?;
	let refused = until("a refused attempt", 10, async || {
		Ok(receiver.attempts(&office.secret)?.into_iter().find(|(_, _, accepted)| !accepted))
	})
	.await?;
	let last = office.assign(0).await?;
	guild.replicas[0].kill().await;
	receiver.accepts.store(true, Ordering::Relaxed);
	guild.add().await?;
	settled(&guild, &office).await?;
	let attempts = receiver.attempts(&office.secret)?;
	let repeated: Vec<_> = attempts.iter().filter(|(push, ..)| push.delivery_id == refused.0.delivery_id).collect();
	assert!(repeated.len() > 1 && repeated.iter().all(|(_, body, _)| *body == refused.1));
	for item in [item, last] {
		assert!(delivered(&attempts).iter().any(|(_, subject)| *subject == item.id.to_string()));
	}
	check_records(&guild).await?;
	guild.clean().await
}

/// Two reports that arrive together each see a tree below its limit. One of them must still notice.
#[tokio::test(flavor = "multi_thread")]
async fn reports_that_arrive_together_cannot_pass_a_limit_unseen() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 50).await?;
	for _ in 0..5 {
		let mut root = office.task(0);
		root.limits.max_spend_micros_per_root = Some(100);
		let root = office.person.create_work_item(&office.workspace.id, &root, &random()).await?;
		let mut runs = vec![];
		for _ in 0..4 {
			let child = CreateWorkItem { parent_id: Some(root.id.clone()), ..office.task(0) };
			let child = office.person.create_work_item(&office.workspace.id, &child, &random()).await?;
			let run =
				office.worker(0).claim_work_item(&office.workspace.id, &child.id, &claim(None), &random()).await?;
			runs.push(Held::from(&run));
		}
		let mut reports = JoinSet::new();
		for run in runs {
			let worker = office.worker(0);
			reports.spawn(async move { worker.heartbeat_run(&run, &Heartbeat { usage: spent(30), ..beat() }).await });
		}
		let ended: Vec<Run> = reports.join_all().await.into_iter().collect::<Result<_, _>>()?;
		assert_eq!(ended.iter().filter(|r| r.state == RunState::Revoked).count(), 1);
	}
	guild.clean().await
}

/// Progress is sent every 2 seconds at most. The last word of a burst still arrives.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_progress_of_a_burst_is_sent() -> Outcome {
	let guild = Guild::start(2).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 1).await?;
	let item = office.assign(0).await?;
	let worker = office.worker(0);
	let run = Held::from(&worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?);
	for (word, wait) in [("one", 0), ("two", 0), ("two", 2100), ("two", 2100)] {
		tokio::time::sleep(Duration::from_millis(wait)).await;
		worker.heartbeat_run(&run, &Heartbeat { progress: Some(word.into()), ..beat() }).await?;
	}
	settled(&guild, &office).await?;
	let sent = guild.all("events").await?;
	let words: Vec<_> = sent.iter().filter_map(|e| e["event"]["data"]["progress"]["message"].as_str()).collect();
	assert_eq!(words, ["one", "two"]);
	guild.clean().await
}

/// Two work items stop at one crossing. A person lets both go on, and the root gets one more allowance.
#[tokio::test(flavor = "multi_thread")]
async fn two_answers_to_one_crossing_raise_the_limit_once() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 50).await?;
	let (workspace, worker) = (&office.workspace.id, office.worker(0));
	let mut root = office.task(0);
	root.limits.max_spend_micros_per_root = Some(100);
	let root = office.person.create_work_item(workspace, &root, &random()).await?;
	let mut runs = vec![];
	for _ in 0..3 {
		let child = CreateWorkItem { parent_id: Some(root.id.clone()), ..office.task(0) };
		let child = office.person.create_work_item(workspace, &child, &random()).await?;
		runs.push((child.id.clone(), worker.claim_work_item(workspace, &child.id, &claim(None), &random()).await?));
	}
	let report = async |n: usize, micros| {
		worker.heartbeat_run(&Held::from(&runs[n].1), &Heartbeat { usage: spent(micros), ..beat() }).await
	};
	assert_eq!(report(0, 100).await?.state, RunState::Revoked);
	assert_eq!(report(1, 1).await?.state, RunState::Revoked);
	for (n, (item, _)) in runs[..2].iter().enumerate() {
		let item = office.person.get_work_item(workspace, item.as_str()).await?;
		let Some(WaitFor::Decision { ask_id }) = item.waiting_for else { return Err("nobody was asked".into()) };
		let answer = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
		office.person.answer_ask(workspace, &ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
		// What is spent between the answers counts.
		assert_eq!(report(2, 60 + n as u64).await?.state, RunState::Active);
	}
	assert_eq!(report(2, 99).await?.state, RunState::Active);
	assert_eq!(report(2, 100).await?.state, RunState::Revoked);
	guild.clean().await
}

/// Everyone does random things at once. Then every rule about the stored records must still hold.
#[tokio::test(flavor = "multi_thread")]
async fn random_work_at_once_keeps_every_record_consistent() -> Outcome {
	let guild = Guild::start(2).await?;
	let receiver = Receiver::start().await?;
	let office = std::sync::Arc::new(Office::open(&guild, &receiver, 3, 2).await?);
	let mut people = JoinSet::new();
	let started = tokio::time::Instant::now();
	let (stop, stopped) = tokio::sync::watch::channel(false);
	for _ in 0..10 {
		let (office, stopped) = (office.clone(), stopped.clone());
		people.spawn(async move {
			let mut held: Vec<(usize, WorkItemId, Held)> = vec![];
			while !*stopped.borrow() {
				let outcome = act(&office, &mut held).await;
				if let Err(error) = outcome
					&& !matches!(error.code(), Some(code) if code != ErrorCode::Internal)
				{
					return Err(error);
				}
			}
			Ok(())
		});
	}
	// A slow machine gets more time for the same work.
	let mut stored = 0;
	while started.elapsed().as_secs() < 12 || (stored <= 200 && started.elapsed().as_secs() < 60) {
		let [workspaces, events] = guild.snapshot(["workspaces", "events"]).await?;
		check_order(&guild, &workspaces[0], &events).await?;
		stored = events.len();
	}
	stop.send(true)?;
	people.join_all().await.into_iter().collect::<Result<Vec<()>, _>>()?;
	settled(&guild, &office).await?;
	check_records(&guild).await?;
	let sent = delivered(&receiver.attempts(&office.secret)?);
	let stored = guild.all("events").await?.len();
	assert!(sent.windows(2).all(|pair| pair[0].0 < pair[1].0), "events arrived out of order");
	assert!(stored > 200 && sent.len() > stored / 2, "{stored} events, {} sent", sent.len());
	guild.clean().await
}

async fn act(office: &Office, held: &mut Vec<(usize, WorkItemId, Held)>) -> Result<(), Error> {
	let workspace = &office.workspace.id;
	let agent = pick(3);
	let key = random();
	match pick(12) {
		0..3 => {
			let mut task = office.task(agent);
			task.priority = [Priority::Low, Priority::Normal, Priority::Urgent][pick(3)];
			if pick(3) == 0 {
				let at = jiff::Timestamp::now() + Duration::from_millis(pick(1500) as u64);
				task.not_before = Some(Timestamp(at.round(jiff::Unit::Millisecond).unwrap()));
			}
			if pick(4) == 0 {
				let open = office.person.list_work_items(workspace, &Default::default()).await?.items;
				task.blocked_by = open.get(pick(open.len().max(1))).map(|item| item.id.clone()).into_iter().collect();
			}
			office.person.create_work_item(workspace, &task, &key).await?;
		}
		3..7 => {
			let query = WorkItemQuery { claimable: Some(true), ..Default::default() };
			let open = office.worker(agent).list_work_items(workspace, &query).await?.items;
			if !open.is_empty() {
				let item = &open[pick(open.len())].id;
				let run = office.worker(agent).claim_work_item(workspace, item, &claim(None), &key).await?;
				held.push((agent, item.clone(), Held::from(&run)));
			}
		}
		7 => {
			let items = office.person.list_work_items(workspace, &Default::default()).await?.items;
			if !items.is_empty() {
				let item = &items[pick(items.len())].id;
				if pick(2) == 0 {
					let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
					office.person.close_work_item(workspace, item, &close, &key).await?;
				} else {
					let to = Some(Assignee::Agent(office.agents[agent].id.clone()));
					let assign = Assign { assignee: to, note: String::new() };
					office.person.assign_work_item(workspace, item, &assign, &key).await?;
				}
			}
		}
		_ if held.is_empty() => {}
		choice => {
			let (agent, item, run) = held.swap_remove(pick(held.len()));
			let worker = office.worker(agent);
			match choice {
				8 => {
					let child = CreateWorkItem { parent_id: Some(item), ..office.task(agent) };
					worker.during(&run).create_work_item(workspace, &child, &key).await?;
				}
				9 => {
					worker.heartbeat_run(&run, &Heartbeat { usage: spent(pick(9) as u64), ..beat() }).await?;
					held.push((agent, item, run));
				}
				10 => {
					let release = Release { reason: String::new(), counts: false, continuation: None, usage: None };
					worker.release_run(&run, &release, &key).await?;
				}
				_ => {
					worker.submit_run(&run, &submission(), &key).await?;
				}
			}
		}
	}
	Ok(())
}

/// A claim for a busy agent changes hundreds of work items. Small writes on the other replica commit
/// first every time, unless the claim can go ahead of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_step_gets_through_while_the_other_replica_writes() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 1).await?;
	let mut item = office.assign(0).await?;
	for _ in 0..299 {
		item = office.assign(0).await?;
	}
	let (busy, other) = (client(&guild.replicas[0].url, "dev-person-alice"), &guild.replicas[1].url);
	let worker = client(other, "dev-service-svc").as_agent(&office.agents[0].id);
	let mut small = office.task(0);
	(small.start, small.assignee) = (false, None);
	let workspace = office.workspace.id.clone();
	let writes = tokio::spawn(async move {
		let mut tick = tokio::time::interval(Duration::from_millis(50));
		loop {
			tick.tick().await;
			busy.create_work_item(&workspace, &small, &random()).await.unwrap();
		}
	});
	tokio::time::sleep(Duration::from_millis(300)).await;
	let run = worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?;
	worker.submit_run(&Held::from(&run), &submission(), &random()).await?;
	assert!(!writes.is_finished(), "a small write failed");
	writes.abort();
	guild.clean().await
}

/// Each question to the database takes 40 ms, so one or more for each work item would take longer than a
/// request may.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_queue_does_not_keep_a_run_from_ending_when_the_database_is_far_away() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let line = Line::to(mongodb_port()).await?;
	guild.settings = vec![("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port))];
	guild.add().await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 1).await?;
	let item = office.assign(0).await?;
	for _ in 0..250 {
		office.assign(0).await?;
	}
	line.slow(Duration::from_millis(20));
	let far = client(&guild.replicas[1].url, "dev-service-svc").as_agent(&office.agents[0].id);
	let run = far.claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?;
	far.submit_run(&Held::from(&run), &submission(), &random()).await?;
	check_records(&guild).await?;
	guild.clean().await
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Note(String);

impl Doc for Note {
	const NAME: &'static str = "notes";
	const TOGETHER: bool = false;
	const PLAIN: bool = true;

	fn key(&self) -> String {
		self.0.clone()
	}

	fn index(&self) -> Vec<(&'static str, Scalar)> {
		vec![]
	}
}

/// A caller goes away or a replica stops, after each possible step of a commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_that_nobody_waits_for_leaves_nothing_locked() -> Outcome {
	let guild = Guild::start(1).await?;
	let store = Store::mongodb(&mongodb_url(), Some(&guild.database), Default::default()).await?;
	let notes = guild.data().await?.collection::<Document>(Note::NAME);
	let mut given_up = 0;
	for round in 0..10 {
		for steps in 0.. {
			let key = format!("{round}/{steps}");
			notes.insert_one(doc! { "_id": &key }).await?;
			let mut tx = store.begin().await.map_err(|_| "no transaction")?;
			tx.get::<Note>("none").await.map_err(|_| "no answer")?;
			tx.put(&Note(key.clone())).await.map_err(|_| "no write")?;
			let mut commit = Box::pin(tx.commit());
			let mut left = steps;
			let ended = std::future::poll_fn(|cx| match commit.as_mut().poll(cx) {
				Poll::Ready(_) => Poll::Ready(true),
				Poll::Pending if left == 0 => Poll::Ready(false),
				Poll::Pending => {
					left -= 1;
					Poll::Pending
				}
			});
			let ended = ended.await;
			drop(commit);
			let change = notes.update_one(doc! { "_id": &key }, doc! { "$set": { "other": 1 } });
			let changed = tokio::time::timeout(Duration::from_secs(5), change.into_future()).await;
			changed.map_err(|_| format!("it stays locked when the commit ends after {steps} steps"))??;
			if ended {
				break;
			}
			given_up += 1;
		}
	}
	assert!(given_up > 0, "every commit ended at once");
	guild.clean().await
}

/// The database accepts connections and says nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_database_holds_nobody_for_long() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let line = Line::to(mongodb_port()).await?;
	guild.settings = vec![("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port))];
	guild.add().await?;
	guild.settings.clear();
	let office = Office::open(&guild, &Receiver::start().await?, 1, 1).await?;
	let person = client(&guild.replicas[1].url, "dev-person-alice");
	person.get_workspace(&office.workspace.id).await?;
	line.hold(Stall::Everything);
	let started = tokio::time::Instant::now();
	let (task, key) = (office.task(0), random());
	let (read, write, ready) = tokio::join!(
		person.get_workspace(&office.workspace.id),
		person.create_work_item(&office.workspace.id, &task, &key),
		async { (person.get_readiness().await.map(|_| ()), started.elapsed()) },
	);
	assert!(started.elapsed() < Duration::from_secs(14), "{:?}", started.elapsed());
	assert!(ready.0.is_err() && ready.1 < Duration::from_secs(4), "{:?}", ready.1);
	assert_eq!(read.unwrap_err().code(), Some(ErrorCode::Unavailable));
	assert_eq!(write.unwrap_err().code(), Some(ErrorCode::Unavailable));
	line.hold(Stall::Nothing);
	until("the replica answers again", 30, async || Ok(person.get_readiness().await.ok())).await?;
	person.create_work_item(&office.workspace.id, &task, &key).await?;
	assert_eq!(guild.all("work_items").await?.len(), 1);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_receiver_that_answers_late_gets_the_same_batch_again() -> Outcome {
	let guild = Guild::start(2).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 1).await?;
	settled(&guild, &office).await?;
	let before = receiver.attempts(&office.secret)?.len();
	receiver.late_ms.store(11_000, Ordering::Relaxed);
	office.assign(0).await?;
	until("two attempts", 20, async || Ok((receiver.attempts(&office.secret)?.len() >= before + 2).then_some(())))
		.await?;
	receiver.late_ms.store(0, Ordering::Relaxed);
	settled(&guild, &office).await?;
	let attempts = receiver.attempts(&office.secret)?;
	let [first, second, ..] = &attempts[before..] else { return Err("too few attempts".into()) };
	assert_eq!((&first.0.delivery_id, &first.1), (&second.0.delivery_id, &second.1));
	guild.clean().await
}

/// A caller can go away at any moment, also while its request takes the workspace for itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_goes_away_leaves_the_workspace_free() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 1).await?;
	let id = office.workspace.id.as_str();
	let line = Line::to(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let store = Store::mongodb(&url, Some(&guild.database), Default::default()).await?;
	let held = [("workspaces", id.to_owned())];
	assert!(store.begin_holding(&held).await.is_ok());
	// The connection is free again once MongoDB has given that up.
	tokio::time::sleep(Duration::from_millis(500)).await;
	line.slow(Duration::from_millis(200));
	let gone = tokio::time::timeout(Duration::from_millis(300), store.begin_holding(&held)).await;
	assert!(gone.is_err(), "it was too fast to go away in the middle");
	tokio::time::sleep(Duration::from_secs(2)).await;
	tokio::time::timeout(Duration::from_secs(5), office.assign(0)).await.map_err(|_| "the workspace is locked")??;
	guild.clean().await
}

/// A heartbeat is small, and the first to commit wins. The database is far away and the heartbeats are so
/// many that one of them always commits before a larger change of the same run, or has it locked.
#[tokio::test(flavor = "multi_thread")]
async fn heartbeats_hold_up_nobody_who_ends_the_run() -> Outcome {
	let line = Line::to(mongodb_port()).await?;
	let mut guild = Guild::start(0).await?;
	guild.settings = vec![("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port))];
	guild.add().await?;
	guild.add().await?;
	let office = Office::open(&guild, &Receiver::start().await?, 2, 1).await?;
	let id = &office.workspace.id;
	let mut runs = vec![];
	let mut beating = JoinSet::new();
	for agent in 0..2 {
		let item = office.assign(agent).await?;
		let run = Held::from(&office.worker(agent).claim_work_item(id, &item.id, &claim(Some(60)), &random()).await?);
		for replica in guild.replicas.iter().flat_map(|replica| [replica; 6]) {
			let worker = client(&replica.url, "dev-service-svc").as_agent(&office.agents[agent].id);
			let run = run.clone();
			beating.spawn(async move {
				loop {
					let _ = worker.heartbeat_run(&run, &beat()).await;
					tokio::time::sleep(Duration::from_millis(1)).await;
				}
			});
		}
		runs.push((item, run));
	}
	line.slow(Duration::from_millis(20));
	tokio::time::sleep(Duration::from_secs(1)).await;
	let submitted = office.worker(0).submit_run(&runs[0].1, &submission(), &random()).await?;
	assert_eq!(submitted.status, Status::Completed);
	let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
	let closed = office.person.close_work_item(id, &runs[1].0.id, &close, &random()).await?;
	assert_eq!(closed.status, Status::Canceled);
	assert!(beating.try_join_next().is_none());
	line.slow(Duration::ZERO);
	check_records(&guild).await?;
	guild.clean().await
}

/// Send the header even to a server that does not know the option yet.
fn at_revision(url: &str, revision: Revision) -> guild_client::Client {
	let mut headers = reqwest::header::HeaderMap::new();
	headers.insert("if-match", format!("\"{}\"", revision.0).parse().unwrap());
	let http = reqwest::Client::builder().default_headers(headers).build().unwrap();
	guild_client::Client::new(http, url, Some(guild_client::Credential::Bearer("dev-person-alice".into())))
}

fn mismatch<T: std::fmt::Debug>(answer: Result<T, Error>, now: Revision) {
	let error = answer.unwrap_err();
	assert_eq!(error.status().unwrap().as_u16(), 412);
	assert_eq!(error.code(), Some(ErrorCode::RevisionMismatch));
	let Error::Refused(refusal) = error else { unreachable!() };
	assert_eq!(refusal.problem.conflict.unwrap().revision, Some(now));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revision_keeps_a_result_and_the_open_spending_decision() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 2, 4).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let mut root = office.task(0);
	root.limits.max_spend_micros_per_root = Some(100);
	let root = person.create_work_item(id, &root, &random()).await?;
	let part = CreateWorkItem { parent_id: Some(root.id), ..office.task(0) };
	let part = person.create_work_item(id, &part, &random()).await?;
	let run = worker.claim_work_item(id, &part.id, &claim(None), &random()).await?;
	let read = run.work_item.revision;
	let mut failed = submission();
	failed.result.summary = "Failed the check".into();
	failed.result.output = Some(serde_json::json!({"verdict":"fail"}));
	failed.usage = spent(100);
	let waiting = worker.submit_run(&Held::from(&run), &failed, &random()).await?;
	assert_eq!((read, waiting.revision, waiting.status), (Revision(2), Revision(3), Status::Waiting));
	assert_eq!(waiting.result.as_ref(), Some(&failed.result));
	let Some(WaitFor::Decision { ask_id }) = &waiting.waiting_for else { panic!("no decision") };
	let ask = person.get_ask(id, ask_id).await?;
	assert!(matches!(ask.body, AskBody::Decision { reason: StopReason::SpendPerRoot, .. }));
	assert_eq!(ask.state, AskState::Open);
	let events = async || person.list_events(id, &Default::default()).await;
	let before = events().await?;
	assert!(!before.more);
	let page = person.get_work_item(id, part.id.as_str()).await?;
	let to = Assign { assignee: office.task(1).assignee, note: String::new() };
	let old = at_revision(&guild.replicas[0].url, read);
	mismatch(old.assign_work_item(id, &part.id, &to, &random()).await, waiting.revision);
	let other = client(&guild.replicas[1].url, "dev-person-alice");
	assert_eq!(other.get_work_item(id, part.id.as_str()).await?, page);
	assert_eq!(other.get_ask(id, ask_id).await?, ask);
	assert_eq!(events().await?, before);

	// Without a precondition the same request still answers the decision.
	let next = person.assign_work_item(id, &part.id, &to, &random()).await?;
	assert_eq!((next.assignee, next.status), (to.assignee, Status::Queued));
	assert_eq!(person.get_ask(id, ask_id).await?.state, AskState::Answered);
	let second = office.worker(1);
	let held = second.claim_work_item(id, &part.id, &claim(None), &random()).await?;
	let mut passed = submission();
	passed.result.output = Some(serde_json::json!({"verdict":"pass"}));
	let done = second.submit_run(&Held::from(&held), &passed, &random()).await?;
	assert_eq!((done.revision, done.status), (Revision(6), Status::Completed));
	assert_eq!(done.result, Some(passed.result));
	assert_eq!(person.get_run(id, &run.run.id).await?.result, Some(failed.result));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn one_revision_allows_one_handoff_and_its_replay() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 3, 4).await?;
	let id = &office.workspace.id;
	let parent = office.assign(0).await?;
	let part = CreateWorkItem { parent_id: Some(parent.id), ..office.task(0) };
	let to = |n| Assign { assignee: office.task(n).assignee, note: String::new() };
	for race in [false, true, true, true] {
		let item = office.person.create_work_item(id, &part, &random()).await?;
		let send = async |n: usize, key: &str| {
			at_revision(&guild.replicas[n - 1].url, item.revision).assign_work_item(id, &item.id, &to(n), key).await
		};
		let (a, b) = (random(), random());
		let (first, second) =
			if race { tokio::join!(send(1, &a), send(2, &b)) } else { (send(1, &a).await, send(2, &b).await) };
		let (n, key, won, lost) = match (first, second) {
			(Ok(item), other) => (1, &a, item, other),
			(other, Ok(item)) if race => (2, &b, item, other),
			answers => panic!("no winner {answers:?}"),
		};
		assert_eq!((won.revision, &won.assignee), (Revision(2), &to(n).assignee));
		mismatch(lost, won.revision);
		let stored = office.person.get_work_item(id, item.id.as_str()).await?;
		assert_eq!((stored.revision, &stored.assignee), (won.revision, &won.assignee));
		assert_eq!(send(n, key).await?, won);
		let changed = office.person.assign_work_item(id, &item.id, &to(n), key).await;
		assert_eq!(changed.unwrap_err().code(), Some(ErrorCode::IdempotencyConflict));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revision_protects_the_plan_offer_and_pause() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 2, 4).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let blocker = office.assign(0).await?;
	let member = office.workspace.escalation_contact.clone();
	let task = CreateWorkItem { assignee: Some(Assignee::Member(member)), start: false, ..office.task(1) };
	let item = person.create_work_item(id, &task, &random()).await?;
	let w = &item.id;
	let old = at_revision(&guild.url, item.revision);
	let changed = UpdateWorkItem { title: Some("A new plan".into()), ..Default::default() };
	let plan = person.update_work_item(id, w, item.revision, &changed, &random()).await?;
	mismatch(old.start_work_item(id, w, &random()).await, plan.revision);
	let queued = at_revision(&guild.url, plan.revision).start_work_item(id, w, &random()).await?;
	let now = queued.revision;
	let read = async || person.get_work_item(id, w.as_str()).await;
	let page = read().await?;
	let agent = office.agents[1].id.as_str();
	let decline = Decline { reason: "Busy".into() };
	let close = Close { outcome: CloseAs::Canceled, reason: "Done elsewhere".into() };
	mismatch(old.shelve_work_item(id, w, &random()).await, now);
	mismatch(old.decline_work_item(id, w, &decline, &random()).await, now);
	mismatch(old.close_work_item(id, w, &close, &random()).await, now);
	mismatch(old.put_blocker(id, w, &blocker.id).await, now);
	mismatch(old.put_participant(id, w, agent).await, now);
	mismatch(old.claim_work_item(id, w, &claim(None), &random()).await, now);
	assert_eq!(read().await?, page);
	let added = person.put_blocker(id, w, &blocker.id).await?;
	mismatch(old.remove_blocker(id, w, &blocker.id).await, added.revision);
	person.remove_blocker(id, w, &blocker.id).await?;
	let joined = person.put_participant(id, w, agent).await?;
	let page = read().await?;
	mismatch(old.remove_participant(id, w, agent).await, joined.revision);
	assert_eq!(read().await?, page);

	let run = person.claim_work_item(id, w, &claim(None), &random()).await?;
	let until = WaitFor::Authorization { reason: "Need approval".into(), url: None };
	let pause = Pause { until, usage: None, continuation: None };
	let paused = person.pause_run(&Held::from(&run), &pause, &random()).await?;
	let page = read().await?;
	mismatch(old.resume_work_item(id, w, &Resume::default(), &random()).await, paused.revision);
	assert_eq!(read().await?, page);
	guild.clean().await
}
