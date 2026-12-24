//! Transactions that outlive what they belong to. MongoDB keeps one that nobody ends for up to one and a half
//! times `transactionLifetimeLimitSeconds`. The database that other tests share has a low limit, so that they
//! need not wait. These have their own one with the default.

mod support;

use std::time::{Duration, Instant};

use guild_client::{
	Held,
	contract::{
		common::PageQuery,
		erasure::{CreateErasure, ErasureState},
		inbox::AuditRecord,
		org::{PutMember, Role},
		runtime::Delivery,
		work::{Heartbeat, RunState, WorkItemQuery},
	},
};
use mongodb::bson::{Document, doc};
use support::*;

/// By the default of 60 seconds. MongoDB looks for old transactions every 30.
const LONGEST: Duration = Duration::from_secs(95);

/// A MongoDB with the default limit, and replicas that use it.
async fn start(replicas: usize) -> Outcome<(OwnMongo, Guild)> {
	let mongodb = OwnMongo::start().await?;
	let name = "transactionLifetimeLimitSeconds";
	let limit = mongodb.admin().await?.run_command(doc! { "getParameter": 1, name: 1 }).await?;
	assert_eq!(limit.get_i32(name)?, 60);
	let guild = Guild::with(replicas, vec![("GUILD_MONGODB_URL", mongodb.url.clone())]).await?;
	Ok((mongodb, guild))
}

async fn office(replica: &str) -> Outcome<Office> {
	let callers = [client(replica, "dev-person-alice"), client(replica, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, 1, 9).await
}

/// The network can hold a commit back while its replica is long gone.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_outlasts_every_transaction_from_before_it() -> Outcome {
	let (_mongodb, guild) = start(1).await?;
	let (office, root) = (office(&guild.url).await?, client(&guild.url, "dev-person-root"));
	let (id, all) = (&office.workspace.id, PageQuery { limit: Some(200), cursor: None });
	office.person.put_member(id, "zanzibar", &PutMember { role: Role::Member, display_name: "Z".into() }).await?;
	office.person.remove_member(id, "zanzibar").await?;

	let audit = guild.data().await?.collection::<Document>("audit");
	let names_them = |record: &AuditRecord| record.target == "zanzibar";
	let records = async || Outcome::Ok(office.person.list_audit(id, &all).await?.items);
	let record = records().await?.into_iter().find(names_them).ok_or("a record names them")?;
	// As if the request that writes this record had not ended yet.
	let key = doc! { "_id": record.id.as_str() };
	let late = audit.find_one_and_delete(key).await?.ok_or("the record is stored")?;
	let mut session = audit.client().start_session().await?;
	session.start_transaction().await?;
	audit.insert_one(late).session(&mut session).await?;

	let begun = Instant::now();
	let wanted = CreateErasure {
		workspace_id: id.clone(),
		member: "zanzibar".into(),
		erase_text: false,
		erase_workspace: false,
		new_owner: None,
	};
	let erasure = root.create_erasure(&wanted, &random()).await?;
	tokio::time::sleep(Duration::from_secs(45)).await;
	session.commit_transaction().await?;
	until("the erasure is done", 180, async || {
		Ok((root.get_erasure(&erasure.id).await?.state == ErasureState::Done).then_some(()))
	})
	.await?;
	println!("done after {:?}", begun.elapsed());
	assert!(!records().await?.iter().any(names_them), "a record names them again");
	guild.clean().await
}

/// All replicas share the record of outages. While nobody can write it, no run ends, and the live ones go on.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_on_the_record_of_outages_costs_no_live_worker_its_run() -> Outcome {
	let (_mongodb, guild) = start(2).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 2, 9).await?;
	let id = &office.workspace.id;
	let mut runs = vec![];
	for agent in 0..2 {
		let item = office.assign(agent).await?;
		let run = office.worker(agent).claim_work_item(id, &item.id, &claim(Some(30)), &random()).await?;
		runs.push(Held::from(&run));
	}
	let state = async |n: usize| {
		let found = guild.all("runs").await?.into_iter().find(|doc| doc["run"]["id"] == runs[n].run_id.as_str());
		Outcome::Ok(found.ok_or("the run is stored")?["run"]["state"].take())
	};
	let outages = guild.data().await?.collection::<Document>("outages");
	let mut session = outages.client().start_session().await?;
	until("this transaction has the record", 10, async || {
		session.start_transaction().await?;
		let held = outages.update_one(doc! {}, doc! { "$set": { "other": 1 } }).session(&mut session).await;
		if held.is_err() {
			session.abort_transaction().await?;
		}
		Ok(held.is_ok().then_some(()))
	})
	.await?;
	let begun = Instant::now();
	let mut beat = tokio::time::interval(Duration::from_secs(5));
	while guild.logged("an outage was recorded") == 0 {
		beat.tick().await;
		assert!(begun.elapsed() < LONGEST, "still locked after {:?}", begun.elapsed());
		let run = office.worker(0).heartbeat_run(&runs[0], &Heartbeat::default()).await?;
		assert_eq!(run.state, RunState::Active);
	}
	println!("locked for {:?}", begun.elapsed());
	until("the dead worker's run ends", 60, async || {
		beat.tick().await;
		office.worker(0).heartbeat_run(&runs[0], &Heartbeat::default()).await?;
		Ok((state(1).await? == "expired").then_some(()))
	})
	.await?;
	println!("the dead run ended after {:?}", begun.elapsed());
	assert_eq!(state(0).await?, "active");
	drop(session);
	guild.clean().await
}

/// MongoDB does not end a transaction when its connection closes. So what it wrote stays locked for a while.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_that_dies_in_a_transaction_holds_up_only_what_it_wrote() -> Outcome {
	let (mongodb, mut guild) = start(0).await?;
	let hello = mongodb.admin().await?.run_command(doc! { "hello": 1 }).await?;
	let port = hello.get_str("primary")?.rsplit(':').next().ok_or("no port")?.parse()?;
	let line = Line::to(port).await?;
	let through = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let direct = std::mem::replace(&mut guild.settings, vec![("GUILD_MONGODB_URL", through)]);
	guild.add().await?;
	guild.settings = direct;
	guild.add().await?;
	let alive = guild.replicas[1].url.clone();
	let (held, free) = (office(&alive).await?, office(&alive).await?);

	line.slow(Duration::from_millis(300));
	let (task, key) = (held.task(0), random());
	let dying = client(&guild.replicas[0].url, "dev-person-alice");
	let (workspace, body, same) = (held.workspace.id.clone(), task.clone(), key.clone());
	let request = tokio::spawn(async move { dying.create_work_item(&workspace, &body, &same).await });
	let workspaces = guild.data().await?.collection::<Document>("workspaces");
	until("the replica wrote and did not commit", 20, async || {
		let mut probe = workspaces.client().start_session().await?;
		probe.start_transaction().await?;
		let found = doc! { "_id": held.workspace.id.as_str() };
		let locked =
			workspaces.update_one(found, doc! { "$inc": { "held": 1_i64 } }).session(&mut probe).await.is_err();
		probe.abort_transaction().await?;
		Ok(locked.then_some(()))
	})
	.await?;
	guild.replicas[0].kill().await;
	let died = Instant::now();
	request.await?.unwrap_err();

	// Everyone else works on.
	for _ in 0..5 {
		let begun = Instant::now();
		free.assign(0).await?;
		assert!(begun.elapsed() < Duration::from_secs(5), "another workspace waited {:?}", begun.elapsed());
	}
	let all = WorkItemQuery::default();
	assert!(held.person.list_work_items(&held.workspace.id, &all).await?.items.is_empty(), "reading works");
	let made = until("the workspace takes changes again", LONGEST.as_secs(), async || {
		match held.person.create_work_item(&held.workspace.id, &task, &key).await {
			Ok(made) => Ok(Some(made)),
			Err(error) if error.repeat().is_some() => Ok(None),
			Err(error) => Err(error.into()),
		}
	})
	.await?;
	println!("locked for {:?}", died.elapsed());
	assert!(died.elapsed() > Duration::from_secs(3), "nothing was locked");
	let items = held.person.list_work_items(&held.workspace.id, &all).await?.items;
	assert_eq!(items.iter().map(|item| &item.id).collect::<Vec<_>>(), [&made.id]);
	held.assign(0).await?;
	check_records(&guild).await?;
	guild.clean().await
}

/// A lock on a run can outlast its lease. Its worker could send no heartbeat then, so it gets the next word.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_on_a_run_costs_a_live_worker_nothing() -> Outcome {
	let (_mongodb, guild) = start(2).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 8, 1).await?;
	let id = &office.workspace.id;
	let mut held = vec![];
	for agent in 0..8 {
		let item = office.assign(agent).await?;
		let run = office.worker(agent).claim_work_item(id, &item.id, &claim(Some(30)), &random()).await?;
		held.push(Held::from(&run));
	}
	let runs = guild.data().await?.collection::<Document>("runs");
	let mut session = runs.client().start_session().await?;
	session.start_transaction().await?;
	runs.update_many(doc! {}, doc! { "$set": { "other": 1 } }).session(&mut session).await?;
	let begun = Instant::now();
	let beats = held.iter().enumerate().skip(1).map(async |(agent, run)| {
		let worker = office.worker(agent);
		until("a heartbeat is stored", LONGEST.as_secs(), async || {
			match worker.heartbeat_run(run, &Heartbeat::default()).await {
				Ok(run) => Ok(Some(run.state)),
				Err(error) if error.repeat().is_some() => {
					tokio::time::sleep(Duration::from_secs(5)).await;
					Ok(None)
				}
				Err(error) => Err(error.into()),
			}
		})
		.await
	});
	let states = futures_util::future::try_join_all(beats).await?;
	assert!(states.iter().all(|state| *state == RunState::Active));
	assert!(begun.elapsed() > Duration::from_secs(40), "the lock ended before the leases");
	// Nobody speaks for the first run.
	until("the dead worker's run ends", 30, async || {
		let states = guild.all("runs").await?.into_iter().filter(|doc| doc["run"]["state"] == "expired");
		Ok((states.count() == 1).then_some(()))
	})
	.await?;
	guild.clean().await
}
