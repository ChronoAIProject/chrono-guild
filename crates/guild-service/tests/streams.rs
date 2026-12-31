//! Events that arrive over an open stream, on real replicas.

mod support;

use std::{
	collections::BTreeSet,
	time::{Duration, Instant},
};

use guild_client::{
	Client, Events, Heard,
	contract::{
		common::{Sequence, Timestamp, WorkspaceLimits},
		error::ErrorCode,
		event::{Event, EventBody},
		operation::{EventQuery, StreamQuery},
		org::*,
		runtime::*,
		work::CreateWorkItem,
	},
};
use support::{nyxid::NyxId, *};

/// Reads until this event has arrived, and returns all.
async fn read_to(stream: &mut Events, last: u64) -> Outcome<Vec<Event>> {
	let mut events = vec![];
	while events.last().is_none_or(|event: &Event| event.sequence.get() < last) {
		events.push(next(stream, 20).await?.ok_or("the stream closed")?);
	}
	Ok(events)
}

/// Whether the stream ends without another event.
async fn closes(stream: &mut Events, seconds: u64) -> Outcome<bool> {
	Ok(matches!(next(stream, seconds).await, Ok(None)))
}

async fn open(guild: &Guild) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, 1, 5).await
}

fn runtime(guild: &Guild, replica: usize) -> Client {
	client(&guild.replicas[replica].url, "dev-service-svc")
}

fn person(guild: &Guild, replica: usize) -> Client {
	client(&guild.replicas[replica].url, "dev-person-alice")
}

async fn newest(guild: &Guild) -> Outcome<u64> {
	Ok(guild.all("workspaces").await?[0]["sequence"].as_u64().ok_or("no sequence")?)
}

fn acknowledge(office: &Office, stream: &Events, event: &Event) -> Acknowledge {
	Acknowledge {
		stream_id: stream.stream_id().unwrap().clone(),
		workspace_id: office.workspace.id.clone(),
		through: event.sequence,
	}
}

fn offers(events: &[Event]) -> Vec<String> {
	let offered = events.iter().filter(|event| matches!(event.body, EventBody::WorkItemOffered(_)));
	offered.map(|event| event.subject.clone()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_on_one_replica_brings_what_the_other_stores() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	assert_eq!(office.secret, "", "a stream needs no signing secret");
	for (here, there) in [(0, 1), (1, 0)] {
		let mut stream = runtime(&guild, here).stream_runtime_events(&office.runtime_id).await?;
		read_to(&mut stream, newest(&guild).await?).await?;
		let mut slowest = Duration::ZERO;
		for _ in 0..20 {
			let started = Instant::now();
			let item = person(&guild, there).create_work_item(&office.workspace.id, &office.task(0), &random()).await?;
			loop {
				let event = next(&mut stream, 5).await?.ok_or("the stream closed")?;
				if matches!(&event.body, EventBody::WorkItemOffered(offer) if offer.work_item.id == item.id) {
					break;
				}
			}
			slowest = slowest.max(started.elapsed());
		}
		assert!(slowest < Duration::from_secs(1), "an offer took {slowest:?}");
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_stream_starts_after_what_was_acknowledged_and_closes_the_old_one() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let item = office.assign(0).await?;
	let mut first = runtime(&guild, 0).stream_runtime_events(&office.runtime_id).await?;
	let events = read_to(&mut first, newest(&guild).await?).await?;
	assert_eq!(offers(&events), [item.id.to_string()]);

	let mut second = runtime(&guild, 1).stream_runtime_events(&office.runtime_id).await?;
	assert!(closes(&mut first, 3).await?, "the older stream stays open");
	assert_eq!(read_to(&mut second, newest(&guild).await?).await?, events, "nothing was acknowledged");

	let last = events.last().unwrap();
	let late = office.runtime.acknowledge_events(&office.runtime_id, &acknowledge(&office, &first, last)).await;
	assert_eq!(late.unwrap_err().code(), Some(ErrorCode::InvalidState));
	let done = office.runtime.acknowledge_events(&office.runtime_id, &acknowledge(&office, &second, last)).await?;
	assert_eq!(done.acknowledged, last.sequence);
	let older = acknowledge(&office, &second, &events[0]);
	let done = office.runtime.acknowledge_events(&office.runtime_id, &older).await?;
	assert_eq!(done.acknowledged, last.sequence, "an older position changes nothing");
	let mut future = acknowledge(&office, &second, last);
	future.through = String::from("0000000000000009999").try_into()?;
	let refused = office.runtime.acknowledge_events(&office.runtime_id, &future).await;
	assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::InvalidRequest));

	let mut third = runtime(&guild, 0).stream_runtime_events(&office.runtime_id).await?;
	let item = office.assign(0).await?;
	let events = read_to(&mut third, newest(&guild).await?).await?;
	assert!(events[0].sequence > last.sequence);
	assert_eq!(offers(&events), [item.id.to_string()]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replay_repeats_the_same_events_and_no_late_acknowledgement_undoes_it() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	for _ in 0..3 {
		office.assign(0).await?;
	}
	let (id, runtime_id) = (&office.workspace.id, &office.runtime_id);
	let mut stream = runtime(&guild, 0).stream_runtime_events(runtime_id).await?;
	let events = read_to(&mut stream, newest(&guild).await?).await?;
	let last = events.last().unwrap();
	office.runtime.acknowledge_events(runtime_id, &acknowledge(&office, &stream, last)).await?;

	let start = SeekConnection { acknowledged: events[0].sequence };
	let moved = runtime(&guild, 1).seek_connection(id, runtime_id, &start, &random()).await?;
	assert_eq!(moved.acknowledged, events[0].sequence);
	let late = office.runtime.acknowledge_events(runtime_id, &acknowledge(&office, &stream, last)).await;
	assert_eq!(late.unwrap_err().code(), Some(ErrorCode::InvalidState));
	assert!(closes(&mut stream, 3).await?);
	let mut again = runtime(&guild, 1).stream_runtime_events(runtime_id).await?;
	assert_eq!(read_to(&mut again, last.sequence.get()).await?, events[1..]);
	guild.clean().await
}

/// The runtime stores what it gets and opens a new stream whenever one breaks, while replicas are killed.
#[tokio::test(flavor = "multi_thread")]
async fn killed_replicas_lose_no_event() -> Outcome {
	let mut guild = Guild::start(3).await?;
	let office = open(&guild).await?;
	let begun = newest(&guild).await?;
	let urls: Vec<String> = guild.replicas.iter().map(|replica| replica.url.clone()).collect();
	let runtime_id = office.runtime_id.clone();
	let workspace_id = office.workspace.id.clone();
	let (stop, stopped) = tokio::sync::watch::channel(0);
	let reader = tokio::spawn(async move {
		let (mut kept, mut breaks) = (Vec::<Event>::new(), 0);
		for url in urls.iter().cycle() {
			let client = client(url, "dev-service-svc");
			let Ok(mut stream) = client.stream_runtime_events(&runtime_id).await else {
				tokio::time::sleep(Duration::from_millis(50)).await;
				continue;
			};
			let mut before = 0;
			loop {
				let end = *stopped.borrow();
				if end > 0 && kept.last().is_some_and(|event| event.sequence.get() >= end) {
					return Outcome::Ok((kept, breaks));
				}
				let Ok(Some(event)) = next(&mut stream, 20).await else { break };
				assert!(event.sequence.get() > before, "one stream brought events out of order");
				before = event.sequence.get();
				if kept.iter().any(|old| old.id == event.id) {
					continue;
				}
				assert!(kept.last().is_none_or(|old| old.sequence < event.sequence), "an event came too late");
				let stream_id = stream.stream_id().unwrap().clone();
				let done = Acknowledge { stream_id, workspace_id: workspace_id.clone(), through: event.sequence };
				kept.push(event);
				if kept.len() % 5 == 0 {
					let _ = client.acknowledge_events(&runtime_id, &done).await;
				}
			}
			breaks += 1;
		}
		unreachable!()
	});
	for n in 0..60 {
		if n == 20 || n == 40 {
			guild.replicas[n / 20 - 1].kill().await;
		}
		let (key, task) = (random(), office.task(0));
		until("the work item is stored", 40, async || {
			match office.person.create_work_item(&office.workspace.id, &task, &key).await {
				Ok(_) => Ok(Some(())),
				Err(error) if error.repeat().is_some() => Ok(None),
				Err(error) => Err(error.into()),
			}
		})
		.await?;
	}
	stop.send_replace(newest(&guild).await?);
	let (kept, breaks) = reader.await??;
	assert!(breaks > 0, "no stream was on a killed replica");
	let own: BTreeSet<String> = [office.runtime_id.to_string(), office.agents[0].id.to_string()].into();
	let stored = guild.all("events").await?;
	let visible = stored.iter().filter(|doc| {
		let to = doc["visible_to"].as_array().unwrap();
		to.iter().any(|id| own.contains(id.as_str().unwrap()))
	});
	let expected: Vec<_> = visible.map(|doc| doc["event"]["id"].as_str().unwrap().to_owned()).collect();
	let kept: Vec<_> = kept.iter().map(|event| event.id.to_string()).collect();
	assert!(expected.len() as u64 > 60 && begun > 0);
	assert_eq!(kept, expected);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_stream_follows_every_change_of_rights() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let mut stream = runtime(&guild, 0).stream_runtime_events(&office.runtime_id).await?;
	read_to(&mut stream, newest(&guild).await?).await?;

	// A new agent, and an offer to it right after. The stream has seen neither before.
	for n in 0..5 {
		let name = format!("new{n}");
		let agent = office.runtime.put_agent(&office.workspace.id, &office.runtime_id, &name, &new_agent()).await?;
		let mut task = office.task(0);
		task.assignee = Some(guild_client::contract::common::Assignee::Agent(agent.id));
		let item = office.person.create_work_item(&office.workspace.id, &task, &random()).await?;
		let events = read_to(&mut stream, newest(&guild).await?).await?;
		assert_eq!(offers(&events), [item.id.to_string()]);
	}

	// A second workspace is connected while the stream is open.
	let wanted = CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Person("alice".into()),
		name: "Second".into(),
		key_prefix: format!("S{}", &random().to_uppercase()[..8]),
		spend_unit: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let second = office.person.create_workspace(&wanted, &random()).await?;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
	person(&guild, 1).put_connection(&second.id, &office.runtime_id, &scopes).await?;
	let event = next(&mut stream, 3).await?.ok_or("the stream closed")?;
	assert_eq!(event.workspaceid, second.id);
	assert!(matches!(&event.body, EventBody::ConnectionUpdated(change) if change.connected));

	// The first one disconnects the runtime. It hears of it, and of nothing after it.
	let item = office.assign(0).await?;
	office.person.remove_connection(&office.workspace.id, &office.runtime_id).await?;
	let mut events = vec![];
	loop {
		let event = next(&mut stream, 5).await?.ok_or("the stream closed")?;
		let end = matches!(&event.body, EventBody::ConnectionUpdated(change) if !change.connected);
		events.push(event);
		if end {
			break;
		}
	}
	assert_eq!(offers(&events), [item.id.to_string()]);
	let close = guild_client::contract::work::Close {
		outcome: guild_client::contract::work::CloseAs::Canceled,
		reason: String::new(),
	};
	office.person.close_work_item(&office.workspace.id, &item.id, &close, &random()).await?;
	assert!(next(&mut stream, 17).await.is_err(), "something came after the disconnection, or it came twice");

	// It is connected again and hears that, and nothing of the time between.
	let last = events.last().unwrap();
	office.runtime.acknowledge_events(&office.runtime_id, &acknowledge(&office, &stream, last)).await?;
	office.person.put_connection(&office.workspace.id, &office.runtime_id, &scopes).await?;
	let event = next(&mut stream, 5).await?.ok_or("the stream closed")?;
	assert!(matches!(&event.body, EventBody::ConnectionUpdated(change) if change.connected), "{event:?}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_follows_a_workspace_until_they_are_removed() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let id = &office.workspace.id;
	let bob = client(&guild.replicas[0].url, "dev-person-bob");
	assert_eq!(
		bob.stream_events(id, &StreamQuery::default()).await.unwrap_err().code(),
		Some(ErrorCode::NotFound),
		"a stranger learns nothing"
	);
	let viewer = PutMember::new("Bob", Role::Viewer);
	office.person.put_member(id, "bob", &viewer).await?;
	let mut now = bob.stream_events(id, &StreamQuery::default()).await?;
	let all = StreamQuery { after: Some(Default::default()), ..Default::default() };
	let mut all = bob.stream_events(id, &all).await?;
	let other = office.assign(0).await?;
	let item = office.assign(0).await?;
	let only =
		StreamQuery { after: Some(Default::default()), work_item_id: Some(item.id.clone()), ..Default::default() };
	let mut only = bob.stream_events(id, &only).await?;

	let end = newest(&guild).await?;
	let events = read_to(&mut all, end).await?;
	assert_eq!(events.iter().map(|e| e.sequence.get()).collect::<Vec<_>>(), (1..=end).collect::<Vec<_>>());
	let live = read_to(&mut now, end).await?;
	assert_eq!(live, events[events.len() - live.len()..]);
	assert_eq!(live[0].subject, other.id.as_str());
	assert!(read_to(&mut only, end).await?.iter().all(|event| event.subject == item.id.as_str()));

	// The list says the same in small steps.
	let mut query = EventQuery { limit: Some(3), ..Default::default() };
	let mut listed = vec![];
	loop {
		let slice = bob.list_events(id, &query).await?;
		listed.extend(slice.items);
		query.after = Some(slice.through);
		if !slice.more {
			break;
		}
	}
	assert_eq!(listed, events);

	office.person.remove_member(id, "bob").await?;
	office.assign(0).await?;
	assert!(closes(&mut now, 5).await?, "an event came after the removal");
	guild.clean().await
}

/// A browser sends the id of the last event it saw.
#[tokio::test(flavor = "multi_thread")]
async fn a_browser_goes_on_where_it_was() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let url = format!("{}/v1/workspaces/{}/events/stream", guild.replicas[0].url, office.workspace.id);
	let get = |last: &str| {
		let request = reqwest::Client::new().get(&url).bearer_auth("dev-person-alice");
		request.header("last-event-id", last).send()
	};
	let mut answer = get("0000000000000000002").await?;
	assert_eq!(answer.headers()["content-type"], "text/event-stream");
	let mut text = String::new();
	while !text.contains("data: ") {
		text.push_str(std::str::from_utf8(&answer.chunk().await?.ok_or("it closed")?)?);
	}
	let first = text.split("\n\n").find(|message| message.contains("data: ")).unwrap();
	assert!(first.starts_with("id: 0000000000000000003\nevent: "), "{first}");
	for bad in ["evt_1", "0000000000000099999"] {
		assert_eq!(get(bad).await?.status(), 400, "{bad}");
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_go_on_without_valkey() -> Outcome {
	let valkey = OwnValkey::start().await?;
	let guild = Guild::with(2, vec![("GUILD_VALKEY_URL", valkey.url.clone())]).await?;
	let office = open(&guild).await?;
	let mut stream = runtime(&guild, 0).stream_runtime_events(&office.runtime_id).await?;
	read_to(&mut stream, newest(&guild).await?).await?;
	let mut made = vec![];
	let mut waits = vec![];
	for step in 0..12 {
		match step {
			2 => valkey.stop().await?,
			8 => valkey.start_again().await?,
			_ => {}
		}
		let item = person(&guild, 1).create_work_item(&office.workspace.id, &office.task(0), &random()).await?;
		let started = Instant::now();
		let events = read_to(&mut stream, newest(&guild).await?).await?;
		waits.push(started.elapsed());
		made.push((item.id.to_string(), offers(&events)));
	}
	println!("without Valkey: {waits:?}");
	assert!(made.iter().all(|(id, offered)| offered == std::slice::from_ref(id)), "{made:?}");
	// When Valkey comes back, one signal can be missed. The stream then looks by itself after 5 seconds.
	assert!(waits.iter().all(|wait| *wait < Duration::from_secs(10)), "{waits:?}");
	assert!(waits[2..8].iter().all(|wait| *wait < Duration::from_secs(5)), "{waits:?}");
	guild.clean().await
}

/// Both keep what they store themselves in memory, and take the rest from the database. So no order of
/// commits and signals, no lost signal and no new replica may lose, repeat or swap an event.
#[tokio::test(flavor = "multi_thread")]
async fn replicas_that_write_at_once_give_every_stream_all_events_in_order() -> Outcome {
	let mut guild = Guild::start(0).await?;
	let mut cache = vec![];
	for _ in 0..2 {
		let line = Line::to(valkey_port()).await?;
		guild.settings = vec![("GUILD_VALKEY_URL", format!("rediss://localhost:{}", line.port))];
		guild.add().await?;
		cache.push(line);
	}
	let office = Office::open_as(
		[client(&guild.replicas[0].url, "dev-person-alice"), client(&guild.replicas[1].url, "dev-service-svc")],
		Delivery::Stream,
		1,
		5,
	)
	.await?;
	let id = &office.workspace.id;
	let open = async |replica: usize, after: u64| {
		let query = StreamQuery { after: Sequence::new(after), ..Default::default() };
		Outcome::Ok((person(&guild, replica).stream_events(id, &query).await?, after))
	};
	let mut streams = vec![open(0, 0).await?, open(0, 0).await?, open(1, 0).await?, open(1, 0).await?];
	for phase in ["both hear", "one hears nothing", "it hears again"] {
		cache[1].hold(if phase == "one hears nothing" { Stall::Everything } else { Stall::Nothing });
		let mut writers = tokio::task::JoinSet::new();
		for writer in 0..8 {
			let (person, id, task) = (person(&guild, writer % 2), id.clone(), office.task(0));
			writers.spawn(async move {
				for _ in 0..10 {
					person.create_work_item(&id, &task, &random()).await.map_err(|e| e.to_string())?;
				}
				Ok::<_, String>(())
			});
		}
		while let Some(done) = writers.join_next().await {
			done??;
		}
		// Someone who comes later, and starts where the first ones are.
		streams.push(open(0, streams[0].1).await?);
		streams.push(open(1, 0).await?);
		let last = newest(&guild).await?;
		let mut stored = guild.all("events").await?;
		stored.sort_by_key(|doc| doc["event"]["sequence"].as_str().map(str::to_owned));
		assert_eq!(stored.len() as u64, last);
		for (n, (stream, from)) in streams.iter_mut().enumerate() {
			let events = read_to(stream, last).await?;
			let sequences: Vec<_> = events.iter().map(|event| event.sequence.get()).collect();
			assert_eq!(sequences, (*from + 1..=last).collect::<Vec<_>>(), "stream {n} while {phase}");
			let same = |(event, doc): (&Event, &serde_json::Value)| doc["event"]["id"] == event.id.as_str();
			assert!(events.iter().zip(&stored[*from as usize..]).all(same), "stream {n} while {phase}");
			*from = last;
		}
	}
	drop(streams);

	guild.replicas[1].crash().await?;
	guild.add().await?;
	let last = newest(&guild).await?;
	let query = StreamQuery { after: Sequence::new(last - 10), ..Default::default() };
	let mut stream = person(&guild, 2).stream_events(id, &query).await?;
	for n in 0..10 {
		person(&guild, n % 2 * 2).create_work_item(id, &office.task(0), &random()).await?;
	}
	let now = newest(&guild).await?;
	let sequences: Vec<_> = read_to(&mut stream, now).await?.iter().map(|event| event.sequence.get()).collect();
	assert_eq!(sequences, (last - 9..=now).collect::<Vec<_>>(), "on a replica that has just started");
	guild.clean().await
}

/// How often the database was asked for events.
async fn reads_of_events(guild: &Guild) -> Outcome<i64> {
	let top = guild.data().await?.client().database("admin").run_command(mongodb::bson::doc! { "top": 1 }).await?;
	let events = top.get_document("totals")?.get_document(format!("{}.events", guild.database))?;
	let count = |kind| events.get_document(kind).and_then(|k| k.get_i32("count").map(i64::from));
	Ok(count("queries")? + count("getmore")?)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_does_not_read_what_it_has_just_stored() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let mut stream = person(&guild, 0).stream_events(&office.workspace.id, &StreamQuery::default()).await?;
	// It reads from the database once, and then it follows.
	let first = office.assign(0).await?;
	while next(&mut stream, 5).await?.ok_or("the stream closed")?.subject != first.id.to_string() {}
	let before = reads_of_events(&guild).await?;
	for _ in 0..60 {
		let item = office.assign(0).await?;
		while next(&mut stream, 5).await?.ok_or("the stream closed")?.subject != item.id.to_string() {}
	}
	let reads = reads_of_events(&guild).await? - before;
	// It looks by itself every 5 seconds. With one read for each event it would be 60, and 120 with its signal.
	println!("{reads} reads for 60 changes");
	assert!(reads < 30, "{reads} reads for 60 changes");
	guild.clean().await
}

/// Only the replica that stores the event has lost Valkey. The one with the stream cannot know that a
/// signal is missing. The same happens for a moment when Valkey comes back. It looks by itself every 5
/// seconds, and without that the event would never come. The rest of the time is for a slow machine.
#[tokio::test(flavor = "multi_thread")]
async fn a_signal_that_was_never_sent_delays_an_event_by_seconds() -> Outcome {
	let line = Line::to(valkey_port()).await?;
	let mut guild = Guild::start(0).await?;
	guild.settings.push(("GUILD_LOG", "warn,guild_service::streams=debug".into()));
	guild.add().await?;
	guild.settings.push(("GUILD_VALKEY_URL", format!("rediss://localhost:{}", line.port)));
	guild.add().await?;
	let office = open(&guild).await?;
	let mut stream = runtime(&guild, 0).stream_runtime_events(&office.runtime_id).await?;
	read_to(&mut stream, newest(&guild).await?).await?;
	line.set(false);
	for _ in 0..3 {
		person(&guild, 1).create_work_item(&office.workspace.id, &office.task(0), &random()).await?;
		let started = Instant::now();
		read_to(&mut stream, newest(&guild).await?).await?;
		assert!(started.elapsed() < Duration::from_secs(15), "{:?}", started.elapsed());
	}
	guild.clean().await
}

/// Many workspaces can have news at the same moment, and the signal for each takes a round trip to Valkey.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_does_not_wait_for_the_signals_of_others() -> Outcome {
	const OTHERS: usize = 200;
	let (line, database) = (Line::to(valkey_port()).await?, Line::to(mongodb_port()).await?);
	let mut guild = Guild::start(0).await?;
	guild.settings.push(("GUILD_LOG", "warn,guild_valkey=info".into()));
	guild.add().await?;
	guild.settings.push(("GUILD_VALKEY_URL", format!("rediss://localhost:{}", line.port)));
	guild.settings.push(("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", database.port)));
	guild.add().await?;
	let far = guild.replicas[1].url.clone();
	let others = (0..OTHERS).map(async |n| {
		let person = client(&far, &format!("dev-person-other{n}"));
		let wanted = CreateWorkspace {
			organization_access: None,
			questions_to_people: None,
			owner: Owner::Person(format!("other{n}")),
			name: "Other".into(),
			key_prefix: "OTHER".into(),
			spend_unit: None,
			limits: WorkspaceLimits::default(),
			external_id: None,
			extensions: Default::default(),
		};
		person.create_workspace(&wanted, &random()).await.map(|made| (person, made.id))
	});
	let others = few_at_a_time(others).await?;
	// Signals go out in the order of the ids, and the newest workspace comes last.
	let office = open(&guild).await?;
	let mut stream = runtime(&guild, 0).stream_runtime_events(&office.runtime_id).await?;
	for round in 1..=5 {
		// A replica that has stopped asking Valkey sends no signals, and then the event comes late in any case.
		let away = || guild.logged("Valkey does not answer");
		let before = until("both replicas ask Valkey", 20, async || {
			let before = away();
			Ok((guild.logged("Valkey answers again") >= before).then_some(before))
		})
		.await?;
		// Every request counts in Valkey first, which may take less time than a signal. So all of them count while
		// the line is fast, one after the other, and then wait for the database. After that only signals use the line.
		database.hold(Stall::Commits);
		let counting = Duration::from_secs(round);
		let go = async {
			tokio::time::sleep(counting * 5 / 4).await;
			line.slow(Duration::from_millis(10));
			database.hold(Stall::Nothing);
			Outcome::Ok(())
		};
		let task = &CreateWorkItem { assignee: None, ..office.task(0) };
		let busy = async {
			let busy = others.iter().zip(0..).map(async |((person, id), n)| {
				tokio::time::sleep(counting * n / OTHERS as u32).await;
				person.create_work_item(id, task, &random()).await
			});
			Outcome::Ok(futures_util::future::try_join_all(busy).await?)
		};
		let ours = async {
			tokio::time::sleep(counting).await;
			let item = person(&guild, 1).create_work_item(&office.workspace.id, &office.task(0), &random()).await?;
			let stored = Instant::now();
			while next(&mut stream, 20).await?.ok_or("the stream closed")?.subject != item.id.to_string() {}
			Outcome::Ok(stored.elapsed())
		};
		let ((), _, took) = futures_util::future::try_join3(go, busy, ours).await?;
		line.slow(Duration::ZERO);
		// If one stopped asking, the try says nothing. The next one gives the counts more time.
		if away() == before {
			// One after the other, the signals of the others take 4 seconds.
			assert!(took < Duration::from_secs(1), "the event took {took:?}");
			return guild.clean().await;
		}
	}
	Err("Valkey seemed to be away in every try".into())
}

/// Only a token that NyxID still confirms keeps a stream open, and only until it expires.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_ends_with_the_token() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	guild.add().await?;
	let callers = [client(&guild.url, &nyxid.person("alice")), client(&guild.url, &nyxid.access_for("runner", "svc"))];
	let office = Office::open_as(callers, Delivery::Stream, 1, 5).await?;
	let id = &office.workspace.id;

	let mut claims = NyxId::claims(Some("board"), "alice");
	claims["exp"] = (jiff::Timestamp::now().as_second() + 4).into();
	let short = client(&guild.replicas[0].url, &nyxid.sign(&claims));
	let mut stream = short.stream_events(id, &StreamQuery::default()).await?;
	let started = Instant::now();
	assert!(closes(&mut stream, 6).await?);
	assert!(started.elapsed() > Duration::from_secs(2));

	let token = nyxid.person("alice");
	let mut stream = client(&guild.replicas[1].url, &token).stream_events(id, &StreamQuery::default()).await?;
	office.assign(0).await?;
	read_to(&mut stream, newest(&guild).await?).await?;
	nyxid.revoke_token(&token);
	let told = nyxid.tell(&guild.url, "user.tokens_revoked", serde_json::json!({ "user_id": "alice" })).await?;
	assert_eq!(told, 204);
	tokio::time::sleep(Duration::from_secs(5)).await;
	office.runtime.put_agent(id, &office.runtime_id, "late", &new_agent()).await?;
	assert!(closes(&mut stream, 5).await?, "an event came after the token was withdrawn");
	guild.clean().await
}

fn new_agent() -> PutAgent {
	PutAgent {
		name: "new".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: None,
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: None,
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	}
}

/// After the delay the next replica takes over the stream.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_that_stops_closes_its_streams() -> Outcome {
	let mut guild = Guild::with(2, vec![("GUILD_STOP_DELAY_SECONDS", "1".into())]).await?;
	let office = open(&guild).await?;
	let mut stream = runtime(&guild, 0).stream_runtime_events(&office.runtime_id).await?;
	read_to(&mut stream, newest(&guild).await?).await?;
	guild.replicas[0].stop().await?;
	assert!(closes(&mut stream, 2).await?);
	assert_eq!(guild.replicas[0].readiness().await?.0, 503);
	let item = office.assign(0).await?;
	let mut stream = runtime(&guild, 1).stream_runtime_events(&office.runtime_id).await?;
	assert_eq!(offers(&read_to(&mut stream, newest(&guild).await?).await?), [item.id.to_string()]);
	let again = runtime(&guild, 0).stream_runtime_events(&office.runtime_id).await;
	let error = again.err().ok_or("the stopping replica opened another stream")?;
	assert_eq!(error.status(), Some(reqwest::StatusCode::SERVICE_UNAVAILABLE));
	assert!(error.repeat().is_some_and(|wait| !wait.is_zero()));
	runtime(&guild, 1).confirm_stream(&office.runtime_id, stream.stream_id().unwrap()).await?;
	let replica = &mut guild.replicas[0];
	until("the process ends", 20, async || Ok(replica.ended().then_some(()))).await?;
	guild.clean().await
}

/// A replay of pushes starts while an attempt still runs. No two attempts are open at once, and the
/// answer to the old one moves nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_of_pushes_waits_for_the_running_attempt() -> Outcome {
	// Without Valkey both replicas send, and only the record in the database keeps them apart.
	let guild = Guild::with(2, vec![("GUILD_VALKEY_URL", String::new())]).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 5).await?;
	office.assign(0).await?;
	settled(&guild, &office).await?;
	let before = receiver.attempts(&office.secret)?.len();
	receiver.late_ms.store(2000, std::sync::atomic::Ordering::Relaxed);
	office.assign(0).await?;
	until("an attempt runs", 5, async || Ok((receiver.arrivals().len() > before).then_some(()))).await?;
	let start = SeekConnection { acknowledged: Default::default() };
	office.runtime.seek_connection(&office.workspace.id, &office.runtime_id, &start, &random()).await?;
	// Each replica gets a reason to look for something to send.
	for replica in 0..2 {
		person(&guild, replica).create_work_item(&office.workspace.id, &office.task(0), &random()).await?;
	}
	until("the replay arrives", 10, async || Ok((receiver.arrivals().len() > before + 1).then_some(()))).await?;
	receiver.late_ms.store(0, std::sync::atomic::Ordering::Relaxed);
	settled(&guild, &office).await?;
	let arrivals = receiver.arrivals();
	let apart = arrivals[before + 1].as_millisecond() - arrivals[before].as_millisecond();
	assert!((1950..5000).contains(&apart), "{apart} ms");
	let attempts = receiver.attempts(&office.secret)?;
	let first = delivered(&attempts[..=before]);
	assert_eq!(delivered(&attempts[before + 1..])[..first.len()], first);
	assert_ne!(attempts[before].0.delivery_id, attempts[before + 1].0.delivery_id);
	guild.clean().await
}

/// Run it alone: `cargo test --release -p guild-service --test streams -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "it measures"]
async fn many_streams_on_one_replica() -> Outcome {
	const PEOPLE: usize = 10;
	const STREAMS: usize = 100;
	const ITEMS: usize = 100;
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let id = office.workspace.id.clone();
	let latest = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
	let (stop, stopped) = tokio::sync::watch::channel(u64::MAX);
	let mut readers = tokio::task::JoinSet::new();
	for n in 0..PEOPLE {
		let viewer = PutMember::new(format!("Viewer {n}"), Role::Viewer);
		office.person.put_member(&id, &format!("viewer{n}"), &viewer).await?;
		let reader = client(&guild.replicas[0].url, &format!("dev-person-viewer{n}"));
		for _ in 0..STREAMS {
			let (reader, id, latest, mut stopped) = (reader.clone(), id.clone(), latest.clone(), stopped.clone());
			let mut stream = reader.stream_events(&id, &StreamQuery::default()).await?;
			readers.spawn(async move {
				let (mut late, mut last) = (vec![], 0);
				while last < *stopped.borrow_and_update() {
					let event = next(&mut stream, 30).await.map_err(|e| e.to_string())?.ok_or("it closed")?;
					late.push(jiff::Timestamp::now().as_millisecond() - event.time.0.as_millisecond());
					last = event.sequence.get();
				}
				latest.lock().unwrap().extend(late);
				Ok::<_, String>(())
			});
		}
	}
	let before = reads_of_events(&guild).await?;
	let mut pace = tokio::time::interval(Duration::from_millis(100));
	for n in 0..ITEMS {
		pace.tick().await;
		if n == ITEMS - 1 {
			stop.send_replace(newest(&guild).await? + 1);
		}
		person(&guild, 1).create_work_item(&id, &office.task(0), &random()).await?;
	}
	while let Some(done) = readers.join_next().await {
		done??;
	}
	let mut late = std::mem::take(&mut *latest.lock().unwrap());
	late.sort_unstable();
	let at = |part: usize| late[(late.len() - 1) * part / 100];
	println!(
		"{} streams, {} events each, from the start of a transaction to the reader: p50 {} ms, p95 {} ms, p99 {} ms, longest {} ms. Reads of events: {}",
		PEOPLE * STREAMS,
		late.len() / (PEOPLE * STREAMS),
		at(50),
		at(95),
		at(99),
		at(100),
		reads_of_events(&guild).await? - before
	);
	guild.clean().await
}

fn before(seconds: i64) -> Timestamp {
	Timestamp(jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds))
}

/// Waits for the next comment.
async fn alive(stream: &mut Events, seconds: u64) -> Outcome {
	let comment = async {
		loop {
			match stream.next().await? {
				Some(Heard::Alive) => return Outcome::Ok(()),
				Some(_) => {}
				None => return Err("the stream closed".into()),
			}
		}
	};
	let heard = tokio::time::timeout(Duration::from_secs(seconds), comment).await;
	heard.map_err(|_| format!("no sign of life for {seconds} s"))?
}

/// Whoever reads a stream takes it for dead when it is silent, and has to come back after the outage.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_shows_that_it_is_alive_while_the_database_is_silent() -> Outcome {
	let line = Line::to(mongodb_port()).await?;
	let mut guild = Guild::start(0).await?;
	guild.settings = vec![("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port))];
	guild.add().await?;
	let office = open(&guild).await?;
	let mut stream = runtime(&guild, 0).stream_runtime_events(&office.runtime_id).await?;
	read_to(&mut stream, newest(&guild).await?).await?;
	line.hold(Stall::Everything);
	let held = Instant::now();
	while held.elapsed() < Duration::from_secs(60) {
		// One comes every 15 seconds.
		alive(&mut stream, 24).await?;
	}
	line.hold(Stall::Nothing);
	until("work is accepted again", 30, async || {
		Ok(person(&guild, 0).create_work_item(&office.workspace.id, &office.task(0), &random()).await.ok())
	})
	.await?;
	read_to(&mut stream, newest(&guild).await?).await?;
	guild.clean().await
}

/// Guild looks at the stream each time that it sends a comment, so one look lies between two comments.
async fn look(stream: &mut Events) -> Outcome {
	alive(stream, 30).await?;
	alive(stream, 30).await
}

/// What Guild stored about the stream of a runtime in one workspace.
struct Kept<'a> {
	guild: &'a Guild,
	office: &'a Office,
}

impl Kept<'_> {
	/// Guild has just looked at the stream then, and looks again 15 seconds later.
	async fn open(&self, replica: usize) -> Outcome<Events> {
		let mut stream = runtime(self.guild, replica).stream_runtime_events(&self.office.runtime_id).await?;
		read_to(&mut stream, newest(self.guild).await?).await?;
		self.last_seen(400).await?;
		until("a look writes the time", 30, async || Ok((self.seen_at().await? > Some(before(60))).then_some(())))
			.await?;
		Ok(stream)
	}

	async fn confirm(&self, stream: &Events) -> Result<(), guild_client::Error> {
		self.office.runtime.confirm_stream(&self.office.runtime_id, stream.stream_id().unwrap()).await
	}

	async fn first_confirmed(&self, seconds: i64) -> Outcome {
		let at = serde_json::to_value(before(seconds))?;
		self.guild.edit("streams", self.office.runtime_id.as_str(), |doc| doc["confirmed_at"] = at).await
	}

	async fn last_seen(&self, seconds: i64) -> Outcome<Timestamp> {
		let key = format!("{}/{}", self.office.workspace.id, self.office.runtime_id);
		let at = before(seconds);
		let value = serde_json::to_value(at)?;
		self.guild.edit("connections", &key, |doc| doc["connection"]["last_seen_at"] = value).await?;
		Ok(at)
	}

	/// The runtime began to confirm the stream long ago, and did it for the last time then. Call it right after
	/// `open`, because the stream remembers what a look saw.
	async fn confirmed(&self, stream: &Events, seconds: i64) -> Outcome<Timestamp> {
		self.confirm(stream).await?;
		self.first_confirmed(1000).await?;
		self.last_seen(seconds).await
	}

	async fn seen_at(&self) -> Outcome<Option<Timestamp>> {
		let page = self.office.person.list_connections(&self.office.workspace.id, &Default::default()).await?;
		Ok(page.items.first().ok_or("no connection")?.last_seen_at)
	}
}

/// A computer that sleeps does not close its stream, and neither does its network. So Guild does.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_ends_when_its_runtime_stops_confirming_it() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let kept = Kept { guild: &guild, office: &office };
	// It counts as open for as long as nobody ever confirmed it.
	let mut stream = kept.open(1).await?;
	let last = kept.confirmed(&stream, 100).await?;
	look(&mut stream).await?;
	assert_eq!(kept.seen_at().await?, Some(last), "the stream wrote it too");

	let mut stream = kept.open(1).await?;
	let last = kept.confirmed(&stream, 200).await?;
	assert!(closes(&mut stream, 30).await?, "it stays open without its runtime");
	// The runtime wakes up, and hears at once that it needs another stream.
	assert_eq!(kept.confirm(&stream).await.unwrap_err().code(), Some(ErrorCode::InvalidState));
	assert_eq!(kept.seen_at().await?, Some(last), "nobody has heard of the runtime since");
	guild.clean().await
}

/// Nobody could confirm anything during an outage, and after it they need time to do so.
#[tokio::test(flavor = "multi_thread")]
async fn an_outage_of_guild_ends_no_stream() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let kept = Kept { guild: &guild, office: &office };
	let outage = async |ended: i64| {
		let to = before(ended).0.as_millisecond();
		let latest = serde_json::json!({ "id": "test", "from_ms": 1, "to_ms": to });
		guild.edit("outages", "all", |doc| doc["outages"]["latest"] = latest).await
	};
	let mut stream = kept.open(0).await?;
	outage(120).await?;
	kept.confirmed(&stream, 400).await?;
	look(&mut stream).await?;
	outage(200).await?;
	assert!(closes(&mut stream, 30).await?, "it stays open without its runtime");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_confirmation_counts_for_its_own_stream_and_writes_once_a_minute() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let (kept, id, client) = (Kept { guild: &guild, office: &office }, &office.runtime_id, &office.runtime);
	let old = client.stream_runtime_events(id).await?;
	kept.confirm(&old).await?;
	let new = client.stream_runtime_events(id).await?;
	assert_eq!(kept.confirm(&old).await.unwrap_err().code(), Some(ErrorCode::InvalidState));
	let wanted = CreateRuntime {
		name: "Other".into(),
		principal: Some("svc".into()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let other = office.person.create_runtime(&wanted, &random()).await?.runtime.id;
	let name = new.stream_id().unwrap();
	assert_eq!(client.confirm_stream(&other, name).await.unwrap_err().code(), Some(ErrorCode::InvalidState));
	assert_eq!(office.person.confirm_stream(id, name).await.unwrap_err().code(), Some(ErrorCode::NotFound));

	kept.confirm(&new).await?;
	kept.last_seen(50).await?;
	kept.confirm(&new).await?;
	assert!(kept.seen_at().await? > Some(before(30)));
	let last = kept.last_seen(15).await?;
	kept.confirm(&new).await?;
	assert_eq!(kept.seen_at().await?, Some(last), "it wrote again in the same minute");
	guild.clean().await
}

/// What Guild knows about the stream does not go away with the only workspace.
#[tokio::test(flavor = "multi_thread")]
async fn a_confirmed_stream_outlives_the_connection_of_its_last_workspace() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let (kept, client, person) = (Kept { guild: &guild, office: &office }, &office.runtime, &office.person);
	let (runtime, workspace) = (&office.runtime_id, &office.workspace.id);
	let confirmed_at = async || -> Outcome<Timestamp> {
		Ok(serde_json::from_value(guild.all("streams").await?[0]["confirmed_at"].clone())?)
	};
	let mut stream = kept.open(0).await?;
	kept.confirmed(&stream, 10).await?;
	look(&mut stream).await?;
	person.remove_connection(workspace, runtime).await?;
	let last = read_to(&mut stream, newest(&guild).await?).await?.pop().unwrap();
	client.acknowledge_events(runtime, &acknowledge(&office, &stream, &last)).await?;
	look(&mut stream).await?;
	assert!(confirmed_at().await? < before(900));
	kept.confirm(&stream).await?;
	assert!(confirmed_at().await? > before(60), "without a workspace, it is written nowhere else");
	kept.first_confirmed(1000).await?;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
	person.put_connection(workspace, runtime, &scopes).await?;
	until("the new connection has the time of the stream", 10, async || {
		Ok((kept.seen_at().await? > Some(before(120))).then_some(()))
	})
	.await?;
	read_to(&mut stream, newest(&guild).await?).await?;
	guild.clean().await
}
