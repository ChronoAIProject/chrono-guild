//! Replicas are replaced one at a time while work goes on, also with those of another version.

mod support;

use std::{
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::{Duration, Instant},
};

use guild_client::{
	Held,
	contract::{
		error::ErrorCode,
		org::{CreateWorkspace, Owner},
		usage::{WorkStatsBy, WorkStatsQuery},
		work::*,
	},
};
use support::*;
use tokio::{
	io::{AsyncReadExt, AsyncWriteExt},
	task::JoinSet,
};

/// How long a platform waits after it asked a replica to stop.
const GRACE: Duration = Duration::from_secs(20);

/// How long a replica keeps its streams open after the signal.
fn stops_after(seconds: u32) -> Vec<(&'static str, String)> {
	vec![("GUILD_STOP_DELAY_SECONDS", seconds.to_string())]
}

/// Work that comes and gets done until someone says stop. No call may fail, and nobody tries one again.
struct Work {
	stop: Arc<AtomicBool>,
	workers: JoinSet<Outcome<u64>>,
}

impl Work {
	fn start(office: &Arc<Office>) -> Self {
		let (stop, mut workers) = (Arc::new(AtomicBool::new(false)), JoinSet::new());
		for _ in 0..8 {
			let (office, stop) = (office.clone(), stop.clone());
			workers.spawn(async move {
				let (id, mut done) = (&office.workspace.id, 0);
				while !stop.load(Ordering::Relaxed) {
					let item = office.assign(0).await?;
					let worker = office.worker(0);
					let run = Held::from(&worker.claim_work_item(id, &item.id, &claim(None), &random()).await?);
					for part in ["reading", "writing"] {
						tokio::time::sleep(Duration::from_millis(50)).await;
						let beat = Heartbeat { progress: Some(part.into()), ..Default::default() };
						worker.heartbeat_run(&run, &beat).await?;
					}
					let result = Submission { summary: "Done".into(), output: None };
					let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
					worker.submit_run(&run, &submit, &random()).await?;
					done += 1;
				}
				Ok(done)
			});
		}
		// These call so often that a connection closes under one of them if anything closes too early.
		for _ in 0..8 {
			let (stop, office) = (stop.clone(), office.clone());
			workers.spawn(async move {
				while !stop.load(Ordering::Relaxed) {
					office.person.get_workspace(&office.workspace.id).await?;
					tokio::time::sleep(Duration::from_millis(3)).await;
				}
				Ok(0)
			});
		}
		Self { stop, workers }
	}

	async fn end(self) -> Outcome<u64> {
		self.stop.store(true, Ordering::Relaxed);
		Ok(self.workers.join_all().await.into_iter().collect::<Outcome<Vec<_>>>()?.iter().sum())
	}
}

/// Asks the oldest replica to stop, and waits until it has.
async fn retire(guild: &mut Guild) -> Outcome<Duration> {
	let mut replica = guild.replicas.remove(0);
	let asked = Instant::now();
	replica.stop().await?;
	until("it has stopped", 40, async || Ok(replica.ended().then_some(()))).await?;
	Ok(asked.elapsed())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rolling_update_fails_no_request() -> Outcome {
	let mut guild = Guild::with(2, stops_after(5)).await?;
	let office = Arc::new(Office::open(&guild, &Receiver::start().await?, 1, 50).await?);
	allow_more(&guild, &office).await?;
	let work = Work::start(&office);
	for _ in 0..4 {
		tokio::time::sleep(Duration::from_secs(1)).await;
		guild.add().await?;
		let took = retire(&mut guild).await?;
		assert!(took < GRACE, "it took {took:?} to stop");
	}
	let done = work.end().await?;
	assert!(done > 20, "only {done} were done");
	settled(&guild, &office).await?;
	assert_eq!(guild.all("runs").await?.len() as u64, done, "some work was done again");
	check_records(&guild).await?;
	guild.clean().await
}

/// A caller with a connection of its own, as a load balancer keeps many.
struct Kept(tokio::net::TcpStream);

impl Kept {
	async fn open(address: &str) -> Outcome<Self> {
		Ok(Self(tokio::net::TcpStream::connect(address).await?))
	}

	async fn ask(&mut self, path: &str) -> Outcome<String> {
		let request = format!("GET {path} HTTP/1.1\r\nHost: guild\r\nAuthorization: Bearer dev-person-alice\r\n\r\n");
		self.0.write_all(request.as_bytes()).await?;
		self.answer().await
	}

	async fn create_workspace(&mut self) -> Outcome<String> {
		let body = r#"{"owner":{"type":"person","id":"owner"},"name":"Test","key_prefix":"WS"}"#;
		let request = format!(
			"POST /v1/workspaces HTTP/1.1\r\nHost: guild\r\nAuthorization: Bearer dev-person-owner\r\n\
			Idempotency-Key: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
			random(),
			body.len()
		);
		self.0.write_all(request.as_bytes()).await?;
		self.answer().await
	}

	/// The head of the answer. The body can arrive later, and is read too, so that the next answer starts clean.
	async fn answer(&mut self) -> Outcome<String> {
		let mut answer = Vec::new();
		let (mut head, mut whole) = (String::new(), None);
		while whole.is_none_or(|whole| answer.len() < whole) {
			if self.0.read_buf(&mut answer).await? == 0 {
				return Err("the connection ended without an answer".into());
			}
			if let Some(end) = answer.windows(4).position(|part| part == b"\r\n\r\n").filter(|_| whole.is_none()) {
				head = String::from_utf8_lossy(&answer[..end]).to_ascii_lowercase();
				let length = head.lines().find_map(|line| line.strip_prefix("content-length: "));
				whole = Some(end + 4 + length.map_or(Ok(0), str::parse::<usize>)?);
			}
		}
		Ok(head)
	}
}

/// A load balancer still sends requests for a moment, also over connections that were idle at the signal.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_serves_for_a_while_after_the_signal() -> Outcome {
	let mut guild = Guild::with(1, stops_after(8)).await?;
	let address = guild.replicas[0].url.strip_prefix("http://").unwrap().to_owned();
	let mut idle = vec![];
	for _ in 0..60 {
		let mut line = Kept::open(&address).await?;
		let answer = line.ask("/v1/me").await?;
		assert!(answer.starts_with("http/1.1 200") && !answer.contains("connection: close"), "{answer}");
		idle.push(line);
	}
	let asked = Instant::now();
	guild.replicas[0].stop().await?;
	tokio::time::sleep(Duration::from_millis(500)).await;
	let ready = Kept::open(&address).await?.ask("/readyz").await?;
	assert!(ready.starts_with("http/1.1 503"), "{ready}");
	let (mut pairs, mut idle_lost, mut new_lost) = (0, 0, 0);
	for mut line in idle {
		if asked.elapsed() > Duration::from_secs(6) {
			break;
		}
		pairs += 1;
		match line.ask("/v1/me").await {
			Ok(answer) => {
				assert!(answer.starts_with("http/1.1 200") && answer.contains("connection: close"), "{answer}");
			}
			Err(_) => idle_lost += 1,
		}
		let answer = async { Kept::open(&address).await?.ask("/v1/me").await }.await;
		new_lost += u32::from(!answer.is_ok_and(|answer| answer.starts_with("http/1.1 200")));
		tokio::time::sleep(Duration::from_millis(20)).await;
	}
	assert!(pairs >= 10, "only {pairs} pairs of requests were sent in time");
	assert_eq!((idle_lost, new_lost), (0, 0), "lost over idle and over new connections, of {pairs} each");
	until("it has stopped", 20, async || Ok(guild.replicas[0].ended().then_some(()))).await?;
	assert!(asked.elapsed() < GRACE, "it took {:?} to stop", asked.elapsed());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mock_without_a_stop_delay_closes_promptly() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let took = retire(&mut guild).await?;
	assert!(took < Duration::from_secs(5), "it took {took:?} to stop");
	guild.clean().await
}

async fn refused(guild: &Guild, answer: &str) -> Outcome {
	assert!(answer.starts_with("http/1.1 503") && answer.contains("retry-after:"), "{answer}");
	assert!(answer.contains("connection: close"), "{answer}");
	let id = answer.lines().find_map(|line| line.strip_prefix("x-request-id: ")).ok_or("no request id")?;
	until("the refusal is logged", 3, async || Ok((guild.logged(id) == 1).then_some(()))).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_refuses_and_logs_a_post_too_late_to_commit() -> Outcome {
	let mut settings = stops_after(1);
	settings.push(("GUILD_LOG", "info".into()));
	let guild = Guild::with(1, settings).await?;
	let address = guild.replicas[0].url.strip_prefix("http://").unwrap();
	let mut line = Kept::open(address).await?;
	guild.replicas[0].stop().await?;
	tokio::time::sleep(Duration::from_secs(11)).await;
	refused(&guild, &line.create_workspace().await?).await?;
	assert!(guild.all("workspaces").await?.is_empty());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_finishes_a_commit_in_the_time_it_keeps_for_answers() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let mut settings = stops_after(1);
	settings.push(("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port)));
	let guild = Guild::with(1, settings).await?;
	let address = guild.replicas[0].url.strip_prefix("http://").unwrap();
	let mut caller = Kept::open(address).await?;
	guild.replicas[0].stop().await?;
	let stopped = tokio::time::Instant::now();
	tokio::time::sleep_until(stopped + Duration::from_secs(7)).await;
	line.hold(Stall::Commits);
	let answer = tokio::spawn(async move { caller.create_workspace().await });
	until("the transaction writes", 3, async || {
		Ok(line.heard().iter().any(|asked| asked.names("workspaces")).then_some(()))
	})
	.await?;
	tokio::time::sleep_until(stopped + Duration::from_secs(11)).await;
	line.hold(Stall::Nothing);
	let answer = answer.await??;
	assert!(answer.starts_with("http/1.1 201") && answer.contains("connection: close"), "{answer}");
	assert_eq!(guild.all("workspaces").await?.len(), 1);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_answers_a_post_on_a_kept_connection_after_the_delay() -> Outcome {
	let mut settings = stops_after(1);
	settings.push(("GUILD_LOG", "info".into()));
	let guild = Guild::with(1, settings).await?;
	let address = guild.replicas[0].url.strip_prefix("http://").unwrap();
	let mut line = Kept::open(address).await?;
	let first = line.ask("/v1/me").await?;
	assert!(first.starts_with("http/1.1 200") && !first.contains("connection: close"), "{first}");
	guild.replicas[0].stop().await?;
	until("the replica drains", 5, async || Ok((guild.logged("draining") > 0).then_some(()))).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;

	let answer = line.create_workspace().await?;
	assert!(answer.starts_with("http/1.1 201") && answer.contains("connection: close"), "{answer}");
	assert_eq!(guild.all("workspaces").await?.len(), 1);
	let ready = Kept::open(address).await?.ask("/readyz").await?;
	assert!(ready.starts_with("http/1.1 503") && ready.contains("connection: close"), "{ready}");
	let fresh = Kept::open(address).await?.ask("/v1/me").await?;
	assert!(fresh.starts_with("http/1.1 200") && fresh.contains("connection: close"), "{fresh}");
	guild.clean().await
}

/// The time to answer gets shorter for what comes late, so that no caller is left without an answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_request_gets_an_answer_also_when_the_database_is_silent() -> Outcome {
	let line = Line::to(mongodb_port()).await?;
	let mut settings = stops_after(8);
	settings.push(("GUILD_LOG", "info".into()));
	settings.push(("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port)));
	let mut guild = Guild::with(1, settings).await?;
	let address = guild.replicas[0].url.strip_prefix("http://").unwrap().to_owned();
	let asked = Instant::now();
	guild.replicas[0].stop().await?;
	line.hold(Stall::Everything);
	tokio::time::sleep_until((asked + Duration::from_secs(6)).into()).await;
	let mut read = Kept::open(&address).await?;
	let mut write = Kept::open(&address).await?;
	let (read, write) = tokio::try_join!(read.ask("/v1/me"), write.create_workspace())?;
	for answer in [read, write] {
		refused(&guild, &answer).await?;
	}
	// It waits 13 seconds for its callers. A request usually has 12, and this one came after 6.
	assert!(asked.elapsed() < Duration::from_secs(15), "the answer came after {:?}", asked.elapsed());
	until("it has stopped", 20, async || Ok(guild.replicas[0].ended().then_some(()))).await?;
	assert!(asked.elapsed() < GRACE, "it took {:?} to stop", asked.elapsed());
	line.hold(Stall::Nothing);
	guild.settings.clear();
	assert!(guild.all("workspaces").await?.is_empty());
	guild.clean().await
}

/// A caller that sends half a request and goes silent.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_caller_does_not_keep_a_replica_from_stopping() -> Outcome {
	let mut guild = Guild::with(1, stops_after(8)).await?;
	let address = guild.replicas[0].url.strip_prefix("http://").unwrap().to_owned();
	let mut headers = tokio::net::TcpStream::connect(&address).await?;
	headers.write_all(b"GET /v1/me HTTP/1.1\r\nHost: guild\r\n").await?;
	let mut body = Kept::open(&address).await?;
	let half = "POST /v1/workspaces HTTP/1.1\r\nHost: guild\r\nAuthorization: Bearer dev-person-alice\r\n\
		Idempotency-Key: half\r\nContent-Type: application/json\r\nContent-Length: 500\r\n\r\n{";
	body.0.write_all(half.as_bytes()).await?;
	tokio::time::sleep(Duration::from_millis(500)).await;
	let (took, answer) = tokio::try_join!(retire(&mut guild), body.answer())?;
	assert!(answer.starts_with("http/1.1 503") && answer.contains("retry-after:"), "{answer}");
	assert!(answer.contains("connection: close"), "{answer}");
	assert!(took < GRACE, "it took {took:?} to stop");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_deployed_command_answers_before_and_after_the_stop_delay() -> Outcome {
	let nyxid = nyxid::NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	let address = guild.replicas[0].url.strip_prefix("http://").unwrap().to_owned();
	let asked = Instant::now();
	guild.replicas[0].stop().await?;
	for seconds in [3, 9] {
		tokio::time::sleep_until((asked + Duration::from_secs(seconds)).into()).await;
		let answer = Kept::open(&address).await?.ask("/healthz").await?;
		assert!(answer.starts_with("http/1.1 204") && answer.contains("connection: close"), "{answer}");
	}
	until("it has stopped", 20, async || Ok(guild.replicas[0].ended().then_some(()))).await?;
	let took = asked.elapsed();
	assert!(Duration::from_secs(12) <= took && took < GRACE, "it took {took:?} to stop");
	guild.settings.extend(stops_after(9));
	let output = guild.stored_command(&["serve"]).output().await?;
	assert!(!output.status.success() && String::from_utf8(output.stderr)?.contains("0..=8"));
	guild.settings.pop();
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn serve_requires_an_explicit_choice_to_enable_work_stats() -> Outcome {
	let issuer = nyxid::NyxId::start().await?;
	let mut guild = Guild::serve(&issuer).await?;
	guild.settings.push(("GUILD_WORK_STATS", String::new()));
	guild.add().await?;
	let token = issuer.person("owner");
	let owner = client(&guild.replicas[0].url, &token);
	let wanted = CreateWorkspace {
		owner: Owner::Person("owner".into()),
		name: "Test".into(),
		key_prefix: "WS".into(),
		spend_unit: None,
		organization_access: None,
		questions_to_people: None,
		external_id: None,
		limits: Default::default(),
		extensions: Default::default(),
	};
	let id = owner.create_workspace(&wanted, &random()).await?.id;
	let query =
		WorkStatsQuery { by: WorkStatsBy::Agent, from: None, to: None, all: None, id: None, limit: None, cursor: None };
	let error = owner.get_work_stats(&id, &query).await.unwrap_err();
	assert_eq!(error.status(), Some(reqwest::StatusCode::SERVICE_UNAVAILABLE));
	assert_eq!(error.code(), Some(ErrorCode::Unavailable));

	guild.settings.push(("GUILD_WORK_STATS", "true".into()));
	guild.add().await?;
	let enabled = client(&guild.replicas[1].url, &token);
	assert!(enabled.get_work_stats(&id, &query).await?.items.is_empty());

	let output = guild.stored_command(&["serve"]).env("GUILD_WORK_STATS", "invalid").output().await?;
	let error = String::from_utf8(output.stderr)?;
	assert!(!output.status.success() && error.contains("--work-stats") && error.contains("invalid"), "{error}");
	guild.clean().await
}

/// Runs a version's own conformance checks.
async fn check(program: &str, guild: &Guild) -> Outcome {
	let run = tokio::process::Command::new(program).args(["--url", &guild.url]).output().await?;
	let said = String::from_utf8_lossy(&run.stdout).into_owned();
	println!("{}", said.lines().filter(|line| !line.starts_with("ok ")).collect::<Vec<_>>().join("\n"));
	let known = std::env::var("GUILD_TEST_DIFFERENT").unwrap_or_default();
	let failed = said.lines().filter_map(|line| line.strip_prefix("FAIL")?.split_whitespace().next());
	let surprise = failed.filter(|name| known.split(',').all(|known| known != *name)).count();
	if run.status.success() || (surprise == 0 && said.contains("FAIL ")) {
		return Ok(());
	}
	Err(format!("{program}: {said}").into())
}

/// The load starts more runs than a workspace has in a day by default.
async fn allow_more(guild: &Guild, office: &Office) -> Outcome {
	let id = office.workspace.id.as_str();
	guild.edit("workspaces", id, |doc| doc["workspace"]["limits"]["max_runs_per_period"] = 5000.into()).await
}

fn complaints(guild: &Guild) {
	let mut lines: Vec<_> =
		guild.log().into_iter().filter(|line| line.contains("ERROR") || line.contains("WARN")).collect();
	lines.sort();
	println!("{} complaints", lines.len());
	lines.iter().take(12).for_each(|line| println!("  {}", &line[..line.len().min(400)]));
}

/// `GUILD_TEST_PREVIOUS=<folder with guild and guild-conformance> cargo test -p guild-service --test update
/// another_version -- --ignored --nocapture`. `GUILD_TEST_DIFFERENT` names checks of the other version that
/// this one no longer passes, on purpose.
#[ignore = "needs a build of another version"]
#[tokio::test(flavor = "multi_thread")]
async fn another_version_works_beside_this_one() -> Outcome {
	let folder = std::env::var("GUILD_TEST_PREVIOUS")?;
	let (old, old_checks) = (format!("{folder}/guild"), format!("{folder}/guild-conformance"));
	let new_checks = std::env::var("GUILD_TEST_CHECKS")?;
	let mut guild = Guild::with(0, vec![]).await?;
	guild.program = Some(old.clone());
	guild.add().await?;
	guild.add().await?;
	let office = Arc::new(Office::open(&guild, &Receiver::start().await?, 1, 50).await?);
	allow_more(&guild, &office).await?;
	println!("== the old version alone");
	check(&old_checks, &guild).await?;

	println!("== half updated, while work goes on");
	let work = Work::start(&office);
	guild.program = None;
	guild.add().await?;
	retire(&mut guild).await?;
	let mixed = check(&old_checks, &guild).await;
	complaints(&guild);
	println!("{} done", work.end().await?);
	mixed?;

	println!("== back to the old version");
	let work = Work::start(&office);
	guild.program = Some(old);
	guild.add().await?;
	guild.replicas.swap(0, 1);
	retire(&mut guild).await?;
	let back = check(&old_checks, &guild).await;
	complaints(&guild);
	println!("{} done", work.end().await?);
	back?;

	// The old version may not know the limit, and then dropped it.
	allow_more(&guild, &office).await?;
	println!("== the new version alone");
	let work = Work::start(&office);
	guild.program = None;
	for _ in 0..2 {
		guild.add().await?;
		retire(&mut guild).await?;
	}
	let alone = check(&new_checks, &guild).await;
	complaints(&guild);
	println!("{} done", work.end().await?);
	alone?;

	println!("== sealed");
	guild.settings.push(("GUILD_SEAL_TEXT", "true".into()));
	for _ in 0..2 {
		guild.add().await?;
		retire(&mut guild).await?;
	}
	// The change is announced some time ahead, and the test does not wait for that.
	for key in guild.all("data_keys").await? {
		guild.edit("data_keys", key["id"].as_str().unwrap(), |key| key["starts_ms"] = 1.into()).await?;
	}
	until("the change is announced", 60, async || Ok(guild.all("sealing").await?.pop())).await?;
	guild.edit("sealing", "all", |state| state["starts_ms"] = 1.into()).await?;
	for _ in 0..2 {
		guild.add().await?;
		retire(&mut guild).await?;
	}
	until("everything is sealed", 120, async || {
		let state = guild.all("sealing").await?.pop();
		Ok(state.filter(|state| !state["complete_for"].is_null()))
	})
	.await?;
	let sealed = check(&new_checks, &guild).await;
	complaints(&guild);
	sealed?;
	guild.clean().await
}
