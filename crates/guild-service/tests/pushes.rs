//! How pushes use connections.

mod support;

use std::{
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering::Relaxed},
	},
	time::Duration,
};

use axum::{Router, body::Body, serve::ListenerExt};
use futures_util::TryStreamExt;
use guild_client::contract::{ids::*, org::*, runtime::*};
use mongodb::bson::{Document, doc};
use support::{nyxid::NyxId, *};

/// A receiver whose answer has a body that comes a little after its head.
#[tokio::test(flavor = "multi_thread")]
async fn pushes_share_a_connection_whatever_the_receiver_answers() -> Outcome {
	let guild = Guild::start(1).await?;
	let (opened, asked) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
	let (connections, requests) = (opened.clone(), asked.clone());
	let answer = move || {
		requests.fetch_add(1, Relaxed);
		async {
			Body::from_stream(futures_util::stream::once(async {
				tokio::time::sleep(Duration::from_millis(5)).await;
				Ok::<_, std::io::Error>("thanks")
			}))
		}
	};
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let delivery = Delivery::Push { url: format!("http://{}", listener.local_addr()?), max_batch: Some(1) };
	let listener = listener.tap_io(move |_| {
		connections.fetch_add(1, Relaxed);
	});
	tokio::spawn(async move { axum::serve(listener, Router::new().fallback(answer)).await });
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, delivery, 1, 1).await?;
	for _ in 0..10 {
		office.assign(0).await?;
	}
	settled(&guild, &office).await?;
	assert!(asked.load(Relaxed) >= 20, "{asked:?} pushes");
	assert_eq!(opened.load(Relaxed), 1, "{asked:?} pushes");
	guild.clean().await
}

/// Connects a new runtime to this many new workspaces.
async fn connect(guild: &Guild, receiver: &Receiver, workspaces: usize) -> Outcome<(RuntimeId, Vec<Workspace>)> {
	let alice = client(&guild.url, "dev-person-alice");
	let delivery = Delivery::Push { url: receiver.url.clone(), max_batch: None };
	let wanted = CreateRuntime {
		name: "Test".into(),
		principal: Some("svc".into()),
		visibility: None,
		delivery,
		external_id: None,
	};
	let runtime = alice.create_runtime(&wanted, &random()).await?.runtime.id;
	let made = (0..workspaces).map(async |n| {
		let wanted = CreateWorkspace {
			organization_access: None,
			questions_to_people: None,
			owner: Owner::Person("alice".into()),
			name: "Test".into(),
			key_prefix: format!("T{n}{}", &random().to_uppercase()[..5]),
			spend_unit: None,
			limits: Default::default(),
			external_id: None,
			extensions: Default::default(),
		};
		let workspace = alice.create_workspace(&wanted, &random()).await?;
		alice.put_connection(&workspace.id, &runtime, &PutConnection::new(vec![Scope::WorkPerform])).await?;
		Ok::<_, guild_client::Error>(workspace)
	});
	let workspaces = few_at_a_time(made).await?;
	Ok((runtime, workspaces))
}

async fn all_sent(guild: &Guild) -> Outcome {
	until("every connection has every event", 40, async || {
		let last = |doc: &serde_json::Value| (doc["workspace"]["id"].clone(), doc["sequence"].as_u64());
		let last: Vec<_> = guild.all("workspaces").await?.iter().map(last).collect();
		let behind = guild.all("connections").await?.into_iter().any(|doc| {
			let seen = doc["connection"]["acknowledged"].as_str().and_then(|text| text.parse().ok());
			!last.contains(&(doc["connection"]["workspace_id"].clone(), seen))
		});
		Ok((!behind).then_some(()))
	})
	.await
}

/// The signals for all of these events are lost, because the service stops. The next start finds them.
#[tokio::test(flavor = "multi_thread")]
async fn lost_signals_are_made_up_for_without_reading_all_connections_at_once() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let receiver = Receiver::start().await?;
	let (runtime, workspaces) = connect(&guild, &receiver, 230).await?;
	all_sent(&guild).await?;
	let data = guild.data().await?;
	data.create_collection("system.profile").capped(true).size(64 << 20).await?;
	let mut reads: Vec<Document> = vec![];
	let mut tries = 0;
	// MongoDB leaves out of its profile what it cannot write down within 1 ms. Then the next try says more.
	while reads.iter().filter_map(|read| read.get_i32("nreturned").ok()).sum::<i32>() < workspaces.len() as i32 {
		tries += 1;
		assert!(tries <= 3, "the profile is not complete: {reads:?}");
		guild.replicas.pop().ok_or("no replica")?.kill().await;
		for chunk in workspaces.chunks(20) {
			let back = chunk.iter().map(|workspace| {
				let key = format!("{}/{runtime}", workspace.id);
				let guild = &guild;
				async move {
					guild
						.edit("connections", &key, |doc| doc["connection"]["acknowledged"] = "0".repeat(19).into())
						.await
				}
			});
			futures_util::future::try_join_all(back).await?;
		}
		let before = receiver.arrivals().len();
		data.run_command(doc! { "profile": 2 }).await?;
		guild.add().await?;
		all_sent(&guild).await?;
		data.run_command(doc! { "profile": 0 }).await?;
		assert!(receiver.arrivals().len() >= before + workspaces.len());
		// The searches of the service use its search fields, and those of this test do not. A longer read goes on
		// with `getmore`.
		let ns = format!("{}.connections", data.name());
		let searches = doc! { "ns": ns, "planSummary": { "$regex": "IXSCAN . i\\." } };
		reads = data.collection("system.profile").find(searches).await?.try_collect().await?;
	}
	assert!(
		reads.iter().all(|read| read.get_str("op").is_ok_and(|op| op != "getmore")),
		"one read goes over all connections"
	);
	let most = reads.iter().filter_map(|read| read.get_i32("nreturned").ok()).max();
	assert_eq!(most, Some(100));
	guild.clean().await
}

/// None of the dead receiver's many attempts keeps the other one waiting.
#[tokio::test(flavor = "multi_thread")]
async fn a_receiver_that_never_answers_holds_up_no_other() -> Outcome {
	let guild = Guild::start(1).await?;
	let (dead, live) = (Receiver::start().await?, Receiver::start().await?);
	dead.late_ms.store(60_000, Relaxed);
	connect(&guild, &dead, 150).await?;
	until("many attempts hang", 20, async || Ok((dead.arrivals().len() >= 150).then_some(()))).await?;
	let office = Office::open(&guild, &live, 1, 1).await?;
	for _ in 0..20 {
		let before = live.arrivals().len();
		office.assign(0).await?;
		let sent = async || Ok((live.arrivals().len() > before).then_some(()));
		until("the other receiver hears of it", 3, sent).await?;
		tokio::time::sleep(Duration::from_millis(500)).await;
	}
	guild.clean().await
}

/// Whoever runs Guild sees that a receiver fails. The metric does not say which one it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_metric_counts_the_pushes_that_got_no_answer() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	let count = async |result: &str| {
		let page = reqwest::get(&guild.replicas[0].metrics).await?.text().await?;
		assert!(!page.contains("wsp_") && !page.contains("rtm_"), "{page}");
		let start = format!("guild_pushes_total{{result=\"{result}\"}} ");
		let count = page.lines().find_map(|line| line.strip_prefix(&start)?.parse::<u64>().ok());
		Outcome::Ok(count.ok_or(format!("no {start} in\n{page}"))?)
	};
	assert_eq!((count("accepted").await?, count("refused").await?, count("no_answer").await?), (0, 0, 0));
	let delivery = Delivery::Push { url: "https://receiver.invalid/events".into(), max_batch: None };
	let callers = [nyxid.person("alice"), nyxid.access_for("runner", "svc")].map(|token| client(&guild.url, &token));
	let _office = Office::open_as(callers, delivery, 1, 1).await?;
	until("a second attempt", 20, async || Ok((count("no_answer").await? > 1).then_some(()))).await?;
	assert_eq!((count("accepted").await?, count("refused").await?), (0, 0));
	guild.clean().await
}
