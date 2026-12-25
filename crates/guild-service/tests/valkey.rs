//! What the replicas share through Valkey, and what happens without it.

mod support;

use std::{collections::HashMap, sync::Arc, time::Duration};

use guild_client::{
	Client, Credential, Heard,
	contract::{
		ask::StopReason,
		error::ErrorCode,
		ids::WorkspaceId,
		inbox::ReadinessStatus,
		lifecycle::Status,
		request::Received,
		runtime::{Acknowledge, Delivery},
		work::Heartbeat,
	},
};
use support::*;
use tokio::{task::JoinSet, time::Instant};

const SHARE: &str = "allowed from this replica's share";

/// Sends 3 requests of one caller to each replica in turn, and then 90 to each at once. Returns how many
/// each one allowed, and the seconds that it took.
async fn rush(guild: &Guild, http: &reqwest::Client, caller: &str) -> Outcome<(Vec<usize>, f64)> {
	let nowhere: WorkspaceId = "wsp_01j00000000000000000000000".to_owned().try_into()?;
	let started = Instant::now();
	let mut calls = JoinSet::new();
	let token = format!("dev-service-{caller}");
	let signed_in = |url: &str| Client::new(http.clone(), url, Some(Credential::Bearer(token.clone())));
	let clients: Vec<_> = guild.replicas.iter().map(|replica| signed_in(&replica.url)).collect();
	let mut allowed = vec![0; clients.len()];
	// Each replica gives some, however the rush after this falls.
	for _ in 0..3 {
		for (n, client) in clients.iter().enumerate() {
			let error = client.get_workspace(&nowhere).await.unwrap_err();
			assert_eq!(error.code(), Some(ErrorCode::NotFound), "{error}");
			allowed[n] += 1;
		}
	}
	for _ in 0..90 {
		for (n, client) in clients.iter().enumerate() {
			let (client, nowhere) = (client.clone(), nowhere.clone());
			calls.spawn(async move { (n, client.get_workspace(&nowhere).await.unwrap_err()) });
		}
	}
	for (n, error) in calls.join_all().await {
		match error.code() {
			Some(ErrorCode::NotFound) => allowed[n] += 1,
			Some(ErrorCode::RateLimited) => {
				assert_eq!(refused_by(&error), Some(StopReason::RequestsPerWorkspace));
			}
			_ => return Err(error.into()),
		}
	}
	Ok((allowed, started.elapsed().as_secs_f64()))
}

#[tokio::test(flavor = "multi_thread")]
async fn two_replicas_give_one_exact_limit_and_never_none() -> Outcome {
	let valkey = OwnValkey::start().await?;
	let settings = vec![
		("GUILD_VALKEY_URL", valkey.url.clone()),
		("GUILD_RATE_PER_SECOND", "1".into()),
		("GUILD_RATE_BURST", "40".into()),
		("GUILD_MAX_REPLICAS", "2".into()),
		("GUILD_LOG", "warn,guild_valkey=debug".into()),
	];
	let guild = Guild::with(2, settings).await?;
	// Each rush would open 180 connections otherwise, and the system has few thousand ports.
	let http = reqwest::Client::new();
	// When Valkey needs over 50 ms, a replica answers from its own share. On a busy machine that happens
	// here too, and only such a request may come on top of the limit.
	let mut exact = 0;
	for _ in 0..20 {
		let before = guild.logged(SHARE);
		let (allowed, seconds) = rush(&guild, &http, &random()).await?;
		// The log comes through a pipe, a little after the answer.
		tokio::time::sleep(Duration::from_millis(200)).await;
		let (sum, shares) = (allowed.iter().sum::<usize>(), guild.logged(SHARE) - before);
		let seen = format!("{allowed:?} in {seconds} s, {shares} from shares");
		assert!(sum >= 40 && (sum - shares) as f64 <= 40.0 + seconds && shares <= 40, "{seen}");
		assert!(allowed.iter().all(|n| *n > 0), "{seen}");
		exact += usize::from(shares == 0);
		if exact == 2 {
			break;
		}
	}
	assert_eq!(exact, 2, "Valkey was too slow for every rush");
	valkey.stop().await?;
	let replica = client(&guild.replicas[0].url, "dev-service-one");
	assert_eq!(replica.get_readiness().await?.status, ReadinessStatus::Degraded);
	// Now each replica gives its half alone, whichever way the requests fall.
	let (allowed, seconds) = rush(&guild, &http, "three").await?;
	assert!(allowed.iter().all(|n| *n >= 20 && *n as f64 <= 20.0 + seconds), "{allowed:?} in {seconds} s");
	valkey.start_again().await?;
	until("the replicas share again", 20, async || {
		let caller = random();
		let (allowed, _) = rush(&guild, &http, &caller).await?;
		Ok((allowed.iter().any(|n| *n > 22)).then_some(()))
	})
	.await?;
	guild.clean().await
}

/// The limit that refused a request. Such an answer always says when to come again.
fn refused_by(error: &guild_client::Error) -> Option<StopReason> {
	let guild_client::Error::Refused(refusal) = error else { return None };
	if refusal.problem.code != ErrorCode::RateLimited {
		return None;
	}
	assert!(refusal.retry_after.is_some_and(|wait| wait >= Duration::from_secs(1)), "{error:?}");
	assert!(refusal.problem.limit.is_some(), "{error:?}");
	refusal.problem.limit
}

/// Sends requests at once, each to another workspace and through the replicas in turn. Returns how many
/// were not refused for their number, and what refused the others.
async fn spread(guild: &Guild, http: &reqwest::Client, token: &str, count: usize) -> (usize, Vec<StopReason>) {
	let mut calls = JoinSet::new();
	for n in 0..count {
		let url = &guild.replicas[n % guild.replicas.len()].url;
		let client = Client::new(http.clone(), url, Some(Credential::Bearer(token.to_owned())));
		let nowhere: WorkspaceId = format!("wsp_01j{n:023}").try_into().expect("an id");
		calls.spawn(async move { refused_by(&client.get_workspace(&nowhere).await.unwrap_err()) });
	}
	let refused: Vec<_> = calls.join_all().await.into_iter().flatten().collect();
	(count - refused.len(), refused)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_has_one_limit_over_all_workspaces() -> Outcome {
	let valkey = OwnValkey::start().await?;
	let settings = vec![
		("GUILD_VALKEY_URL", valkey.url.clone()),
		("GUILD_PERSON_RATE_PER_SECOND", "1".into()),
		("GUILD_PERSON_RATE_BURST", "40".into()),
		("GUILD_PRODUCT_RATE_PER_SECOND", "1".into()),
		("GUILD_PRODUCT_RATE_BURST", "80".into()),
		("GUILD_MAX_REPLICAS", "2".into()),
		("GUILD_LOG", "warn,guild_valkey=debug".into()),
	];
	let guild = Guild::with(2, settings).await?;
	let http = reqwest::Client::new();
	let mut exact = 0;
	for _ in 0..20 {
		let (who, before, started) = (random(), guild.logged(SHARE), Instant::now());
		let (by_token, refused) = spread(&guild, &http, &format!("dev-person-{who}"), 30).await;
		assert_eq!(refused, []);
		// A key of the same person adds nothing.
		let (by_key, refused) = spread(&guild, &http, &format!("dev-agent-key-one.{who}"), 60).await;
		assert!(refused.iter().all(|limit| *limit == StopReason::RequestsPerCaller), "{refused:?}");
		let product = spread(&guild, &http, &format!("dev-service-{who}s"), 120).await.0;
		let seconds = started.elapsed().as_secs_f64();
		tokio::time::sleep(Duration::from_millis(200)).await;
		if guild.logged(SHARE) == before {
			assert!((40.0..=40.0 + seconds).contains(&((by_token + by_key) as f64)), "{by_token} and {by_key}");
			assert!((80.0..=80.0 + seconds).contains(&(product as f64)), "{product} for a product");
			exact += 1;
		}
		if exact == 2 {
			break;
		}
	}
	assert_eq!(exact, 2, "Valkey was too slow every time");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_deployment_still_hears_its_workers() -> Outcome {
	let valkey = OwnValkey::start().await?;
	let settings = vec![
		("GUILD_VALKEY_URL", valkey.url.clone()),
		("GUILD_TOTAL_RATE_PER_SECOND", "1".into()),
		("GUILD_TOTAL_RATE_BURST", "200".into()),
		("GUILD_MAX_REPLICAS", "1".into()),
	];
	let guild = Guild::with(1, settings).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 1).await?;
	let item = office.assign(0).await?;
	let worker = office.worker(0);
	let claimed = worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?;
	let held = guild_client::Held::from(&claimed);
	let beat =
		Heartbeat { lease_seconds: None, progress: None, percent: None, model: None, usage: None, continuation: None };
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let follower = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let mut stream = follower.runtime.stream_runtime_events(&follower.runtime_id).await?;
	let stream_id = stream.stream_id().unwrap().clone();
	let through = loop {
		let heard = tokio::time::timeout(Duration::from_secs(20), stream.next()).await??;
		if let Some(Heard::Event(Received::Known(event))) = heard {
			break event.sequence;
		}
	};
	let http = reqwest::Client::new();
	let mut refused = vec![];
	for _ in 0..10 {
		refused.extend(spread(&guild, &http, &format!("dev-person-{}", random()), 60).await.1);
	}
	// About 400. A slow Valkey lets this replica give its own 200 as well.
	assert!(refused.len() >= 150, "only {} were refused", refused.len());
	assert!(refused.iter().all(|limit| *limit == StopReason::RequestsPerDeployment), "{refused:?}");
	assert_eq!(refused_by(&office.person.get_me().await.unwrap_err()), Some(StopReason::RequestsPerDeployment));
	let name = stream_id.clone();
	let stored = Acknowledge { stream_id, workspace_id: follower.workspace.id.clone(), through };
	for _ in 0..20 {
		worker.heartbeat_run(&held, &beat).await?;
		follower.runtime.acknowledge_events(&follower.runtime_id, &stored).await?;
		follower.runtime.confirm_stream(&follower.runtime_id, &name).await?;
	}
	follower.runtime.stream_runtime_events(&follower.runtime_id).await?;
	guild.clean().await
}

/// Neither takes from the other, so that a runtime with much to do is not taken for one that is away.
#[tokio::test(flavor = "multi_thread")]
async fn confirmations_of_a_stream_have_a_limit_of_their_own() -> Outcome {
	let settings = ["PERSON", "PRODUCT"].map(|who| {
		let name = |what| &*format!("GUILD_{who}_RATE_{what}").leak();
		[(name("PER_SECOND"), "1".to_owned()), (name("BURST"), "60".to_owned())]
	});
	let guild = Guild::with(1, settings.into_iter().flatten().collect()).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let (runtime, id) = (&office.runtime, &office.runtime_id);
	let stream = runtime.stream_runtime_events(id).await?;
	let refused = async |calls: usize, confirm: bool| -> Outcome<Vec<Option<StopReason>>> {
		let mut refused = vec![];
		for _ in 0..calls {
			let done = if confirm {
				runtime.confirm_stream(id, stream.stream_id().unwrap()).await
			} else {
				runtime.list_runtime_connections(id, &Default::default()).await.map(drop)
			};
			refused.extend(done.err().map(|error| refused_by(&error)));
		}
		Ok(refused)
	};
	let full = refused(100, false).await?;
	assert!(full.len() > 20, "only {} were refused", full.len());
	assert_eq!(refused(100, true).await?, []);
	guild.clean().await
}

/// Either replica may take the write. The one that sends hears of it at once and not from its sweep.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_through_one_replica_is_sent_by_the_other() -> Outcome {
	let guild = Guild::start(2).await?;
	let mut offices = vec![];
	for _ in 0..6 {
		let receiver = Receiver::start().await?;
		offices.push((Office::open(&guild, &receiver, 1, 1).await?, receiver));
	}
	// The second replica has its shards by now.
	tokio::time::sleep(Duration::from_secs(1)).await;
	for (office, receiver) in &offices {
		for replica in &guild.replicas {
			let person = client(&replica.url, "dev-person-alice");
			let item = person.create_work_item(&office.workspace.id, &office.task(0), &random()).await?;
			until("the event arrives without the sweep", 2, async || {
				let sent = delivered(&receiver.attempts(&office.secret)?);
				Ok(sent.iter().any(|(_, subject)| *subject == item.id.to_string()).then_some(()))
			})
			.await?;
		}
		assert_sent_once(office, receiver)?;
	}
	guild.clean().await
}

/// Each replica has about half of the leases to watch. One dies, and the other takes them all.
#[tokio::test(flavor = "multi_thread")]
async fn the_background_work_of_a_lost_replica_goes_on() -> Outcome {
	let mut guild = Guild::start(2).await?;
	let receiver = Receiver::start().await?;
	let mut offices = vec![];
	for _ in 0..8 {
		let office = Office::open(&guild, &receiver, 1, 1).await?;
		let item = office.assign(0).await?;
		office.worker(0).claim_work_item(&office.workspace.id, &item.id, &claim(Some(30)), &random()).await?;
		offices.push((office, item));
	}
	guild.replicas[0].kill().await;
	until("every lease ended", 60, async || {
		for (office, item) in &offices {
			let seen = office.person.get_work_item(&office.workspace.id, item.id.as_str()).await;
			if !seen.is_ok_and(|item| item.status == Status::Queued) {
				return Ok(None);
			}
		}
		Ok(Some(()))
	})
	.await?;
	guild.clean().await
}

/// People work while Valkey stops, comes back empty, and is emptied once more.
#[tokio::test(flavor = "multi_thread")]
async fn work_goes_on_while_valkey_stops_and_comes_back_empty() -> Outcome {
	let valkey = OwnValkey::start().await?;
	let guild = Guild::with(2, vec![("GUILD_VALKEY_URL", valkey.url.clone())]).await?;
	let receiver = Receiver::start().await?;
	let office = Arc::new(Office::open(&guild, &receiver, 1, 5).await?);
	let (stop, stopped) = tokio::sync::watch::channel(false);
	let mut people = JoinSet::new();
	for _ in 0..4 {
		let (office, stopped) = (office.clone(), stopped.clone());
		people.spawn(async move {
			let mut slowest = Duration::ZERO;
			let mut made = 0;
			while !*stopped.borrow() {
				let started = Instant::now();
				// No repeat and no patience: each write must work at the first try.
				office.assign(0).await?;
				slowest = slowest.max(started.elapsed());
				made += 1;
				tokio::time::sleep(Duration::from_millis(50)).await;
			}
			Outcome::Ok((made, slowest))
		});
	}
	let work = Duration::from_secs(3);
	tokio::time::sleep(work).await;
	valkey.stop().await?;
	tokio::time::sleep(work).await;
	let seen = delivered(&receiver.attempts(&office.secret)?).len();
	tokio::time::sleep(work).await;
	let without = delivered(&receiver.attempts(&office.secret)?).len() - seen;
	assert!(without > 20, "only {without} events were sent without Valkey");
	valkey.start_again().await?;
	tokio::time::sleep(work).await;
	// The server may drop only keys with a time limit when its memory is full, so every key has one.
	let lasting = "local n = 0 for _, key in ipairs(redis.call('KEYS', '*')) do \
		if redis.call('PTTL', key) < 0 then return key end n = n + 1 end return n";
	until("the shards are shared again", 20, async || {
		let keys = valkey.cli(&["eval", lasting, "0"]).await?;
		Ok((keys.trim().parse::<usize>().map_err(|_| keys.clone())? > 64).then_some(()))
	})
	.await?;
	valkey.cli(&["flushall"]).await?;
	tokio::time::sleep(work).await;
	stop.send_replace(true);
	let done = people.join_all().await.into_iter().collect::<Result<Vec<_>, _>>()?;
	let made: usize = done.iter().map(|(made, _)| made).sum();
	let slowest = done.iter().map(|(_, slowest)| *slowest).max().unwrap();
	assert_eq!(guild.all("work_items").await?.len(), made);
	assert!(slowest < Duration::from_secs(2), "one write took {slowest:?}");
	settled(&guild, &office).await?;
	assert_sent_once(&office, &receiver)?;
	check_records(&guild).await?;
	guild.clean().await
}

/// Every answer was a yes and nobody died, so no batch may arrive twice.
fn assert_sent_once(office: &Office, receiver: &Receiver) -> Outcome {
	let mut times: HashMap<String, usize> = HashMap::new();
	for (push, ..) in receiver.attempts(&office.secret)? {
		*times.entry(push.delivery_id).or_default() += 1;
	}
	assert!(times.values().all(|n| *n == 1), "{times:?}");
	Ok(())
}

/// The network can forget a connection without a word. The server is well, so a new connection works.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_replaces_a_silent_connection() -> Outcome {
	let line = Line::to(valkey_port()).await?;
	let guild = Guild::with(1, vec![("GUILD_VALKEY_URL", format!("rediss://localhost:{}", line.port))]).await?;
	let replica = client(&guild.replicas[0].url, "dev-service-one");
	let status = async || Outcome::Ok(replica.get_readiness().await?.status);
	assert_eq!(status().await?, ReadinessStatus::Ready);
	line.hold_open();
	let started = Instant::now();
	until("the replica notices", 10, async || Ok((status().await? == ReadinessStatus::Degraded).then_some(()))).await?;
	until("the replica uses Valkey again", 10, async || {
		// Several in a row, so that a single lucky call does not count.
		for _ in 0..5 {
			if status().await? != ReadinessStatus::Ready {
				return Ok(None);
			}
		}
		Ok(Some(()))
	})
	.await?;
	eprintln!("back after {:?}", started.elapsed());
	guild.clean().await
}
