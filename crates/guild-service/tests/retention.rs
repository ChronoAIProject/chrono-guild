//! What Guild deletes when it is a year old, what goes sooner, and what stays longer.

mod support;

use std::{
	sync::atomic::{AtomicBool, Ordering::Relaxed},
	time::Duration,
};

use guild_client::{
	Client, Heard, Held,
	contract::{
		common::*,
		error::ErrorCode,
		event::{EventBody, EventsGone},
		inbox::*,
		operation::{EventQuery, StreamQuery},
		runtime::*,
		work::Heartbeat,
	},
};
use mongodb::bson::{Document, doc};
use serde_json::json;
use support::*;

const YEAR: i64 = 365;
const MONTH: i64 = 30;

fn at(position: u64) -> Sequence {
	Sequence::new(position).unwrap()
}

async fn newest(guild: &Guild) -> Outcome<u64> {
	Ok(guild.all("workspaces").await?[0]["sequence"].as_u64().ok_or("no sequence")?)
}

/// The positions that are still stored.
async fn stored(guild: &Guild) -> Outcome<Vec<u64>> {
	let events = guild.all("events").await?;
	Ok(events.iter().map(|doc| doc["event"]["sequence"].as_str().unwrap().parse().unwrap()).collect())
}

/// A replica looks for old events when it starts.
async fn restart(guild: &mut Guild) -> Outcome {
	for mut replica in std::mem::take(&mut guild.replicas) {
		replica.stop().await?;
		until("the replica ends", 20, async || Ok(replica.ended().then_some(()))).await?;
	}
	guild.add().await
}

async fn first_is(guild: &Guild, first: u64) -> Outcome {
	until("old events are deleted", 20, async || Ok((stored(guild).await?.first() == Some(&first)).then_some(()))).await
}

async fn entries(office: &Office) -> Outcome<Vec<InboxEntry>> {
	let entries = office.person.list_inbox(&InboxQuery::default()).await?.items;
	Ok(entries.into_iter().filter(|entry| entry.reason == InboxReason::EventsHeld).collect())
}

async fn open(guild: &Guild) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, 1, 9).await
}

async fn skip_to(office: &Office, position: u64) -> Result<Connection, guild_client::Error> {
	let seek = SeekConnection { acknowledged: at(position) };
	office.person.seek_connection(&office.workspace.id, &office.runtime_id, &seek, &random()).await
}

fn after(position: u64) -> EventQuery {
	EventQuery { after: Some(at(position)), ..Default::default() }
}

fn onwards(position: u64) -> StreamQuery {
	StreamQuery { after: Some(at(position)), ..Default::default() }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reader_of_deleted_events_is_told_to_read_again() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let id = &office.workspace.id;
	// More than one step takes.
	for _ in 0..110 {
		office.assign(0).await?;
	}
	let last = newest(&guild).await?;
	assert!(last > 215, "{last}");
	skip_to(&office, last).await?;
	guild.age_events(&office.workspace.id, 1..=210, YEAR + 1).await?;
	guild.age_events(&office.workspace.id, 211..=211, YEAR - 1).await?;
	restart(&mut guild).await?;
	first_is(&guild, 211).await?;
	assert_eq!(stored(&guild).await?, (211..=last).collect::<Vec<_>>());

	let alice = client(&guild.replicas[0].url, "dev-person-alice");
	let gone = EventsGone { oldest: at(210), newest: at(last) };
	for position in [0, 209] {
		let refused = alice.list_events(id, &after(position)).await.unwrap_err();
		assert_eq!((refused.code(), refused.events_gone()), (Some(ErrorCode::EventsGone), Some(gone)));
		assert_eq!(refused.repeat(), None);
		let refused = skip_to(&open_again(&office, &alice), position).await.unwrap_err();
		assert_eq!(refused.events_gone(), Some(gone));
	}
	assert_eq!(alice.list_events(id, &after(210)).await?.items[0].sequence, at(211));
	assert_eq!(alice.list_events(id, &EventQuery::default()).await?.items[0].sequence, at(211));
	assert_eq!(alice.list_events(id, &after(last)).await?.items, []);

	// The client goes on by itself, and says first that something is missing.
	let mut stream = alice.stream_events(id, &onwards(100)).await?;
	assert_eq!(stream.next().await?, Some(Heard::ReadAgain { from: at(last) }));
	open_again(&office, &alice).assign(0).await?;
	assert_eq!(next(&mut stream, 10).await?.ok_or("closed")?.sequence, at(last + 1));
	let mut stream = alice.stream_events(id, &onwards(210)).await?;
	assert_eq!(next(&mut stream, 10).await?.ok_or("closed")?.sequence, at(211));
	// Not every client is this one.
	let raw = reqwest::Client::new().get(format!("{}/v1/workspaces/{id}/events/stream", guild.replicas[0].url));
	let raw = raw.bearer_auth("dev-person-alice").header("last-event-id", format!("{:019}", 209)).send().await?;
	assert_eq!(raw.status(), 410);
	guild.clean().await
}

/// The same office, for a caller at another address.
fn open_again(office: &Office, person: &Client) -> Office {
	Office {
		person: person.clone(),
		runtime: office.runtime.clone(),
		workspace: office.workspace.clone(),
		runtime_id: office.runtime_id.clone(),
		secret: office.secret.clone(),
		agents: office.agents.clone(),
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connected_runtime_keeps_its_events_until_an_admin_lets_go() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 9).await?;
	settled(&guild, &office).await?;
	receiver.accepts.store(false, Relaxed);
	let received = newest(&guild).await?;
	office.assign(0).await?;
	let last = newest(&guild).await?;
	guild.age_events(&office.workspace.id, 1..=last, YEAR + 1).await?;
	restart(&mut guild).await?;
	first_is(&guild, received + 1).await?;
	until("the entry", 10, async || Ok((!entries(&office).await?.is_empty()).then_some(()))).await?;

	// It is said once, and what is held stays.
	restart(&mut guild).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	let told = entries(&office).await?;
	assert_eq!(told.len(), 1, "{told:?}");
	assert_eq!(told[0].runtime_id.as_ref(), Some(&office.runtime_id));
	assert_eq!(stored(&guild).await?[0], received + 1);

	office.person.remove_connection(&office.workspace.id, &office.runtime_id).await?;
	let audit = office.person.list_audit(&office.workspace.id, &PageQuery::default()).await?.items;
	assert_eq!(
		(&*audit[0].operation, &audit[0].fields[..]),
		("removeConnection", &["connected".into(), "acknowledged".into()][..])
	);
	restart(&mut guild).await?;
	first_is(&guild, last + 1).await?;
	// It still learns that it was disconnected.
	receiver.accepts.store(true, Relaxed);
	let known = async || {
		let attempts = receiver.attempts(&office.secret)?;
		let mut read = attempts.iter().filter(|(_, _, accepted)| *accepted);
		Ok(read.any(|(_, body, _)| String::from_utf8_lossy(body).contains("\"connected\":false")).then_some(()))
	};
	until("it hears of the disconnection", 60, known).await?;
	guild.clean().await
}

/// Lets an agent report progress on new work. Returns the position of that event.
async fn progress(guild: &Guild, office: &Office) -> Outcome<u64> {
	let item = office.assign(0).await?;
	let worker = office.worker(0);
	let run = Held::from(&worker.claim_work_item(&office.workspace.id, &item.id, &claim(Some(600)), &random()).await?);
	worker.heartbeat_run(&run, &Heartbeat { progress: Some("half".into()), ..Default::default() }).await?;
	let kind = EventQuery { kind: Some("run.progressed".into()), ..Default::default() };
	let events = office.person.list_events(&office.workspace.id, &kind).await?.items;
	let last = events.last().ok_or("no progress")?.sequence.get();
	assert_eq!(newest(guild).await?, last);
	Ok(last)
}

#[tokio::test(flavor = "multi_thread")]
async fn old_progress_goes_first_and_leaves_no_doubt_about_the_rest() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let id = &office.workspace.id;
	let (old, waits) = (progress(&guild, &office).await?, progress(&guild, &office).await?);
	let last = progress(&guild, &office).await?;
	skip_to(&office, waits - 1).await?;
	guild.age_events(id, 1..=waits, MONTH + 1).await?;
	guild.age_events(id, waits + 1..=last, MONTH - 1).await?;
	restart(&mut guild).await?;
	let but = |gone: &[u64]| (1..=last).filter(|position| !gone.contains(position)).collect::<Vec<_>>();
	let goes = async |guild: &Guild, position: u64| {
		let gone = async || Ok((!stored(guild).await?.contains(&position)).then_some(()));
		until("old progress is deleted", 20, gone).await
	};
	goes(&guild, old).await?;
	assert_eq!(stored(&guild).await?, but(&[old]), "a runtime waits for the next one");

	// Every position still works, also the one before the hole.
	let alice = client(&guild.replicas[0].url, "dev-person-alice");
	let listed = alice.list_events(id, &after(old - 1)).await?;
	assert_eq!((listed.items[0].sequence, listed.through), (at(old + 1), at(last)));
	let mut stream = alice.stream_events(id, &onwards(old - 1)).await?;
	assert_eq!(next(&mut stream, 10).await?.ok_or("closed")?.sequence, at(old + 1));
	skip_to(&open_again(&office, &alice), last).await?;
	restart(&mut guild).await?;
	goes(&guild, waits).await?;
	assert_eq!(stored(&guild).await?, but(&[old, waits]), "the last one is too young");

	// A runtime that goes back in front of the hole and stays there holds the next one, as without a hole.
	let alice = client(&guild.replicas[0].url, "dev-person-alice");
	let office = open_again(&office, &alice);
	skip_to(&office, old - 1).await?;
	guild.age_events(id, 1..=old - 1, YEAR).await?;
	guild.age_events(id, old + 1..=old + 1, YEAR).await?;
	restart(&mut guild).await?;
	first_is(&guild, old + 1).await?;
	let office = open_again(&office, &client(&guild.replicas[0].url, "dev-person-alice"));
	assert_eq!(entries(&office).await?.len(), 1, "the admins hear of it");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disconnected_stream_goes_on_with_what_is_left() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	office.assign(0).await?;
	let last = newest(&guild).await?;
	guild.age_events(&office.workspace.id, 1..=last, YEAR + 1).await?;
	office.person.remove_connection(&office.workspace.id, &office.runtime_id).await?;
	restart(&mut guild).await?;
	first_is(&guild, last + 1).await?;
	let mut stream = office.runtime.stream_runtime_events(&office.runtime_id).await?;
	assert_eq!(next(&mut stream, 10).await?.ok_or("closed")?.sequence, at(last + 1));
	loop {
		let event = next(&mut stream, 10).await?.ok_or("closed")?;
		if matches!(event.body, EventBody::ConnectionUpdated(change) if !change.connected) {
			break;
		}
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conflict_does_not_put_off_the_deletion() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let last = newest(&guild).await?;
	guild.age_events(&office.workspace.id, 1..=last, YEAR + 1).await?;
	office.person.remove_connection(&office.workspace.id, &office.runtime_id).await?;
	let data = guild.data().await?;
	let mut other = data.client().start_session().await?;
	other.start_transaction().await?;
	let first = doc! { "_id": format!("{}/{:019}", office.workspace.id, 1) };
	let change = doc! { "$set": { "other": 1 } };
	let changed = data.collection::<Document>("events").update_one(first, change).session(&mut other).await?;
	assert_eq!(changed.modified_count, 1);
	restart(&mut guild).await?;
	tokio::time::sleep(Duration::from_secs(1)).await;
	assert_eq!(stored(&guild).await?[0], 1, "it cannot be deleted yet");
	other.abort_transaction().await?;
	first_is(&guild, last + 1).await?;
	guild.clean().await
}

/// The share of a replica that crashed is still its own for 15 seconds.
#[tokio::test(flavor = "multi_thread")]
async fn a_crashed_replica_does_not_put_off_the_deletion() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let last = newest(&guild).await?;
	guild.age_events(&office.workspace.id, 1..=last, YEAR + 1).await?;
	office.person.remove_connection(&office.workspace.id, &office.runtime_id).await?;
	guild.replicas.remove(0).kill().await;
	guild.add().await?;
	let deleted = async || Ok((stored(&guild).await?.first() == Some(&(last + 1))).then_some(()));
	until("the new replica takes over and deletes", 60, deleted).await?;
	guild.clean().await
}

/// MongoDB keeps what an open transaction wrote locked for a while, and nobody can seek then.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_that_stops_in_a_deletion_leaves_nothing_locked() -> Outcome {
	let stops = futures_util::future::try_join_all((0..5).map(|_| stop_in_a_deletion())).await?;
	let stops = stops.into_iter().filter(|stopped| *stopped).count();
	assert!(stops > 0, "no replica stopped at the right moment");
	Ok(())
}

/// Returns whether the replica stopped between the deletion of an event and its commit.
async fn stop_in_a_deletion() -> Outcome<bool> {
	// Without Valkey, every replica looks at every workspace.
	let mut guild = Guild::with(1, vec![("GUILD_VALKEY_URL", String::new())]).await?;
	let office = open(&guild).await?;
	skip_to(&office, newest(&guild).await?).await?;
	guild.age_events(&office.workspace.id, 1..=1, YEAR + 1).await?;
	let data = guild.data().await?;
	let first = doc! { "_id": format!("{}/{:019}", office.workspace.id, 1) };
	let write = async || {
		let mut session = data.client().start_session().await?;
		session.start_transaction().await?;
		let events = data.collection::<Document>("events");
		let change = doc! { "$set": { "other": 1 } };
		let written = events.update_one(first.clone(), change).session(&mut session).await;
		Outcome::Ok((session, written))
	};

	// The replica cannot delete the event yet, and tries again every 5 seconds.
	let (mut session, written) = write().await?;
	written?;
	let line = Line::to(mongodb_port()).await?;
	guild.settings.push(("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port)));
	let mut other = guild.launch().await?;
	tokio::time::sleep(Duration::from_secs(1)).await;
	line.slow(Duration::from_millis(20));
	session.abort_transaction().await?;
	let deletes = async || {
		loop {
			let (mut session, written) = write().await?;
			session.abort_transaction().await?;
			match written {
				Ok(written) if written.matched_count == 1 => {}
				Ok(_) => return Outcome::Ok(false),
				Err(_) => return Ok(true),
			}
			// A look that never pauses would stop the deletion every time.
			tokio::time::sleep(Duration::from_millis(10)).await;
		}
	};
	let open = tokio::time::timeout(Duration::from_secs(60), deletes()).await??;
	line.hold(Stall::Everything);
	other.stop().await?;
	tokio::time::sleep(Duration::from_secs(1)).await;
	assert!(!open || !other.ended(), "it ended before MongoDB knew that it gives up the deletion");
	line.hold(Stall::Nothing);
	until("the replica ends", 20, async || Ok(other.ended().then_some(()))).await?;
	let seek = tokio::time::timeout(Duration::from_secs(5), skip_to(&office, 0)).await;
	match seek.map_err(|_| "a replica that has ended still keeps the position locked")? {
		Ok(_) => assert_eq!(stored(&guild).await?[0], 1),
		Err(refused) => assert_eq!(refused.code(), Some(ErrorCode::EventsGone), "{refused}"),
	}
	guild.clean().await?;
	Ok(open)
}

/// Moves the position back and forth over the first event until the event is gone, and says whether it is.
async fn go_back_and_forth(
	guild: &Guild,
	office: &Office,
	first: u64,
	last: u64,
	looked: &AtomicBool,
) -> Outcome<bool> {
	let events = guild.data().await?.collection::<Document>("events");
	let key = format!("{}/{first:019}", office.workspace.id);
	// Under many changes a seek may give up, after 10 seconds. A service that always does is broken.
	let seek = async |position: u64| {
		for _ in 0..2 {
			match skip_to(office, position).await {
				Err(error) if error.code() == Some(ErrorCode::Unavailable) => eprintln!("again: {error}"),
				done => return done,
			}
		}
		skip_to(office, position).await
	};
	for pause in (0..16).step_by(5).cycle() {
		if looked.load(Relaxed) {
			break;
		}
		match seek(first - 1).await {
			Ok(_) => {
				// A deletion that began before this must not end after it.
				tokio::time::sleep(Duration::from_millis(25)).await;
				let there = events.find_one(doc! { "_id": &key }).await?.is_some();
				assert!(there, "the runtime lost event {first}, which it went back for");
				seek(last).await?;
				tokio::time::sleep(Duration::from_millis(pause)).await;
			}
			Err(refused) => {
				assert_eq!(refused.code(), Some(ErrorCode::EventsGone), "{refused}");
				return Ok(true);
			}
		}
	}
	Ok(false)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_seek_and_a_deletion_never_pass_each_other() -> Outcome {
	const STARTS: u64 = 12;
	// Without Valkey, every replica looks at every workspace.
	let guild = Guild::with(1, vec![("GUILD_VALKEY_URL", String::new())]).await?;
	let mut races = vec![];
	for _ in 0..12 {
		let office = open(&guild).await?;
		for _ in 0..STARTS / 2 {
			office.assign(0).await?;
		}
		let workspaces = guild.all("workspaces").await?;
		let stored = workspaces.iter().find(|doc| doc["workspace"]["id"] == office.workspace.id.to_string());
		let last = stored.and_then(|doc| doc["sequence"].as_u64()).ok_or("no sequence")?;
		assert!(last > STARTS, "{last}");
		skip_to(&office, last).await?;
		guild.age_events(&office.workspace.id, 1..=1, YEAR + 1).await?;
		races.push((office, 1, last));
	}
	let mut deleted = 0;
	// A slow machine may need more starts before a deletion wins.
	for start in 0..10 * STARTS {
		if start >= STARTS && deleted > 2 {
			break;
		}
		// It looks once, as soon as it starts. If it finds a position in front of an old event, or meets a
		// change of the position, it keeps the event.
		let looked = AtomicBool::new(false);
		let look = async {
			let other = guild.launch().await;
			tokio::time::sleep(Duration::from_millis(500)).await;
			looked.store(true, Relaxed);
			other
		};
		let all = races.iter().map(|(office, first, last)| go_back_and_forth(&guild, office, *first, *last, &looked));
		let (other, gone) = tokio::join!(look, futures_util::future::join_all(all));
		let mut other: Replica = other?;
		// After a crash, what an open transaction wrote is locked until MongoDB ends it. Nobody could seek then.
		other.stop().await?;
		until("the replica ends", 20, async || Ok(other.ended().then_some(()))).await?;
		for ((office, first, _), gone) in races.iter_mut().zip(gone) {
			if gone? {
				deleted += 1;
				*first += 1;
				guild.age_events(&office.workspace.id, *first..=*first, YEAR + 1).await?;
			}
		}
	}
	assert!(deleted > 2, "{deleted}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_records_go_after_a_year() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let id = office.workspace.id.to_string();
	let audit = guild.data().await?.collection::<Document>("audit");
	let key = |days: i64| {
		let at = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * days);
		guild_service::vault::new_id::<guild_client::contract::ids::AuditId>(at).to_string()
	};
	let (old, young) = (key(YEAR + 1), key(YEAR - 1));
	for key in [&old, &young] {
		let record = json!({
			"id": key, "at": "2026-01-01T00:00:00Z", "subject": "alice", "operation": "putMember", "target": "bob",
			"request_id": "", "outcome": "allowed", "fields": [],
		});
		let body = json!({ "workspace_id": id, "record": record }).to_string();
		audit.insert_one(doc! { "_id": key, "i": { "workspace": &id }, "b": body }).await?;
	}
	restart(&mut guild).await?;
	let there = async |key: &str| Outcome::Ok(audit.find_one(doc! { "_id": key }).await?.is_some());
	until("the old record goes", 20, async || Ok((!there(&old).await?).then_some(()))).await?;
	assert!(there(&young).await?);
	guild.clean().await
}
