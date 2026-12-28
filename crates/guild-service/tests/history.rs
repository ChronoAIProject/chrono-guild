//! What someone finds in the past of a workspace, newest first and by filters.

mod support;

use std::collections::BTreeSet;

use guild_client::{
	Client, Error,
	contract::{common::*, error::ErrorCode, event::*, ids::*, operation::*, org::*, runtime::*, work::*},
};
use mongodb::bson::{Document, doc};
use support::*;

async fn open(guild: &Guild) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, 2, 9).await
}

fn newest() -> EventQuery {
	EventQuery { order: Some(EventOrder::Newest), ..Default::default() }
}

/// Every event that the filter finds, read in slices of this size, and how many calls that took.
async fn read(who: &Client, id: &WorkspaceId, mut query: EventQuery, limit: u32) -> Outcome<(Vec<Event>, usize)> {
	query.limit = Some(limit);
	let (mut events, mut calls) = (vec![], 0);
	loop {
		let slice = who.list_events(id, &query).await?;
		calls += 1;
		assert!(slice.items.len() <= limit as usize && slice.unknown.is_empty());
		let named: BTreeSet<_> = slice.work_items.iter().map(|item| item.id.to_string()).collect();
		assert_eq!(named.len(), slice.work_items.len());
		events.extend(slice.items);
		if !slice.more {
			return Ok((events, calls));
		}
		*(if query.order == Some(EventOrder::Newest) { &mut query.before } else { &mut query.after }) =
			Some(slice.through);
	}
}

fn says(event: &Event, text: &str) -> bool {
	serde_json::to_string(event).unwrap().contains(text)
}

struct Past {
	root: WorkItem,
	part: WorkItem,
	other: WorkItem,
}

/// The first agent has a root, and the second agent a part of it and a root of its own.
async fn past(office: &Office) -> Outcome<Past> {
	let (id, person) = (&office.workspace.id, &office.person);
	let root = office.assign(0).await?;
	let wanted = CreateWorkItem { parent_id: Some(root.id.clone()), title: "A part".into(), ..office.task(1) };
	let part = person.create_work_item(id, &wanted, &random()).await?;
	let other = office.assign(1).await?;
	for item in [&part, &other] {
		let comment = CreateComment { text: "Look".into(), reply_to: None, mentions: vec![], mentioned_agents: vec![] };
		person.create_comment(id, &item.id, &comment, &random()).await?;
	}
	office.worker(1).claim_work_item(id, &part.id, &claim(None), &random()).await?;
	office.worker(1).claim_work_item(id, &other.id, &claim(None), &random()).await?;
	Ok(Past { root, part, other })
}

type Fits<'a> = &'a dyn Fn(&Event) -> bool;

#[tokio::test(flavor = "multi_thread")]
async fn a_person_reads_the_past_backwards_and_by_filters() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let id = &office.workspace.id;
	let Past { root, part, other } = past(&office).await?;
	let people = [&office.person, &client(&guild.replicas[1].url, "dev-person-alice")];
	let (all, _) = read(people[0], id, EventQuery::default(), 200).await?;
	assert_eq!(all[0].body.name(), "workspace.created");

	let agent = office.agents[1].id.clone();
	let by_root = EventQuery { root_id: Some(root.id.clone()), ..Default::default() };
	let by_agent = EventQuery { agent_id: Some(agent.clone()), ..Default::default() };
	let by_type = EventQuery { kind: Some("comment.created".into()), ..Default::default() };
	let by_item = EventQuery { work_item_id: Some(part.id.clone()), ..Default::default() };
	let two = EventQuery { agent_id: Some(agent.clone()), ..by_root.clone() };
	let three = EventQuery { kind: Some("work_item.moved".into()), ..two.clone() };
	let none = EventQuery { work_item_id: Some(other.id.clone()), ..by_root.clone() };
	let in_tree = |event: &Event| says(event, root.id.as_str()) || says(event, part.id.as_str());
	let of_agent = |event: &Event| says(event, agent.as_str());
	let wanted: [(EventQuery, Fits<'_>); 8] = [
		(EventQuery::default(), &|_| true),
		(by_root.clone(), &in_tree),
		(by_agent, &of_agent),
		(by_type, &|event| matches!(event.body, EventBody::CommentCreated(_))),
		(by_item, &|event| event.subject == part.id.as_str() || says(event, part.id.as_str())),
		(two, &|event| in_tree(event) && of_agent(event)),
		(three, &|event| in_tree(event) && of_agent(event) && matches!(event.body, EventBody::WorkItemMoved(_))),
		(none, &|_| false),
	];
	for (query, fits) in &wanted {
		let mut expected: Vec<Event> = all.iter().filter(|event| fits(event)).cloned().collect();
		assert_eq!(expected.is_empty(), query.root_id.is_some() && query.work_item_id.is_some(), "{query:?}");
		for (person, limit) in [(people[0], 200), (people[1], 200), (people[0], 1), (people[1], 3)] {
			assert_eq!(read(person, id, query.clone(), limit).await?.0, expected, "{query:?} by {limit}");
		}
		expected.reverse();
		for limit in [200, 1, 3] {
			let query = EventQuery { order: Some(EventOrder::Newest), ..query.clone() };
			assert_eq!(read(people[1], id, query.clone(), limit).await?.0, expected, "{query:?} by {limit}");
		}
	}

	// A page can name the work without another call.
	let slice = people[0].list_events(id, &EventQuery { limit: Some(200), ..by_root.clone() }).await?;
	let named: BTreeSet<_> = slice.work_items.iter().map(|w| (&*w.key, &*w.title, &w.root_id)).collect();
	assert_eq!(named, BTreeSet::from([(&*root.key, &*root.title, &root.id), (&*part.key, "A part", &root.id)]));
	assert!(!all.iter().any(|event| says(event, "A part")), "an event holds a title");

	// A stream with the same filter goes on where the list ended.
	let onwards = StreamQuery { after: Some(slice.through), root_id: by_root.root_id, ..Default::default() };
	let mut stream = people[1].stream_events(id, &onwards).await?;
	let comment = CreateComment { text: "And here".into(), reply_to: None, mentions: vec![], mentioned_agents: vec![] };
	for item in [&other, &part] {
		people[0].create_comment(id, &item.id, &comment, &random()).await?;
	}
	let heard = next(&mut stream, 10).await?.ok_or("the stream closed")?;
	assert!(matches!(&heard.body, EventBody::CommentCreated(e) if e.work_item_id == part.id), "{heard:?}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_filter_that_makes_no_sense_is_refused() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let Past { part, .. } = past(&office).await?;
	let position = Some(Sequence::new(3).unwrap());
	let wrong = |outcome: Result<EventSlice, Error>| outcome.unwrap_err().code() == Some(ErrorCode::InvalidRequest);
	for query in [
		EventQuery { after: position, ..newest() },
		EventQuery { before: position, ..Default::default() },
		EventQuery { root_id: Some(part.id.clone()), ..Default::default() },
		EventQuery { kind: Some("work_item.vanished".into()), ..Default::default() },
	] {
		assert!(wrong(person.list_events(id, &query).await), "{query:?}");
	}
	// What the contract of the drafts named for a stream too. Their clients can still send it.
	let stream = format!("{}/v1/workspaces/{id}/events/stream", guild.url);
	for (query, status) in [
		("limit=5&order=oldest", 200),
		("limit=5000", 200),
		("order=newest", 400),
		("before=3", 400),
		("type=work_item.vanished", 400),
		("untold=1", 400),
	] {
		let answer = reqwest::Client::new().get(format!("{stream}?{query}")).bearer_auth("dev-person-alice").send();
		assert_eq!(answer.await?.status().as_u16(), status, "{query}");
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_filter_shows_an_agent_nothing_that_it_does_not_see() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let id = &office.workspace.id;
	let Past { root, part, .. } = past(&office).await?;
	let department = CreateDepartment {
		name: "Both".into(),
		description: String::new(),
		instructions: String::new(),
		leader: Leader::Agent(office.agents[0].id.clone()),
		members: office.agents.iter().map(|agent| Party::Agent(agent.id.clone())).collect(),
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let department = office.person.create_department(id, &department, &random()).await?;
	let open = CreateWorkItem { assignee: Some(Assignee::from(department.id)), ..office.task(0) };
	let open = office.person.create_work_item(id, &open, &random()).await?;

	let worker = office.worker(1);
	let (seen, _) = read(&worker, id, EventQuery::default(), 200).await?;
	assert!(seen.iter().any(|event| event.subject == open.id.as_str() && event.body.name() == "work_item.offered"));
	let first = EventQuery { agent_id: Some(office.agents[0].id.clone()), ..newest() };
	let (found, _) = read(&worker, id, first.clone(), 200).await?;
	assert!(found.iter().all(|event| seen.contains(event)), "a filter shows more than the list");
	assert!(!found.iter().any(|event| event.subject == open.id.as_str()), "it learns who else has the offer");
	let everyone = read(&office.person, id, first, 200).await?.0;
	assert!(everyone.len() > found.len());

	// It may not read the root, so it does not learn its title.
	let slice = worker.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
	let named: BTreeSet<_> = slice.work_items.iter().map(|item| &item.id).collect();
	assert!(named.contains(&part.id) && !named.contains(&root.id), "{named:?}");
	let by_root = EventQuery { root_id: Some(root.id.clone()), ..Default::default() };
	assert_eq!(worker.list_events(id, &by_root).await.unwrap_err().code(), Some(ErrorCode::InvalidRequest));

	// Whoever held a parent keeps the events of its parts, but reads the parts only while it holds it.
	let holder = office.worker(0);
	holder.claim_work_item(id, &root.id, &claim(None), &random()).await?;
	let wanted = CreateWorkItem { parent_id: Some(root.id.clone()), ..office.task(1) };
	let new = office.person.create_work_item(id, &wanted, &random()).await?;
	let heard_and_named = async || {
		let slice = holder.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
		let heard = slice.items.iter().any(|event| event.subject == new.id.as_str());
		Outcome::Ok((heard, slice.work_items.iter().any(|item| item.id == new.id)))
	};
	assert_eq!(heard_and_named().await?, (true, true));
	let other = Assign { assignee: office.task(1).assignee, note: String::new() };
	office.person.assign_work_item(id, &root.id, &other, &random()).await?;
	assert_eq!(heard_and_named().await?, (true, false));
	guild.clean().await
}

/// How many events between the wanted ones and now. More than one call looks at.
const BETWEEN: u64 = 1_500;

#[tokio::test(flavor = "multi_thread")]
async fn events_from_before_the_filters_are_found_at_once() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let id = &office.workspace.id;
	let Past { root, part, .. } = past(&office).await?;
	let end = Close { outcome: CloseAs::Canceled, reason: String::new() };
	office.person.close_work_item(id, &part.id, &end, &random()).await?;
	let (all, _) = read(&office.person, id, EventQuery::default(), 200).await?;
	assert!(all.iter().any(|event| says(event, "\"closed\":true")));
	let expected: Vec<Event> =
		all.iter().rev().filter(|e| says(e, root.id.as_str()) || says(e, part.id.as_str())).cloned().collect();
	guild.replicas[0].kill().await;

	// This is how the version before the filters stored them.
	let last = all.len() as u64;
	for sequence in 1..=last {
		let forget = |doc: &mut serde_json::Value| {
			doc.as_object_mut().unwrap().remove("about");
			if let Some(item) = doc.pointer_mut("/event/data/work_item") {
				item.as_object_mut().unwrap().remove("closed");
			}
		};
		guild.edit("events", &format!("{id}/{sequence:019}"), forget).await?;
	}
	let events = guild.data().await?.collection::<Document>("events");
	let old = doc! { "$unset": { "i.v": "", "i.root": "", "i.agent": "", "i.type": "" } };
	events.update_many(doc! {}, old).await?;
	let first = events.find_one(doc! { "_id": format!("{id}/{:019}", 1) }).await?.ok_or("no first event")?;
	let more = (last + 1..=last + BETWEEN).map(|sequence| {
		let mut body: serde_json::Value = serde_json::from_str(first.get_str("b").unwrap()).unwrap();
		body["event"]["sequence"] = format!("{sequence:019}").into();
		let mut doc = first.clone();
		doc.insert("_id", format!("{id}/{sequence:019}"));
		doc.insert("b", body.to_string());
		doc
	});
	events.insert_many(more).await?;
	guild.edit("workspaces", id.as_str(), |doc| doc["sequence"] = (last + BETWEEN).into()).await?;
	guild.add().await?;

	let person = client(&guild.replicas[1].url, "dev-person-alice");
	let query = EventQuery { root_id: Some(root.id.clone()), ..newest() };
	// While it brings them up to date, an answer takes more calls but never lacks an event.
	until("one call is enough", 30, async || {
		let (found, calls) = read(&person, id, query.clone(), 200).await?;
		assert_eq!(found, expected, "after {calls} calls");
		Ok((calls == 1).then_some(()))
	})
	.await?;
	assert_eq!(events.count_documents(doc! { "i.v": { "$ne": 2_i64 } }).await?, 0);

	// A replica of the old version writes one more beside the new one.
	let key = format!("{id}/{:019}", expected[0].sequence.get());
	guild.edit("events", &key, |doc| drop(doc.as_object_mut().unwrap().remove("about"))).await?;
	let old = doc! { "$unset": { "i.v": "", "i.root": "", "i.agent": "", "i.type": "" } };
	events.update_one(doc! { "_id": key }, old).await?;
	assert_eq!(read(&person, id, query, 200).await?.0, expected);
	guild.clean().await
}
