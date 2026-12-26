//! What a replica does with few connections to MongoDB.

mod support;

use std::{
	collections::{BTreeMap, HashSet},
	sync::Arc,
	time::Duration,
};

use futures_util::{TryStreamExt, future::join_all};
use guild_client::{
	Error, Held,
	contract::{
		error::ErrorCode,
		operation::StreamQuery,
		runtime::{Acknowledge, Delivery},
		work::*,
	},
};
use mongodb::bson::{Document, doc};
use serde_json::Value;
use support::*;
use tokio::{sync::watch, task::JoinSet, time::Instant};

const WORKSPACES: usize = 12;

struct Seen {
	/// Milliseconds for each request, from the shortest to the longest.
	took: Vec<u128>,
	/// How often a request was refused or lost, by reason.
	refused: BTreeMap<String, usize>,
	/// How much later than its lease each lost run ended, in milliseconds.
	late: Vec<i64>,
	/// The most connections that MongoDB saw at once, with those that only watch the server.
	connections: usize,
	/// How often the replica gave up on the database.
	silent: usize,
	/// Milliseconds from an event to the push that has it, from the shortest to the longest.
	pushed: Vec<i64>,
}

/// One replica with this many connections, a little away from its database, does the work of many callers.
async fn under_load(pool: u32, callers: usize) -> Outcome<Seen> {
	let mut guild = Guild::start(0).await?;
	let line = Line::to(mongodb_port()).await?;
	line.slow(Duration::from_millis(1));
	let app = guild.database.clone();
	let options = format!("directConnection=true&maxPoolSize={pool}&appName={app}");
	guild.settings = vec![("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?{options}", line.port))];
	guild.add().await?;
	let receiver = Receiver::start().await?;
	let delivery = || Delivery::Push { url: receiver.url.clone(), max_batch: None };
	let people = || [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let mut offices = vec![];
	for _ in 0..WORKSPACES {
		offices.push(Arc::new(Office::open_as(people(), delivery(), 1, 100).await?));
	}
	let lost = Office::open_as(people(), delivery(), 1, 100).await?;

	let (stop, stopped) = watch::channel(false);
	let mut work = JoinSet::new();
	for n in 0..callers {
		let (office, stopped) = (offices[n % WORKSPACES].clone(), stopped.clone());
		work.spawn(async move {
			let (mut took, mut refused) = (vec![], BTreeMap::<String, usize>::new());
			while !*stopped.borrow() {
				if let Err(error) = one_run(&office, &mut took).await {
					let why = error.code().map_or_else(|| error.to_string(), |code| format!("{code:?}"));
					*refused.entry(why).or_default() += 1;
				}
			}
			(took, refused)
		});
	}
	let server = mongodb::Client::with_uri_str(mongodb_url()).await?.database("admin");
	let all = doc! { "$currentOp": { "allUsers": true, "idleConnections": true } };
	let own = doc! { "$match": { "clientMetadata.application.name": &app, "type": "op" } };
	let (mut connections, mut runs) = (0, vec![]);
	for _ in 0..5 {
		let item = lost.assign(0).await?;
		let run = lost.worker(0).claim_work_item(&lost.workspace.id, &item.id, &claim(Some(30)), &random()).await?;
		runs.push(run.run.id.to_string());
	}
	// The test's own reads of the documents come from the same address and would count too, so they come later.
	for _ in 0..40 {
		let open: Vec<Document> = server.aggregate([all.clone(), own.clone()]).await?.try_collect().await?;
		connections = connections.max(open.len());
		tokio::time::sleep(Duration::from_millis(250)).await;
	}
	let ended = until("every lost run ends", 60, async || {
		let all = guild.all("runs").await?;
		let mine = all.into_iter().filter(|run| runs.iter().any(|id| run["run"]["id"] == **id));
		let mine: Vec<_> = mine.filter(|run| run["run"]["state"] != "active").collect();
		Ok((mine.len() == runs.len()).then_some(mine))
	});
	let ended = ended.await?;
	stop.send(true)?;
	let (mut took, mut refused) = (vec![], BTreeMap::<String, usize>::new());
	for (each, why) in work.join_all().await {
		took.extend(each);
		why.into_iter().for_each(|(why, count)| *refused.entry(why).or_default() += count);
	}
	took.sort_unstable();
	let at = |value: &Value| value.as_str().unwrap().parse::<jiff::Timestamp>().unwrap().as_millisecond();
	let late = ended.iter().map(|run| at(&run["run"]["ended_at"]) - at(&run["run"]["lease_expires_at"])).collect();
	join_all(offices.iter().map(|office| settled_here(&guild, office))).await.into_iter().collect::<Outcome<()>>()?;
	let silent = guild.logged("does not answer");
	guild.clean().await?;
	let mut pushed = receiver.waits_ms()?;
	pushed.sort_unstable();
	Ok(Seen { took, refused, late, connections, silent, pushed })
}

fn beat() -> Heartbeat {
	Heartbeat { lease_seconds: None, progress: None, percent: None, model: None, usage: None, continuation: None }
}

fn submission() -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

async fn one_run(office: &Office, took: &mut Vec<u128>) -> Result<(), Error> {
	let id = &office.workspace.id;
	let mut start = Instant::now();
	let mut done = || took.push(std::mem::replace(&mut start, Instant::now()).elapsed().as_millis());
	let item = office.person.create_work_item(id, &office.task(0), &random()).await?;
	done();
	let run = office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await?;
	done();
	let held = Held::from(&run);
	office.worker(0).heartbeat_run(&held, &beat()).await?;
	done();
	office.worker(0).submit_run(&held, &submission(), &random()).await?;
	done();
	Ok(())
}

/// Every event of this workspace arrives, also after the rush.
async fn settled_here(guild: &Guild, office: &Office) -> Outcome {
	until("every event is acknowledged", 60, async || {
		let workspaces = guild.all("workspaces").await?;
		let here = workspaces.iter().find(|doc| doc["workspace"]["id"] == office.workspace.id.as_str());
		let last = here.and_then(|doc| doc["sequence"].as_u64());
		let connections = office.runtime.list_runtime_connections(&office.runtime_id, &Default::default()).await?;
		Ok((Some(number(connections.items[0].acknowledged)) == last).then_some(()))
	})
	.await
}

/// Requests, pushes and the clock want far more connections at once than there are. Nobody holds one while
/// they wait for another, so all of them go on.
#[tokio::test(flavor = "multi_thread")]
async fn two_connections_are_enough_to_go_on() -> Outcome {
	let seen = under_load(2, 6).await?;
	assert_eq!((seen.refused, seen.silent), (BTreeMap::new(), 0));
	assert!(seen.took.len() > 100, "{} requests", seen.took.len());
	// Two more only watch the server.
	assert_eq!(seen.connections, 4, "the setting in the address decides");
	assert!(seen.late.iter().all(|late| (0..5_000).contains(late)), "runs ended {:?} ms after their lease", seen.late);
	Ok(())
}

/// The most transactions that were open at the same moment.
fn at_once(heard: &[Asked]) -> usize {
	let (mut open, mut most) = (HashSet::new(), 0);
	for asked in heard {
		let Some(transaction) = &asked.transaction else { continue };
		if ["commitTransaction", "abortTransaction"].contains(&asked.what.as_str()) {
			open.remove(transaction);
		} else {
			open.insert(transaction);
		}
		most = most.max(open.len());
	}
	most
}

/// Many more callers than connections come at once. They wait before their transaction begins, so none of them
/// holds up one that is open. Whoever waits too long hears that they can come again. Meanwhile a worker keeps its
/// run, whoever follows the work hears of it at once, and the replica says that it can work.
#[tokio::test(flavor = "multi_thread")]
async fn a_crowd_waits_before_it_begins() -> Outcome {
	const CONNECTIONS: usize = 10;
	const CROWD: usize = 450;
	let mut guild = Guild::start(0).await?;
	let line = Line::listening(mongodb_port()).await?;
	let options = format!("directConnection=true&maxPoolSize={CONNECTIONS}");
	guild.settings = vec![("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?{options}", line.port))];
	guild.add().await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let held = Held::from(&office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await?);

	let mut stream = office.person.stream_events(id, &StreamQuery::default()).await?;
	let mut offers = office.runtime.stream_runtime_events(&office.runtime_id).await?;
	let stream_id = offers.stream_id().cloned().ok_or("the stream has no id")?;
	let through = next(&mut offers, 20).await?.ok_or("the stream ended")?.sequence;
	let seen = Acknowledge { stream_id, workspace_id: id.clone(), through };

	// Each of them takes a quarter of a second, so in 10 seconds there is time for about 320.
	line.slow(Duration::from_millis(40));
	line.heard();
	let came = Instant::now();
	// They come within a second, because a system can refuse a hundred new connections in one moment.
	let crowd = join_all((0..CROWD as u64).map(async |n| {
		tokio::time::sleep(Duration::from_millis(2 * n)).await;
		office.person.get_workspace(id).await
	}));
	let others = async {
		tokio::time::sleep(Duration::from_millis(500)).await;
		let sent = Instant::now();
		office.worker(0).heartbeat_run(&held, &beat()).await?;
		let beaten = sent.elapsed();
		let asked = Instant::now();
		assert_eq!(guild.replicas[0].readiness().await?.0, 200);
		let ready = asked.elapsed();
		let sent = Instant::now();
		office.runtime.acknowledge_events(&office.runtime_id, &seen).await?;
		let acknowledged = sent.elapsed();
		// By now the stream has to check again what its reader may see. About half of the crowd still waits.
		tokio::time::sleep_until(came + Duration::from_secs(5)).await;
		let progress = Heartbeat { progress: Some("half".into()), ..beat() };
		office.worker(0).heartbeat_run(&held, &progress).await?;
		let stored = Instant::now();
		while next(&mut stream, 20).await?.ok_or("the stream ended")?.body.name() != "run.progressed" {}
		let heard = stored.elapsed();
		Outcome::Ok([
			("a heartbeat", beaten),
			("readiness", ready),
			("an acknowledgement", acknowledged),
			("an event", heard),
		])
	};
	let (answers, others) = tokio::join!(crowd, others);
	let (most, others) = (at_once(&line.heard()), others?);
	line.slow(Duration::ZERO);

	let refused: Vec<_> = answers.into_iter().filter_map(Result::err).collect();
	println!("{most} at once, {} of {CROWD} refused, {others:?}", refused.len());
	assert!(most <= CONNECTIONS + 4, "{most} transactions were open at once");
	for (what, took) in others {
		assert!(took < Duration::from_secs(3), "{what} took {took:?}");
	}
	for error in &refused {
		assert_eq!(error.code(), Some(ErrorCode::Unavailable), "{error}");
		assert!(error.repeat().is_some_and(|wait| wait >= Duration::from_secs(1)), "{error}");
	}
	assert!((1..CROWD).contains(&refused.len()), "{} were refused", refused.len());
	for _ in 0..3 {
		office.person.get_workspace(id).await?;
	}
	guild.clean().await
}

/// Prints what each size of the pool gives. `cargo test --release` has the numbers that count.
#[ignore = "a measurement"]
#[tokio::test(flavor = "multi_thread")]
async fn sizes_under_load() -> Outcome {
	let callers = std::env::var("GUILD_TEST_CALLERS").map_or(48, |callers| callers.parse().unwrap());
	for pool in std::env::var("GUILD_TEST_POOLS").unwrap_or_else(|_| "1 2 3 5 10 20".into()).split(' ') {
		let seen = under_load(pool.parse()?, callers).await?;
		let at = |part: usize| seen.took[(seen.took.len() - 1) * part / 100];
		println!(
			"pool {pool:>2}: {:>5} requests, ms p50 {} p95 {} p99 {} most {}, refused {:?}, leases late by ms {:?}, {} connections, silent {}, pushes ms p50 {} p95 {} most {}",
			seen.took.len(),
			at(50),
			at(95),
			at(99),
			at(100),
			seen.refused,
			seen.late,
			seen.connections,
			seen.silent,
			seen.pushed[seen.pushed.len() / 2],
			seen.pushed[seen.pushed.len() * 95 / 100],
			seen.pushed[seen.pushed.len() - 1]
		);
	}
	Ok(())
}
