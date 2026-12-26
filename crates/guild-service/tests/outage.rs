//! MongoDB or NyxID is away for longer than a lease. Nobody loses work because of that.

mod support;

use std::{
	path::Path,
	time::{Duration, Instant},
};

use guild_client::{
	Held,
	contract::{
		ask::CreateAsk,
		common::{Limits, Party},
		error::ErrorCode,
		inbox::{InboxQuery, InboxReason},
		lifecycle::Status,
		runtime::Delivery,
		work::*,
	},
};
use serde_json::{Value, json};
use support::{nyxid::NyxId, *};

const LEASE: u32 = 30;

/// Two replicas that reach MongoDB over one line.
async fn behind_a_line() -> Outcome<(Guild, Line)> {
	let line = Line::to(mongodb_port()).await?;
	let mut guild = Guild::start(0).await?;
	guild.settings = vec![("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port))];
	guild.add().await?;
	guild.add().await?;
	guild.settings.clear();
	Ok((guild, line))
}

async fn start(office: &Office, agent: usize) -> Outcome<Held> {
	let item = office.assign(agent).await?;
	let (worker, wanted, key) = (office.worker(agent), claim(Some(LEASE)), random());
	let run = worker.claim_work_item(&office.workspace.id, &item.id, &wanted, &key).await?;
	Ok(Held::from(&run))
}

/// Tries like a worker does, until Guild answers.
async fn beat(office: &Office, agent: usize, run: &Held) -> Outcome<Run> {
	let worker = office.worker(agent);
	until("a heartbeat succeeds", 25, async || match worker.heartbeat_run(run, &Heartbeat::default()).await {
		Ok(run) => Ok(Some(run)),
		Err(error) if error.repeat().is_some() => Ok(None),
		Err(error) => Err(error.into()),
	})
	.await
}

async fn stored(guild: &Guild, run: &Held) -> Outcome<Value> {
	let found = guild.all("runs").await?.into_iter().find(|doc| doc["run"]["id"] == run.run_id.as_str());
	Ok(found.ok_or("the run is stored")?)
}

async fn outages(guild: &Guild) -> Outcome<Value> {
	Ok(guild.all("outages").await?.swap_remove(0)["outages"].take())
}

async fn seconds(seconds: u64) {
	tokio::time::sleep(Duration::from_secs(seconds)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_mongodb_costs_no_live_worker_its_run() -> Outcome {
	let (guild, line) = behind_a_line().await?;
	let office = Office::open(&guild, &Receiver::start().await?, 2, 1).await?;
	let (live, dead) = (start(&office, 0).await?, start(&office, 1).await?);
	assert!(outages(&guild).await?["latest"].is_null(), "a new database began with an outage");
	line.hold(Stall::Everything);
	seconds(u64::from(LEASE) + 5).await;
	line.hold(Stall::Nothing);
	let back = Instant::now();
	assert_eq!(beat(&office, 0, &live).await?.state, RunState::Active);
	let marked = async || Ok(stored(&guild, &dead).await?["extra_lease_for"].as_str().map(str::to_owned));
	let first = until("the dead worker's run got one more lease", 15, marked).await?;
	assert_eq!(outages(&guild).await?["latest"]["id"], first.as_str());
	assert_eq!(guild.logged("an outage was recorded"), 1, "both replicas recorded it");

	// Another outage gives the dead worker nothing more.
	tokio::time::sleep(Duration::from_secs(14).saturating_sub(back.elapsed())).await;
	line.hold(Stall::Everything);
	seconds(12).await;
	line.hold(Stall::Nothing);
	let again = Instant::now();
	assert_eq!(beat(&office, 0, &live).await?.state, RunState::Active);
	assert_ne!(outages(&guild).await?["latest"]["id"], first.as_str());
	until("the dead worker's run ends", 20, async || {
		Ok((stored(&guild, &dead).await?["run"]["state"] == "expired").then_some(()))
	})
	.await?;
	assert!(back.elapsed() >= Duration::from_secs(u64::from(LEASE) - 1), "it ended {:?} after", back.elapsed());
	assert!(again.elapsed() < Duration::from_secs(u64::from(LEASE) - 5), "the second outage gave it a lease");
	assert_eq!(stored(&guild, &live).await?["run"]["state"], "active");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outage_is_recorded_when_every_replica_was_replaced() -> Outcome {
	let mut guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 2, 1).await?;
	let (live, dead) = (start(&office, 0).await?, start(&office, 1).await?);
	let away = Instant::now();
	for replica in &mut guild.replicas {
		replica.kill().await;
	}
	seconds(u64::from(LEASE) + 5).await;
	// Some die at about the time at which they record it.
	for _ in 0..4 {
		guild.add().await?;
		tokio::time::sleep(Duration::from_millis(pick(60) as u64)).await;
		guild.replicas.last_mut().unwrap().kill().await;
	}
	guild.add().await?;
	guild.add().await?;
	let back = Instant::now();
	assert_eq!(beat(&office, 0, &live).await?.state, RunState::Active);
	// It is recorded when no promise of a dead replica counts any more, and no run ends before that. A
	// heartbeat does not wait for it.
	let recorded = async || Ok(Some(outages(&guild).await?).filter(|record| !record["latest"].is_null()));
	let record = until("the outage is recorded", 20, recorded).await?;
	// The last sign of life can be 2 seconds older than the end of the replicas.
	let longest = away.elapsed().as_millis() as i64 + 3_000;
	let length = record["latest"]["to_ms"].as_i64().unwrap() - record["latest"]["from_ms"].as_i64().unwrap();
	assert!((33_000..longest).contains(&length), "{record}");
	assert_eq!(record["earlier_ms"], 0, "one outage was recorded as two: {record}");
	tokio::time::sleep(Duration::from_secs(20).saturating_sub(back.elapsed())).await;
	assert_eq!(stored(&guild, &dead).await?["run"]["state"], "active");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn offers_and_asks_wait_longer_by_the_length_of_the_outage() -> Outcome {
	let (guild, line) = behind_a_line().await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 1).await?;
	let contact = office.other_contact().await?;
	let limits = Limits { max_unclaimed_seconds: Some(60), ..Default::default() };
	let task = CreateWorkItem { limits, ..office.task(0) };
	let item = office.person.create_work_item(&office.workspace.id, &task, &random()).await?;
	let loose = CreateWorkItem { assignee: None, ..task };
	office.person.create_work_item(&office.workspace.id, &loose, &random()).await?;
	let told = async || {
		let entries = office.person.list_inbox(&InboxQuery::default()).await?.items;
		Outcome::Ok(entries.iter().any(|entry| entry.reason == InboxReason::Unrouted))
	};
	let wanted = CreateAsk {
		to: Party::Agent(office.agents[0].id.clone()),
		text: "Why?".into(),
		choices: vec![],
		escalate_after_seconds: Some(60),
	};
	let other = office.assign(0).await?;
	let ask = office.person.create_ask(&office.workspace.id, &other.id, &wanted, &random()).await?;
	let offered = Instant::now();
	line.hold(Stall::Everything);
	seconds(20).await;
	line.hold(Stall::Nothing);
	let status =
		async || Outcome::Ok(office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?.status);
	seconds(1).await;
	until("the replicas answer", 20, async || Ok(status().await.ok())).await?;
	tokio::time::sleep(Duration::from_secs(74).saturating_sub(offered.elapsed())).await;
	assert_eq!(status().await?, Status::Queued);
	assert!(!told().await?, "the outage counted");
	let read = async || office.person.get_ask(&office.workspace.id, &ask.id).await;
	let moved = read().await?;
	assert_eq!((&moved.to, moved.revision), (&ask.to, ask.revision));
	assert!(moved.escalates_at > ask.escalates_at, "its time did not move");
	until("a person is asked", 20, async || Ok((status().await? == Status::Waiting).then_some(()))).await?;
	until("the originator is told", 20, async || Ok(told().await?.then_some(()))).await?;
	until("the ask moves on", 20, async || Ok((read().await?.to == contact).then_some(()))).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_nyxid_costs_no_live_worker_its_run() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	guild.add().await?;
	// Nothing answers there, and this test needs no events.
	let delivery = Delivery::Push { url: "https://receiver.invalid/events".into(), max_batch: None };
	let callers = [nyxid.person("alice"), nyxid.access_for("runner", "svc")].map(|token| client(&guild.url, &token));
	let office = Office::open_as(callers, delivery, 2, 1).await?;
	let (live, dead) = (start(&office, 0).await?, start(&office, 1).await?);
	nyxid.silence(true);
	let silent = Instant::now();
	let mut last = Instant::now();
	// Guild remembers the sign-in for a while, so the first heartbeats still succeed.
	while last.elapsed() < Duration::from_secs(u64::from(LEASE) + 5) {
		assert!(silent.elapsed() < Duration::from_secs(90), "heartbeats still succeed");
		match office.worker(0).heartbeat_run(&live, &Heartbeat::default()).await {
			Ok(_) => last = Instant::now(),
			Err(error) => assert!(error.repeat().is_some(), "{error}"),
		}
		seconds(2).await;
	}
	assert!(outages(&guild).await?["latest"]["to_ms"].is_null());
	assert_eq!(stored(&guild, &live).await?["run"]["state"], "active");
	nyxid.silence(false);
	// Nobody calls, and the outage still ends.
	until("the outage ends", 5, async || Ok(outages(&guild).await?["latest"]["to_ms"].as_i64())).await?;
	assert_eq!(beat(&office, 0, &live).await?.state, RunState::Active);
	// Its lease ran out before anybody could know that NyxID was away.
	println!("the run without heartbeats: {}", stored(&guild, &dead).await?["run"]["state"]);
	guild.clean().await
}

/// What an operator runs before the first production use. Here a file tells the line to MongoDB when to stop.
#[tokio::test(flavor = "multi_thread")]
async fn the_check_for_operators_shows_that_work_goes_on() -> Outcome {
	let (guild, line) = behind_a_line().await?;
	let away = std::env::temp_dir().join(format!("guild-away-{}", random()));
	let guild_program = guild.program.as_deref().unwrap_or(env!("CARGO_BIN_EXE_guild"));
	let programs = Path::new(guild_program).parent().unwrap();
	if !programs.join("guild-runner").exists() {
		return Err("build the workspace first, because this test needs `guild-runner`".into());
	}
	let mut check = tokio::process::Command::new("python3");
	check.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/check_deployment.py")).arg("outage");
	check.args(["--url", &guild.url]);
	check.arg("--disconnect").arg(format!("touch {}", away.display()));
	check.arg("--reconnect").arg(format!("rm {}", away.display()));
	check.env("GUILD_PROGRAMS", programs).env("GUILD_CHECK_PERSON_TOKEN", "dev-person-ann").kill_on_drop(true);
	let ended = check.output();
	tokio::pin!(ended);
	let ended = loop {
		tokio::select! {
			ended = &mut ended => break ended?,
			() = tokio::time::sleep(Duration::from_millis(100)) => {
				line.hold(if away.exists() { Stall::Everything } else { Stall::Nothing });
			}
		}
	};
	let said = String::from_utf8_lossy(&ended.stdout).into_owned() + &String::from_utf8_lossy(&ended.stderr);
	println!("{said}");
	assert!(ended.status.success(), "the check failed");
	assert!(guild.logged("an outage was recorded") == 1, "both replicas recorded it");
	guild.clean().await
}

/// One worker with a run, and two replicas that asked NyxID about their client more than 5 seconds ago.
async fn with_nyxid(nyxid: &NyxId, replicas: usize) -> Outcome<(Guild, Office, Held)> {
	let mut guild = Guild::serve(nyxid).await?;
	for _ in 0..replicas {
		guild.add().await?;
	}
	let delivery = Delivery::Push { url: "https://receiver.invalid/events".into(), max_batch: None };
	let callers = [nyxid.person("alice"), nyxid.access_for("runner", "svc")].map(|token| client(&guild.url, &token));
	let office = Office::open_as(callers, delivery, 1, 1).await?;
	seconds(6).await;
	let run = start(&office, 0).await?;
	Ok((guild, office, run))
}

async fn a_client_that_nyxid_no_longer_knows(names_it: bool) -> Outcome {
	let nyxid = NyxId::start().await?;
	nyxid.names_clients(names_it);
	let (guild, office, live) = with_nyxid(&nyxid, 2).await?;
	nyxid.expect_secret("a-newer-secret");
	// Guild forgets the sign-ins that it remembers.
	nyxid.tell(&guild.url, "signing_keys.changed", json!({})).await?;
	let changed = Instant::now();
	while changed.elapsed() < Duration::from_secs(u64::from(LEASE) + 10) {
		if changed.elapsed() > Duration::from_secs(20) {
			// The question about the client itself gets no answer now. That is no sign that it counts again.
			nyxid.silence_organizations(true);
		}
		let Err(error) = office.worker(0).heartbeat_run(&live, &Heartbeat::default()).await else {
			return Err("a heartbeat succeeded".into());
		};
		assert_eq!(error.code(), Some(ErrorCode::IdentityUnavailable), "{error}");
		assert!(error.repeat().is_some(), "{error}");
		seconds(1).await;
	}
	assert_eq!(stored(&guild, &live).await?["run"]["state"], "active");
	assert!(outages(&guild).await?["latest"]["to_ms"].is_null(), "the outage is over");
	for replica in &guild.replicas {
		let (status, body) = replica.readiness().await?;
		assert!(status == 200 && body.contains("degraded"), "{status} {body}");
		let metrics = reqwest::get(&replica.metrics).await?.text().await?;
		let silent = metrics.lines().find_map(|l| l.strip_prefix(r#"guild_identity_checks_total{result="silent"} "#));
		assert!(silent.is_some_and(|count| count != "0"), "{metrics}");
	}
	assert_eq!(guild.logged("Check GUILD_NYXID_CLIENT_ID and GUILD_NYXID_CLIENT_SECRET"), 2, "once on each replica");
	nyxid.silence_organizations(false);
	nyxid.expect_secret("guild-secret");
	assert_eq!(beat(&office, 0, &live).await?.state, RunState::Active);
	until("the outage ends", 10, async || Ok(outages(&guild).await?["latest"]["to_ms"].as_i64())).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_secret_that_nyxid_replaced_costs_no_run() -> Outcome {
	a_client_that_nyxid_no_longer_knows(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_client_secret_costs_no_run_with_a_nyxid_that_says_so() -> Outcome {
	a_client_that_nyxid_no_longer_knows(true).await
}

#[tokio::test(flavor = "multi_thread")]
async fn replicas_with_a_wrong_client_secret_end_no_run() -> Outcome {
	let nyxid = NyxId::start().await?;
	let (mut guild, office, live) = with_nyxid(&nyxid, 1).await?;
	nyxid.expect_secret("a-newer-secret");
	guild.replicas[0].kill().await;
	let new = [guild.launch().await?, guild.launch().await?];
	seconds(u64::from(LEASE) + 10).await;
	assert_eq!(stored(&guild, &live).await?["run"]["state"], "active");
	nyxid.expect_secret("guild-secret");
	for replica in new {
		until("the replica is ready", 20, async || Ok((replica.readiness().await?.0 == 200).then_some(()))).await?;
		guild.join(replica);
	}
	assert_eq!(beat(&office, 0, &live).await?.state, RunState::Active);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_replica_with_a_wrong_client_secret_holds_up_no_other() -> Outcome {
	let nyxid = NyxId::start().await?;
	let (mut guild, _office, dead) = with_nyxid(&nyxid, 1).await?;
	guild.settings.push(("GUILD_NYXID_CLIENT_SECRET", "wrong".into()));
	let new = guild.launch().await?;
	until("the run ends", u64::from(LEASE) + 15, async || {
		Ok((stored(&guild, &dead).await?["run"]["state"] == "expired").then_some(()))
	})
	.await?;
	assert!(outages(&guild).await?["latest"].is_null(), "an outage was recorded");
	assert_eq!(new.readiness().await?.0, 503);
	guild.clean().await
}

/// NyxID answers all the time, and most replicas do not reach it.
#[tokio::test(flavor = "multi_thread")]
async fn replicas_that_do_not_reach_nyxid_make_no_outage_for_the_others() -> Outcome {
	let nyxid = NyxId::start().await?;
	let port = nyxid.url.rsplit(':').next().and_then(|port| port.parse().ok()).ok_or("a port")?;
	let line = Line::to(port).await?;
	let (mut guild, _office, dead) = with_nyxid(&nyxid, 1).await?;
	guild.settings.push(("GUILD_NYXID_URL", format!("http://127.0.0.1:{}", line.port)));
	let cut_off = [guild.launch().await?, guild.launch().await?, guild.launch().await?];
	line.hold(Stall::Everything);
	for replica in &cut_off {
		let asked = client(&replica.url, &nyxid.person("someone")).get_me().await;
		assert_eq!(asked.err().and_then(|error| error.code()), Some(ErrorCode::IdentityUnavailable));
	}
	let recorded = async || Ok::<_, Box<dyn std::error::Error + Send + Sync>>(outages(&guild).await?["latest"].take());
	// Nobody calls the replica that reaches NyxID, and then somebody does.
	for person in 0..80 {
		assert_eq!(recorded().await?, Value::Null, "after {person} times 250 ms");
		if person >= 60 {
			client(&guild.url, &nyxid.person(&format!("person-{person}"))).get_me().await?;
		}
		tokio::time::sleep(Duration::from_millis(250)).await;
	}
	until("the run ends", u64::from(LEASE) + 15, async || {
		Ok((stored(&guild, &dead).await?["run"]["state"] == "expired").then_some(()))
	})
	.await?;
	assert_eq!(recorded().await?, Value::Null);
	guild.clean().await
}
