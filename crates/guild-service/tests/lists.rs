//! Lists of work and of asks, from either end, and what they read in a workspace with a long past.

mod support;

use futures_util::TryStreamExt;
use guild_client::{
	Client,
	contract::{ask::*, common::*, ids::*, lifecycle::Status, operation::EventOrder, runtime::*, work::*},
};
use mongodb::bson::{Bson, Document, doc};
use serde_json::Value;
use support::*;

const ORDERS: [Option<EventOrder>; 2] = [Some(EventOrder::Oldest), Some(EventOrder::Newest)];

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 9).await
}

/// All that the filters find, two at a time.
async fn work(who: &Client, id: &WorkspaceId, mut query: WorkItemQuery) -> Outcome<Vec<WorkItemId>> {
	query.limit = Some(2);
	let mut found = vec![];
	loop {
		let page = who.list_work_items(id, &query).await?;
		found.extend(page.items.into_iter().map(|item| item.id));
		query.cursor = page.next_cursor;
		if query.cursor.is_none() {
			return Ok(found);
		}
	}
}

async fn asks(who: &Client, id: &WorkspaceId, mut query: AskQuery) -> Outcome<Vec<AskId>> {
	query.limit = Some(2);
	let mut found = vec![];
	loop {
		let page = who.list_asks(id, &query).await?;
		found.extend(page.items.into_iter().map(|ask| ask.id));
		query.cursor = page.next_cursor;
		if query.cursor.is_none() {
			return Ok(found);
		}
	}
}

fn question(to: Party) -> CreateAsk {
	CreateAsk { to, text: "Which one?".into(), choices: vec![], escalate_after_seconds: None }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_from_the_other_end_has_the_same_in_reverse() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let me = Party::Member(person.get_me().await?.memberships[0].member_id.clone());
	let (mut made, mut asked) = (vec![], vec![]);
	for n in [0, 1, 0, 0, 1, 0, 1] {
		let item = office.assign(n).await?;
		asked.push(person.create_ask(id, &item.id, &question(me.clone()), &random()).await?.id);
		made.push(item.id);
	}
	for n in [1, 2, 5] {
		let close = Close { outcome: CloseAs::Canceled, reason: "Old".into() };
		person.close_work_item(id, &made[n], &close, &random()).await?;
	}
	let of = |numbers: &[usize]| numbers.iter().map(|&n| made[n].clone()).collect::<Vec<_>>();
	let involves_id = Some(office.agents[0].id.to_string());
	let canceled = WorkItemQuery { status: Some(Status::Canceled), ..Default::default() };
	let both = WorkItemQuery { involves_id: involves_id.clone(), ..canceled.clone() };
	let cases = [
		(WorkItemQuery::default(), made.clone()),
		(canceled, of(&[1, 2, 5])),
		(WorkItemQuery { involves_id, ..Default::default() }, of(&[0, 2, 3, 5])),
		(both, of(&[2, 5])),
	];
	for (query, mut expected) in cases {
		assert_eq!(work(person, id, query.clone()).await?, expected, "{query:?}");
		let [oldest, newest] = ORDERS.map(|order| WorkItemQuery { order, ..query.clone() });
		assert_eq!(work(person, id, oldest).await?, expected, "{query:?}");
		expected.reverse();
		assert_eq!(work(person, id, newest).await?, expected, "{query:?}");
	}
	// Whoever sees only its own work gets that, from either end.
	let agent = office.worker(1);
	for (order, expected) in ORDERS.into_iter().zip([of(&[1, 4, 6]), of(&[6, 4, 1])]) {
		assert_eq!(work(&agent, id, WorkItemQuery { order, ..Default::default() }).await?, expected);
	}

	let open = [0, 3, 4, 6].map(|n: usize| asked[n].clone()).to_vec();
	let state = Some(AskState::Open);
	let to_id = Some(party(&me));
	for (query, mut expected) in
		[(AskQuery::default(), asked.clone()), (AskQuery { state, to_id, ..Default::default() }, open)]
	{
		assert_eq!(asks(person, id, query.clone()).await?, expected, "{query:?}");
		expected.reverse();
		let newest = AskQuery { order: Some(EventOrder::Newest), ..query.clone() };
		assert_eq!(asks(person, id, newest).await?, expected, "{query:?}");
	}

	// What comes while someone reads backwards is on none of the later pages.
	let query = WorkItemQuery { order: Some(EventOrder::Newest), limit: Some(3), ..Default::default() };
	let first = person.list_work_items(id, &query).await?;
	office.assign(0).await?;
	let rest = person.list_work_items(id, &WorkItemQuery { cursor: first.next_cursor, ..query }).await?;
	assert_eq!(rest.items.into_iter().map(|item| item.id).collect::<Vec<_>>(), of(&[3, 2, 1]));
	guild.clean().await
}

fn party(party: &Party) -> String {
	match party {
		Party::Agent(id) => id.to_string(),
		Party::Member(id) => id.to_string(),
	}
}

/// How many copies there are of what is closed.
const PAST: usize = 4_000;
/// Every this many of them has a rare state, and an agent that did little.
const RARE: usize = 1_000;
/// No other read of the service has this limit. It asks for one more, to know whether there is another page.
const LIMIT: u32 = 37;

/// Stores many copies of a document, as if they were from long ago.
async fn copies(guild: &Guild, name: &str, key: &str, change: impl Fn(usize, &mut Document, &mut Value)) -> Outcome {
	// A sealed document cannot be copied, and this stores it as it is.
	guild.edit(name, key, |_| ()).await?;
	let table = guild.data().await?.collection::<Document>(name);
	let one = table.find_one(doc! { "_id": key }).await?.ok_or("there is no such document")?;
	let body: Value = serde_json::from_str(one.get_str("b")?)?;
	let (workspace, id) = key.split_once('/').ok_or("it is in no workspace")?;
	let kind = &id[..4];
	let copies = (0..PAST).map(|n| {
		let (mut doc, mut body, id) = (one.clone(), body.clone(), format!("{kind}{n:026}"));
		change(n, doc.get_document_mut("i").unwrap(), &mut body);
		body[if name == "asks" { "ask" } else { "item" }]["id"] = id.clone().into();
		doc.insert("_id", format!("{workspace}/{id}"));
		doc.insert("b", body.to_string());
		doc
	});
	table.insert_many(copies).await?;
	Ok(())
}

fn number(read: &Document, field: &str) -> i64 {
	match read.get(field) {
		Some(Bson::Int32(number)) => (*number).into(),
		Some(Bson::Int64(number)) => *number,
		other => panic!("{field} is {other:?} in {read}"),
	}
}

/// The most documents that one search of the lists looked at, by what the database wrote down.
async fn most_read(guild: &Guild, name: &str, calls: usize, call: impl AsyncFn() -> Outcome) -> Outcome<i64> {
	let data = guild.data().await?;
	let searches = doc! { "ns": format!("{}.{name}", data.name()), "command.limit": i64::from(LIMIT) + 1 };
	let profile = data.collection::<Document>("system.profile");
	for _ in 0..3 {
		data.run_command(doc! { "profile": 0 }).await?;
		profile.drop().await?;
		data.create_collection("system.profile").capped(true).size(16 << 20).await?;
		data.run_command(doc! { "profile": 2 }).await?;
		call().await?;
		data.run_command(doc! { "profile": 0 }).await?;
		let reads: Vec<_> = profile.find(searches.clone()).await?.try_collect().await?;
		// MongoDB leaves out of its profile what it cannot write down within 1 ms. Then the next try says more.
		if reads.len() >= calls {
			return Ok(reads.iter().map(|read| number(read, "docsExamined")).max().ok_or("no read")?);
		}
	}
	Err("the profile is not complete".into())
}

/// With filters, a page costs about what is on it, however much was closed before.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_past_makes_no_list_slow() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let me = person.get_me().await?.memberships[0].member_id.clone();
	let old = office.assign(0).await?;
	let ask = person.create_ask(id, &old.id, &question(Party::Member(me.clone())), &random()).await?;
	person.close_work_item(id, &old.id, &Close { outcome: CloseAs::Canceled, reason: "Old".into() }, &random()).await?;
	let agents = [0, 1].map(|n: usize| office.agents[n].id.to_string());
	copies(&guild, "work_items", &format!("{id}/{}", old.id), |n, index, body| {
		if n % RARE == 0 {
			index.insert("status", "failed");
			index.insert("involved", vec![agents[1].clone(), me.to_string()]);
			body["item"]["status"] = "failed".into();
		}
	})
	.await?;
	copies(&guild, "asks", &format!("{id}/{}", ask.id), |_, _, _| ()).await?;
	let new = office.assign(1).await?;
	person.create_ask(id, &new.id, &question(Party::Member(me.clone())), &random()).await?;

	let full = LIMIT as usize;
	let rare = PAST / RARE;
	let involving = [None, Some(me.to_string()), Some(agents[0].clone()), Some(agents[1].clone())];
	let found = [
		(Status::Canceled, [full, full, full, 0]),
		(Status::Failed, [rare, rare, 0, rare]),
		(Status::Queued, [1, 1, 0, 1]),
	];
	let lists = async || {
		for order in ORDERS {
			for (status, found) in found {
				for (involves_id, found) in involving.iter().zip(found) {
					let (status, involves_id, limit) = (Some(status), involves_id.clone(), Some(LIMIT));
					let query = WorkItemQuery { status, involves_id, order, limit, ..Default::default() };
					assert_eq!(person.list_work_items(id, &query).await?.items.len(), found, "{query:?}");
				}
			}
		}
		Ok(())
	};
	let most = most_read(&guild, "work_items", 24, lists).await?;
	println!("a list of work read {most} of {PAST} work items");
	assert!(most < PAST as i64 / 4, "a list of work read {most} of {PAST} work items");

	let lists = async || {
		for order in ORDERS {
			for (state, found) in [(AskState::Canceled, full), (AskState::Open, 1)] {
				for to_id in [None, Some(me.to_string())] {
					let query = AskQuery { state: Some(state), to_id, order, limit: Some(LIMIT), ..Default::default() };
					assert_eq!(person.list_asks(id, &query).await?.items.len(), found, "{query:?}");
				}
			}
		}
		Ok(())
	};
	let most = most_read(&guild, "asks", 8, lists).await?;
	println!("a list of asks read {most} of {PAST} asks");
	assert!(most < PAST as i64 / 4, "a list of asks read {most} of {PAST} asks");
	guild.clean().await
}
