//! Numbers, not rules. Run it in release mode with nothing else on the machine:
//! `cargo test --release -p guild-service --test measure -- --ignored --nocapture`

mod support;

use std::{
	collections::HashMap,
	sync::{Arc, Mutex},
	time::Duration,
};

use guild_client::contract::{common::*, request::Received, runtime::Delivery};
use support::*;
use tokio::{task::JoinSet, time::Instant};

fn at(sorted: &[f64], part: f64) -> f64 {
	sorted[((sorted.len() - 1) as f64 * part) as usize]
}

/// Many callers create work items in one workspace, through two replicas, as fast as they can.
#[ignore = "a measurement"]
#[tokio::test(flavor = "multi_thread")]
async fn writes_in_one_workspace() -> Outcome {
	for callers in [1, 4, 16, 64] {
		let guild = Guild::start(2).await?;
		let office = Arc::new(Office::open(&guild, &Receiver::start().await?, 1, 1).await?);
		let ends = Instant::now() + Duration::from_secs(8);
		let mut people = JoinSet::new();
		for _ in 0..callers {
			let office = office.clone();
			people.spawn(async move {
				let (mut took, mut refused) = (vec![], 0);
				while Instant::now() < ends {
					let started = Instant::now();
					let mut task = office.task(0);
					task.start = false;
					match office.person.create_work_item(&office.workspace.id, &task, &random()).await {
						Ok(_) => took.push(started.elapsed().as_secs_f64() * 1000.0),
						Err(_) => refused += 1,
					}
				}
				(took, refused)
			});
		}
		let done = people.join_all().await;
		let refused: usize = done.iter().map(|(_, refused)| refused).sum();
		let mut took: Vec<f64> = done.into_iter().flat_map(|(took, _)| took).collect();
		took.sort_by(f64::total_cmp);
		println!(
			"{callers:>3} callers: {:>5.0} writes a second, p50 {:.0} ms, p95 {:.0} ms, p99 {:.0} ms, {refused} refused",
			took.len() as f64 / 8.0,
			at(&took, 0.5),
			at(&took, 0.95),
			at(&took, 0.99)
		);
		let (memory, time) = guild.replicas[0].usage().await?;
		println!("              one replica: {memory} MiB, {time} of processor time");
		guild.clean().await?;
	}
	Ok(())
}

/// Many workers claim different work in one workspace, through two replicas, as fast as they can.
#[ignore = "a measurement"]
#[tokio::test(flavor = "multi_thread")]
async fn claims_in_one_workspace() -> Outcome {
	const AGENTS: usize = 16;
	for callers in [1, 16, 64] {
		let guild = Guild::start(2).await?;
		let people = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let ceilings = Limits { max_runs_per_period: Some(100_000), ..Default::default() };
		let limits = WorkspaceLimits { ceilings, period_seconds: None };
		let office = Arc::new(Office::limited(people, Delivery::Stream, AGENTS, 100, limits).await?);
		let mut queue = vec![];
		while queue.len() < 640 {
			let more = futures_util::future::join_all((0..AGENTS).map(|agent| office.assign(agent))).await;
			queue.extend(more.into_iter().enumerate().map(|(agent, item)| item.map(|item| (agent, item))));
		}
		let queue = Arc::new(Mutex::new(queue.into_iter().collect::<Result<Vec<_>, _>>()?));
		let started = Instant::now();
		let mut workers = JoinSet::new();
		for _ in 0..callers {
			let (office, queue) = (office.clone(), queue.clone());
			workers.spawn(async move {
				let (mut took, mut repeats) = (vec![], 0);
				loop {
					let Some((agent, item)) = queue.lock().unwrap().pop() else { return (took, repeats) };
					let (began, key) = (Instant::now(), random());
					let worker = office.worker(agent);
					while let Err(error) =
						worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &key).await
					{
						tokio::time::sleep(error.repeat().expect("only a conflict")).await;
						repeats += 1;
					}
					took.push(began.elapsed().as_secs_f64() * 1000.0);
				}
			});
		}
		let done = workers.join_all().await;
		let seconds = started.elapsed().as_secs_f64();
		let repeats: usize = done.iter().map(|(_, repeats)| repeats).sum();
		let mut took: Vec<f64> = done.into_iter().flat_map(|(took, _)| took).collect();
		took.sort_by(f64::total_cmp);
		println!(
			"{callers:>3} workers: {:>4.0} claims a second, p50 {:.0} ms, p95 {:.0} ms, {repeats} repeats",
			took.len() as f64 / seconds,
			at(&took, 0.5),
			at(&took, 0.95)
		);
		guild.clean().await?;
	}
	Ok(())
}

/// From the moment the caller has the answer to the arrival of the event, and from the start of the
/// transaction, which is more than the time since the commit.
#[ignore = "a measurement"]
#[tokio::test(flavor = "multi_thread")]
async fn delivery_of_an_event() -> Outcome {
	let guild = Guild::start(2).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 1).await?;
	let mut answered = HashMap::new();
	for _ in 0..300 {
		let item = office.assign(0).await?;
		answered.insert(item.id.to_string(), jiff::Timestamp::now());
		tokio::time::sleep(Duration::from_millis(20 + pick(60) as u64)).await;
	}
	settled(&guild, &office).await?;
	let (mut waits, mut since_start) = (HashMap::new(), HashMap::new());
	let attempts = receiver.attempts(&office.secret)?;
	for (push, arrived) in attempts.iter().map(|(push, ..)| push).zip(receiver.arrivals()) {
		for event in &push.events {
			let Received::Known(event) = event else { continue };
			if let Some(answered) = answered.get(&event.subject) {
				let since = |start: jiff::Timestamp| arrived.duration_since(start).as_secs_f64() * 1000.0;
				waits.entry(event.subject.clone()).or_insert(since(*answered));
				since_start.entry(event.id.clone()).or_insert(since(event.time.0));
			}
		}
	}
	let in_order = |waits: Vec<f64>| {
		let mut waits = waits;
		waits.sort_by(f64::total_cmp);
		waits
	};
	let since_start = in_order(since_start.into_values().collect());
	let waits = in_order(waits.into_values().collect());
	println!(
		"{} events after the start: p50 {:.0} ms, p95 {:.0} ms, p99 {:.0} ms, longest {:.0} ms",
		since_start.len(),
		at(&since_start, 0.5),
		at(&since_start, 0.95),
		at(&since_start, 0.99),
		at(&since_start, 1.0)
	);
	println!(
		"{} events after the answer: p50 {:.0} ms, p95 {:.0} ms, p99 {:.0} ms, longest {:.0} ms, {} pushes",
		waits.len(),
		at(&waits, 0.5),
		at(&waits, 0.95),
		at(&waits, 0.99),
		at(&waits, 1.0),
		attempts.len()
	);
	guild.clean().await
}

/// One agent that takes one work item at a time, with a long queue. What does each step cost?
#[ignore = "a measurement"]
#[tokio::test(flavor = "multi_thread")]
async fn a_long_queue() -> Outcome {
	let guild = Guild::start(1).await?;
	for most in [100, 500, 1500] {
		let people = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let office = Office::limited(people, Delivery::Stream, 1, 1, WorkspaceLimits::default()).await?;
		let id = &office.workspace.id;
		let mut queue = vec![];
		while queue.len() < most {
			queue.extend(futures_util::future::join_all((0..16).map(|_| office.assign(0))).await);
		}
		let first = queue.into_iter().next().ok_or("none")??;
		let took =
			async |what: &str, call: std::pin::Pin<Box<dyn Future<Output = Result<(), guild_client::Error>> + '_>>| {
				let started = Instant::now();
				let ended = call.await.map_err(|error| error.to_string().chars().take(160).collect::<String>());
				println!("{most:>5} queued, {what:<8} {:>6.0} ms {ended:?}", started.elapsed().as_secs_f64() * 1000.0);
			};
		let worker = office.worker(0);
		let key = random();
		let mut run = None;
		took(
			"claim",
			Box::pin(async { worker.claim_work_item(id, &first.id, &claim(None), &key).await.map(|b| run = Some(b)) }),
		)
		.await;
		if let Some(run) = &run {
			let held = guild_client::Held::from(run);
			let release = serde_json::from_value(serde_json::json!({ "reason": "Later" }))?;
			took("release", Box::pin(async { worker.release_run(&held, &release, &random()).await.map(drop) })).await;
		}
		took("leave", Box::pin(async { office.person.remove_connection(id, &office.runtime_id).await })).await;
	}
	guild.clean().await
}
