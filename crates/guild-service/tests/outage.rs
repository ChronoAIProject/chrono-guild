//! MongoDB or NyxID is away for longer than a lease. Nobody loses work because of that.

mod support;

use std::{
	collections::BTreeSet,
	path::Path,
	time::{Duration, Instant},
};

use futures_util::future::join_all;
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
use support::{
	kms::{Kms, Mood},
	nyxid::NyxId,
	*,
};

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
	// The outage ends with the first of these, and the lease that it gives begins there.
	let first = Instant::now();
	// Some die at about the time at which they record it.
	for _ in 0..4 {
		guild.add().await?;
		tokio::time::sleep(Duration::from_millis(pick(60) as u64)).await;
		guild.replicas.last_mut().unwrap().kill().await;
	}
	guild.add().await?;
	guild.add().await?;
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
	tokio::time::sleep(Duration::from_secs(20).saturating_sub(first.elapsed())).await;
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
		extensions: Default::default(),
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
	let moved_to = office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?.unclaimed_until;
	assert!(moved_to > item.unclaimed_until && item.unclaimed_until.is_some(), "its time did not move");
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

/// Each replica has its own trouble on the way to NyxID, and its log says which. Nobody has to read more than one
/// line for it, however many calls fail.
#[tokio::test(flavor = "multi_thread")]
async fn the_log_says_once_why_nyxid_does_not_answer() -> Outcome {
	let nyxid = NyxId::start().await?;
	nyxid.silence(true);
	let [mute, rude] = [(); 2].map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
	// On macOS a socket that is only bound times out instead of refusing connections.
	let client = tokio::net::TcpStream::connect(mute.local_addr()?).await?;
	let address = client.local_addr()?;
	let bind = tokio::net::TcpSocket::new_v4()?.bind(address).unwrap_err();
	assert_eq!(bind.kind(), std::io::ErrorKind::AddrInUse);
	let connect = tokio::net::TcpStream::connect(address).await.unwrap_err();
	assert_eq!(connect.kind(), std::io::ErrorKind::ConnectionRefused);
	let [never, never_long] = [&mute, &rude].map(|one| format!("http://{}", one.local_addr().unwrap()));
	std::thread::spawn(move || rude.incoming().for_each(drop));
	let mut guild = Guild::serve(&nyxid).await?;
	guild.settings.push(("GUILD_LOG", "info".into()));
	let troubles = [
		(nyxid.url.clone(), "an answer of no use with the status 503 Service Unavailable"),
		("https://nobody.invalid".into(), "its name has no address"),
		(format!("http://{address}"), "no connection"),
		(nyxid.url.replace("http:", "https:"), "no secure connection"),
		(never_long, "the connection was lost"),
		(never, "too slow"),
	];
	for (url, _) in &troubles {
		guild.settings.push(("GUILD_NYXID_URL", url.clone()));
		guild.add().await?;
	}
	let token = nyxid.person("alice");
	let call = async |replica: &Replica| -> Outcome<u16> {
		let asked = reqwest::Client::new().get(format!("{}/v1/me", replica.url)).bearer_auth(&token);
		Ok(asked.send().await?.status().as_u16())
	};
	let said = |replica: &Replica, message: &str| -> Vec<Value> {
		let lines = replica.log.lock().unwrap().clone();
		let lines = lines.iter().map(|line| serde_json::from_str::<Value>(line).unwrap());
		lines.filter(|line| line["message"] == message).collect()
	};
	for _ in 0..2 {
		for answers in join_all(guild.replicas.iter().map(|replica| join_all((0..5).map(|_| call(replica))))).await {
			assert_eq!(answers.into_iter().collect::<Outcome<Vec<_>>>()?, [503; 5]);
		}
	}
	for (replica, (url, why)) in guild.replicas.iter().zip(&troubles) {
		for message in ["NyxID does not answer", "NyxID does not say who belongs to an organization"] {
			let lines = said(replica, message);
			assert!(lines.len() == 1 && lines[0]["why"] == *why, "{url}: {lines:?}");
			let words: BTreeSet<_> = lines[0].as_object().unwrap().keys().map(String::as_str).collect();
			assert_eq!(words, BTreeSet::from(["level", "message", "target", "timestamp", "why"]));
		}
	}

	// It is one line for each outage.
	let first = &guild.replicas[0];
	nyxid.silence(false);
	until("NyxID answers again", 10, async || Ok((!said(first, "NyxID answers again").is_empty()).then_some(())))
		.await?;
	assert_eq!(call(first).await?, 200);
	nyxid.silence(true);
	nyxid.tell(&first.url, "signing_keys.changed", json!({})).await?;
	assert_eq!([call(first).await?, call(first).await?], [503; 2]);
	assert_eq!(said(first, "NyxID does not answer").len(), 2);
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
	assert_eq!(guild.logged(r#""why":"NyxID refuses this server's own client""#), 2, "once on each replica");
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

/// The replicas that start from now on reach NyxID over this line.
async fn own_line(guild: &mut Guild, nyxid: &NyxId) -> Outcome<Line> {
	let port = nyxid.url.rsplit(':').next().and_then(|port| port.parse().ok()).ok_or("a port")?;
	let line = Line::to(port).await?;
	guild.settings.push(("GUILD_NYXID_URL", format!("http://127.0.0.1:{}", line.port)));
	Ok(line)
}

/// NyxID answers all the time, and most replicas do not reach it.
#[tokio::test(flavor = "multi_thread")]
async fn replicas_that_do_not_reach_nyxid_make_no_outage_for_the_others() -> Outcome {
	let nyxid = NyxId::start().await?;
	let (mut guild, _office, dead) = with_nyxid(&nyxid, 1).await?;
	let line = own_line(&mut guild, &nyxid).await?;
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

/// Each replica reaches NyxID over a line of its own.
async fn with_lines(nyxid: &NyxId, replicas: usize) -> Outcome<(Guild, Vec<Line>)> {
	let mut guild = Guild::serve(nyxid).await?;
	guild.settings.push(("GUILD_LOG", "warn,guild_service::http=info".into()));
	let mut lines = vec![];
	for _ in 0..replicas {
		lines.push(own_line(&mut guild, nyxid).await?);
		guild.add().await?;
	}
	Ok((guild, lines))
}

/// Somebody new calls this replica, so it has to ask NyxID.
async fn a_stranger_calls(replica: &Replica, nyxid: &NyxId) -> bool {
	client(&replica.url, &nyxid.person(&random())).get_me().await.is_ok()
}

/// What `/readyz` of each replica says: whether it takes calls, and whether nothing is wrong. Some replica always
/// takes calls.
async fn ready(guild: &Guild) -> Outcome<Vec<(bool, bool)>> {
	let mut all = vec![];
	for replica in &guild.replicas {
		let (status, body) = replica.readiness().await?;
		assert!(status == 200 || status == 503 && body.contains("another one does"), "{status} {body}");
		all.push((status == 200, body.contains(r#""ready""#)));
	}
	assert!(all.iter().any(|(takes_calls, _)| *takes_calls), "no replica takes calls");
	Ok(all)
}

const WELL: (bool, bool) = (true, true);
const DEGRADED: (bool, bool) = (true, false);
const OUT: (bool, bool) = (false, false);

async fn becomes(guild: &Guild, seconds: u64, wanted: &[(bool, bool)]) -> Outcome {
	let what = format!("{wanted:?}");
	until(&what, seconds, async || Ok((ready(guild).await? == wanted).then_some(()))).await
}

async fn stays(guild: &Guild, seconds: u64, wanted: &[(bool, bool)]) -> Outcome {
	let started = Instant::now();
	while started.elapsed() < Duration::from_secs(seconds) {
		assert_eq!(ready(guild).await?, wanted, "after {:?}", started.elapsed());
		tokio::time::sleep(Duration::from_millis(250)).await;
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_that_does_not_reach_nyxid_leaves_its_calls_to_the_others() -> Outcome {
	let nyxid = NyxId::start().await?;
	let (guild, lines) = with_lines(&nyxid, 3).await?;
	let alice = nyxid.person("alice");
	let delivery = Delivery::Push { url: "https://receiver.invalid/events".into(), max_batch: None };
	let callers = [alice.clone(), nyxid.access_for("runner", "svc")].map(|token| client(&guild.url, &token));
	let office = Office::open_as(callers, delivery, 1, 2).await?;
	let run = start(&office, 0).await?;
	let mut stream =
		client(&guild.replicas[0].url, &alice).stream_events(&office.workspace.id, &Default::default()).await?;
	let works = async {
		loop {
			beat(&office, 0, &run).await?;
			seconds(5).await;
		}
	};
	// An answer about the sign-in counts for less than half a minute. A replica that reaches NyxID renews it at once,
	// so the stream can stay open.
	let neighbor = client(&guild.replicas[1].url, &alice);
	let renews = async {
		loop {
			let _ = neighbor.get_workspace(&office.workspace.id).await;
			seconds(1).await;
		}
	};
	let checks = async {
		lines[0].hold(Stall::Everything);
		assert!(!a_stranger_calls(&guild.replicas[0], &nyxid).await);
		becomes(&guild, 2, &[DEGRADED, WELL, WELL]).await?;
		stays(&guild, 24, &[DEGRADED, WELL, WELL]).await?;
		becomes(&guild, 20, &[OUT, WELL, WELL]).await?;
		stays(&guild, 5, &[OUT, WELL, WELL]).await?;
		assert_eq!(guild.logged("so it takes no new calls"), 1);
		// Whoever keeps a connection to it hears to open another one.
		for (replica, closes) in guild.replicas.iter().zip([true, false, false]) {
			let answer = reqwest::get(format!("{}/healthz", replica.url)).await?;
			assert_eq!(answer.headers().get("connection").is_some_and(|value| value == "close"), closes);
		}
		// The stream there goes on.
		let new = office.assign(0).await?;
		while let Some(event) = next(&mut stream, 15).await? {
			if serde_json::to_string(&event)?.contains(new.id.as_str()) {
				lines[0].hold(Stall::Nothing);
				return becomes(&guild, 10, &[WELL; 3]).await;
			}
		}
		Err("the stream ended".into())
	};
	tokio::select! {
		ended = works => return ended,
		_ = renews => {}
		done = checks => done?,
	}
	let again = || guild.logged("this replica takes new calls again");
	until("the log says that it is over", 5, async || Ok((again() > 0).then_some(()))).await?;
	assert_eq!(again(), 1);
	assert_eq!(stored(&guild, &run).await?["run"]["state"], "active");
	assert_eq!(outages(&guild).await?["latest"], Value::Null);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_replicas_that_lose_nyxid_together_leave_their_calls_to_the_third() -> Outcome {
	let nyxid = NyxId::start().await?;
	let (guild, lines) = with_lines(&nyxid, 3).await?;
	lines[0].set(false);
	lines[1].set(false);
	let calls = [0, 1].map(|replica| a_stranger_calls(&guild.replicas[replica], &nyxid));
	assert!(!futures_util::future::join_all(calls).await.contains(&true));
	becomes(&guild, 45, &[OUT, OUT, WELL]).await?;
	stays(&guild, 5, &[OUT, OUT, WELL]).await?;

	// The last one loses it too. It keeps its calls, and the others come back.
	lines[2].set(false);
	assert!(!a_stranger_calls(&guild.replicas[2], &nyxid).await);
	let third = async || {
		let now = ready(&guild).await?;
		assert_eq!(now[2], DEGRADED);
		Ok((now[..2] == [DEGRADED; 2]).then_some(()))
	};
	until("the two are back", 20, third).await?;
	stays(&guild, 35, &[DEGRADED; 3]).await?;

	// The first answer makes one ready, and only now do the others give their calls away.
	lines[1].set(true);
	becomes(&guild, 10, &[OUT, WELL, OUT]).await?;
	lines[0].set(true);
	lines[2].set(true);
	becomes(&guild, 10, &[WELL; 3]).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_outage_of_nyxid_takes_no_replica_out() -> Outcome {
	let nyxid = NyxId::start().await?;
	let lose_it = async |replicas: usize| {
		let (guild, lines) = with_lines(&nyxid, replicas).await?;
		lines.iter().for_each(|line| line.set(false));
		let calls = guild.replicas.iter().map(|replica| a_stranger_calls(replica, &nyxid));
		assert!(!futures_util::future::join_all(calls).await.contains(&true));
		becomes(&guild, 5, &vec![DEGRADED; replicas]).await?;
		stays(&guild, 45, &vec![DEGRADED; replicas]).await?;
		lines.iter().for_each(|line| line.set(true));
		until("all are ready", 10, async || {
			Ok(ready(&guild).await?.iter().all(|replica| *replica == WELL).then_some(()))
		})
		.await?;
		guild.clean().await
	};
	futures_util::try_join!(lose_it(1), lose_it(3)).map(drop)
}

/// Nobody calls them, so only the replicas themselves can find out.
#[tokio::test(flavor = "multi_thread")]
async fn replicas_that_start_without_nyxid_say_so_and_take_calls() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	let line = own_line(&mut guild, &nyxid).await?;
	line.set(false);
	for secret in ["guild-secret", "wrong"] {
		guild.settings.push(("GUILD_NYXID_CLIENT_SECRET", secret.into()));
		let replica = guild.launch().await?;
		until("it waits", 10, async || Ok(waits_for_nyxid(&replica).await?.then_some(()))).await?;
		guild.join(replica);
	}
	let say = async |seconds: u64, wanted: [(u16, &str); 2]| {
		until(&format!("they say {wanted:?}"), seconds, async || {
			let said = [guild.replicas[0].readiness().await?, guild.replicas[1].readiness().await?];
			let is_wanted =
				|((status, body), (code, word)): (&(u16, String), (u16, &str))| *status == code && body.contains(word);
			Ok(said.iter().zip(wanted).all(is_wanted).then_some(()))
		})
		.await
	};
	say(25, [(200, "degraded"); 2]).await?;
	assert_eq!(guild.logged(r#""NyxID does not answer""#), 2);
	// Only now can NyxID say that it does not know the client of the second one.
	line.set(true);
	say(15, [(200, "\"ready\""), (503, "NyxID refuses")]).await?;
	guild.clean().await
}

/// Whether it is only NyxID that this replica still waits for. It may load its data keys first.
async fn waits_for_nyxid(replica: &Replica) -> Outcome<bool> {
	let (status, body) = replica.readiness().await?;
	assert_eq!(status, 503, "{body}");
	Ok(body.contains("has not answered this replica yet"))
}

/// Whoever updates Guild takes an old replica away only when a new one is ready.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_replica_that_does_not_reach_nyxid_replaces_no_other() -> Outcome {
	let nyxid = NyxId::start().await?;
	let new_after = async |trouble: fn(&Line)| -> Outcome<(Guild, Line, Replica)> {
		let (mut guild, _) = with_lines(&nyxid, 1).await?;
		let line = own_line(&mut guild, &nyxid).await?;
		trouble(&line);
		let new = guild.launch().await?;
		until("it waits", 10, async || Ok(waits_for_nyxid(&new).await?.then_some(()))).await?;
		let started = Instant::now();
		// Longer than a cut off replica keeps its calls.
		while started.elapsed() < Duration::from_secs(40) {
			assert!(waits_for_nyxid(&new).await?);
			assert_eq!(ready(&guild).await?, [WELL], "after {:?}", started.elapsed());
			tokio::time::sleep(Duration::from_millis(250)).await;
		}
		assert_eq!(outages(&guild).await?["latest"], Value::Null);
		Ok((guild, line, new))
	};
	let takes_calls = async |new: &Replica, seconds: u64, how: &str| {
		until(how, seconds, async || {
			let (status, body) = new.readiness().await?;
			Ok((status == 200 && body.contains(how)).then_some(()))
		})
		.await
	};
	let answered = async {
		let (mut guild, line, new) = new_after(|line| line.set(false)).await?;
		line.set(true);
		takes_calls(&new, 15, "ready").await?;
		guild.join(new);
		becomes(&guild, 5, &[WELL; 2]).await?;
		guild.clean().await
	};
	// The old one goes away all the same. A replica without NyxID is better than none.
	let alone = async {
		let (mut guild, _line, new) = new_after(|line| line.hold(Stall::Everything)).await?;
		guild.replicas.remove(0).kill().await;
		takes_calls(&new, 20, "degraded").await?;
		guild.join(new);
		guild.clean().await
	};
	futures_util::try_join!(answered, alone).map(drop)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_without_valkey_keeps_its_calls() -> Outcome {
	let (nyxid, valkey) = (NyxId::start().await?, Line::to(valkey_port()).await?);
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	let line = own_line(&mut guild, &nyxid).await?;
	guild.settings.push(("GUILD_VALKEY_URL", format!("rediss://localhost:{}", valkey.port)));
	guild.add().await?;
	line.set(false);
	assert!(!a_stranger_calls(&guild.replicas[1], &nyxid).await);
	becomes(&guild, 45, &[WELL, OUT]).await?;
	// One late answer does not bring it back.
	valkey.hold(Stall::Everything);
	let flows_again = async {
		tokio::time::sleep(Duration::from_millis(130)).await;
		valkey.hold(Stall::Nothing);
	};
	assert_eq!(tokio::join!(ready(&guild), flows_again).0?, [WELL, OUT]);
	valkey.set(false);
	becomes(&guild, 10, &[WELL, DEGRADED]).await?;
	stays(&guild, 5, &[WELL, DEGRADED]).await?;
	valkey.set(true);
	becomes(&guild, 20, &[WELL, OUT]).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_leaves_calls_to_a_replica_that_takes_none() -> Outcome {
	let (nyxid, kms) = (NyxId::start().await?, Kms::start().await?);
	let mut guild = Guild::serve(&nyxid).await?;
	guild.settings.extend(kms.settings("one"));
	guild.settings.push(("GUILD_MASTER_KEYS", String::new()));
	guild.settings.push(("GUILD_STOP_DELAY_SECONDS", "8".into()));
	let line = own_line(&mut guild, &nyxid).await?;
	guild.add().await?;
	// The second one reaches NyxID, and has no keys yet.
	guild.settings.push(("GUILD_NYXID_URL", nyxid.url.clone()));
	kms.mood(Mood::Away);
	let waiting = guild.launch().await?;
	line.set(false);
	assert!(!a_stranger_calls(&guild.replicas[0], &nyxid).await);
	becomes(&guild, 5, &[DEGRADED]).await?;
	stays(&guild, 45, &[DEGRADED]).await?;
	assert_eq!(waiting.readiness().await?.0, 503);
	kms.mood(Mood::Well);
	until("it is ready", 20, async || Ok((waiting.readiness().await?.0 == 200).then_some(()))).await?;
	guild.join(waiting);
	becomes(&guild, 10, &[OUT, WELL]).await?;

	// It stops, and still takes requests for 8 seconds.
	let answered = async || Outcome::Ok(outages(&guild).await?["nyxid_ms"].take());
	guild.replicas[1].stop().await?;
	seconds(3).await;
	let last = answered().await?;
	seconds(4).await;
	assert_eq!(answered().await?, last, "a replica that stops still speaks for the others");
	until("the first one is back", 15, async || Ok((guild.replicas[0].readiness().await?.0 == 200).then_some(())))
		.await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_moves_to_a_replica_that_can_check_its_reader() -> Outcome {
	let nyxid = NyxId::start().await?;
	let one = async |all: bool| {
		let (guild, lines) = with_lines(&nyxid, 2).await?;
		let token = nyxid.access_for("runner", "svc");
		let callers = [client(&guild.url, &nyxid.person("alice")), client(&guild.url, &token)];
		let office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
		let mut stream = client(&guild.replicas[0].url, &token).stream_runtime_events(&office.runtime_id).await?;
		lines[0].set(false);
		assert!(!a_stranger_calls(&guild.replicas[0], &nyxid).await);
		if all {
			// Another replica could do no more for it.
			lines[1].set(false);
			assert!(!a_stranger_calls(&guild.replicas[1], &nyxid).await);
			seconds(65).await;
			lines.iter().for_each(|line| line.set(true));
		} else {
			while next(&mut stream, 75).await?.is_some() {}
			assert_eq!(ready(&guild).await?, [OUT, WELL]);
			stream = until("a stream opens elsewhere", 10, async || {
				Ok(office.runtime.stream_runtime_events(&office.runtime_id).await.ok())
			})
			.await?;
		}
		let item = until("work is assigned", 10, async || Ok(office.assign(0).await.ok())).await?;
		while let Some(event) = next(&mut stream, 15).await? {
			if serde_json::to_string(&event)?.contains(item.id.as_str()) {
				return guild.clean().await;
			}
		}
		Err("the stream ended".into())
	};
	futures_util::try_join!(one(false), one(true)).map(drop)
}
