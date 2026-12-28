//! Lists of work and of asks, from either end, and what they read in a workspace with a long past.

mod support;

use futures_util::TryStreamExt;
use guild_client::{
	Client,
	contract::{
		ask::*, common::*, error::ErrorCode, ids::*, lifecycle::Status, operation::EventOrder, org::*, runtime::*,
		work::*,
	},
};
use mongodb::bson::{Bson, Document, doc};
use serde_json::{Value, json};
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
	CreateAsk {
		to,
		text: "Which one?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	}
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
	// A key is found whole, and also as a person writes it. Another one that begins like it is not.
	let key = person.get_work_item(id, made[3].as_str()).await?.key;
	let (small, part) = (key.to_lowercase(), key[..key.len() - 1].to_owned());
	assert_ne!(small, key);
	let agent = office.worker(1);
	for (q, expected) in [
		(key.clone(), of(&[3])),
		(small.clone(), of(&[3])),
		(format!(" {small} "), of(&[3])),
		(part, vec![]),
		(format!("{small}0"), vec![]),
		(format!("{small} {small}"), vec![]),
	] {
		let query = WorkItemQuery { q: Some(q.clone()), ..Default::default() };
		assert_eq!(work(person, id, query.clone()).await?, expected, "{q:?}");
		assert_eq!(work(&agent, id, query).await?, [], "{q:?} finds the work of another agent");
	}
	for name in [&key, &small] {
		assert_eq!(person.get_work_item(id, name).await?.id, made[3], "{name}");
		let hidden = agent.get_work_item(id, name).await.expect_err("it is the work of another agent");
		assert_eq!(hidden.code(), Some(ErrorCode::NotFound));
	}
	for name in [format!("{small}0"), format!("x{small}")] {
		let missing = person.get_work_item(id, &name).await.expect_err("there is none");
		assert_eq!(missing.code(), Some(ErrorCode::NotFound), "{name}");
	}
	// Whoever sees only its own work gets that, from either end.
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

/// Reads the whole list in one page and then in small ones.
async fn small_pages<T: std::fmt::Debug + PartialEq>(
	list: &str,
	many: usize,
	read: impl AsyncFn(u32, Option<String>) -> Result<(Vec<T>, Option<String>), guild_client::Error>,
) -> Outcome {
	let (whole, more) = read(200, None).await?;
	assert_eq!((whole.len(), more), (many, None), "{list}");
	for limit in [1, 2, 4] {
		let (mut found, mut cursor) = (vec![], None);
		loop {
			let (page, more) = read(limit, cursor).await?;
			assert!(page.len() <= limit as usize, "{list} has {} in a page of {limit}", page.len());
			found.extend(page);
			cursor = more;
			if cursor.is_none() {
				break;
			}
		}
		assert_eq!(found, whole, "{list} in pages of {limit}");
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn small_pages_have_all_that_a_large_one_has() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	// This one knows only its own agents, and they stand between those of the other.
	let other = client(&guild.url, "dev-service-other");
	let wanted = json!({ "name": "other", "principal": "other", "delivery": { "type": "stream" } });
	let runtime = person.create_runtime(&serde_json::from_value(wanted)?, &random()).await?.runtime.id;
	person.put_connection(id, &runtime, &PutConnection::new(vec![Scope::AgentsManage])).await?;
	let other = other.as_runtime(&runtime);
	for n in 0..6 {
		let name = format!("number {n}");
		let agent = serde_json::from_value(json!({ "name": name, "owner": { "type": "person", "id": "alice" } }))?;
		office.runtime.put_agent(id, &office.runtime_id, &name, &agent).await?;
		other.put_agent(id, &runtime, &name, &agent).await?;
		person.put_member(id, &name.replace(' ', "-"), &PutMember::new(&name, Role::Member)).await?;
		person.create_project(id, &serde_json::from_value(json!({ "name": name }))?, &random()).await?;
		let department =
			json!({ "name": name, "leader": { "type": "agent", "id": office.agents[0].id }, "routing": "leader" });
		person.create_department(id, &serde_json::from_value(department)?, &random()).await?;
		let trigger = json!({
			"name": name, "source": { "type": "webhook" }, "template": { "title": name, "goal": "Read it" },
		});
		person.create_trigger(id, &serde_json::from_value(trigger)?, &random()).await?;
	}
	let agents = async |who: &Client, may_start_for, limit, cursor| {
		let query = AgentQuery { limit: Some(limit), cursor, may_start_for, ..Default::default() };
		who.list_agents(id, &query).await.map(|page| (page.items, page.next_cursor))
	};
	small_pages("listAgents", 13, async |limit, cursor| agents(person, None, limit, cursor).await).await?;
	let to_choose = async |limit, cursor| agents(person, Some(StartFor::New), limit, cursor).await;
	small_pages("listAgents for new work", 13, to_choose).await?;
	small_pages("listAgents of a runtime", 6, async |limit, cursor| agents(&other, None, limit, cursor).await).await?;
	let team = async |limit, cursor| {
		let team = person.get_team(id, &AgentQuery { limit: Some(limit), cursor, ..Default::default() }).await?;
		let departments = team.departments.iter().map(|one| one.id.to_string());
		Ok((departments.chain(team.agents.iter().map(|one| one.id.to_string())).collect(), team.next_cursor))
	};
	small_pages("getTeam", 19, team).await?;
	let departments = async |limit, cursor| {
		let query = ExternalIdQuery { limit: Some(limit), cursor, ..Default::default() };
		person.list_departments(id, &query).await.map(|page| (page.items, page.next_cursor))
	};
	small_pages("listDepartments", 6, departments).await?;
	macro_rules! list {
		($call:ident, $many:expr) => {{
			let read = async |limit, cursor| {
				let query = PageQuery { limit: Some(limit), cursor };
				person.$call(id, &query).await.map(|page| (page.items, page.next_cursor))
			};
			small_pages(stringify!($call), $many, read).await?;
		}};
	}
	list!(list_members, 7);
	list!(list_projects, 6);
	list!(list_triggers, 6);
	list!(list_connections, 2);
	guild.clean().await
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
