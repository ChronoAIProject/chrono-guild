//! Comments and artifacts.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::{Actor, NewArtifact, PageQuery, Party},
		error::ErrorCode,
		event::EventBody,
		lifecycle::Status,
		operation::{EventOrder, EventQuery},
		org::{PutMember, Role},
		runtime::{Delivery, PutConnection, Scope},
		work::*,
	},
};
use mongodb::bson::{Document, doc};
use support::*;

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 5).await
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn comment(text: &str) -> CreateComment {
	CreateComment { text: text.into(), reply_to: None, mentions: vec![], mentioned_agents: vec![] }
}

fn report(uri: &str) -> NewArtifact {
	serde_json::from_value(serde_json::json!({ "name": "Report", "uri": uri })).expect("a valid artifact")
}

async fn hold(office: &Office, agent: usize, item: &WorkItem) -> Outcome<(Briefing, Client)> {
	let worker = office.worker(agent);
	let run = worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?;
	let held = worker.during(&Held::from(&run));
	Ok((run, held))
}

async fn bodies(reader: &Client, office: &Office) -> Outcome<Vec<EventBody>> {
	let query = EventQuery { limit: Some(200), ..Default::default() };
	let events = reader.list_events(&office.workspace.id, &query).await?.items;
	Ok(events.into_iter().map(|event| event.body).collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn people_and_workers_comment() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let id = &office.workspace.id;
	let alice = office.person.get_me().await?.memberships[0].member_id.clone();
	for (who, role) in [("bob", Role::Viewer), ("carol", Role::Member)] {
		office.person.put_member(id, who, &PutMember::new(who, role)).await?;
	}
	let item = office.assign(0).await?;
	let say = async |who: &Client, body: &CreateComment| who.create_comment(id, &item.id, body, &random()).await;
	let first = say(&office.person, &comment("Look at the second page")).await?;
	assert_eq!(first.author, Actor::Member(alice.clone()));
	let (briefing, worker) = hold(&office, 0, &item).await?;
	assert_eq!(briefing.comments, std::slice::from_ref(&first));

	let reply = CreateComment { reply_to: Some(first.id.clone()), mentions: vec![alice.clone(); 2], ..comment("Done") };
	let reply = say(&worker, &reply).await?;
	assert_eq!((&reply.author, &reply.mentions), (&Actor::Agent(office.agents[0].id.clone()), &vec![alice]));
	let third = say(&client(&guild.url, "dev-person-carol"), &comment("Thanks")).await?;

	// A viewer reads. An agent needs its run, and one with no part in the work learns nothing.
	assert_eq!(code(say(&client(&guild.url, "dev-person-bob"), &comment("Hi")).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(say(&office.worker(0), &comment("Hi")).await), Some(ErrorCode::PreconditionRequired));
	assert_eq!(code(say(&office.worker(1), &comment("Hi")).await), Some(ErrorCode::NotFound));
	let runtime = office.runtime.as_runtime(&office.runtime_id);
	assert_eq!(code(say(&runtime, &comment("Hi")).await), Some(ErrorCode::Forbidden));
	let (_, elsewhere) = hold(&office, 0, &office.assign(0).await?).await?;
	assert_eq!(code(say(&elsewhere, &comment("Hi")).await), Some(ErrorCode::Forbidden));

	// Whoever is asked can comment until the ask is closed.
	let to = Party::Agent(office.agents[1].id.clone());
	let wanted = CreateAsk {
		to,
		text: "Which?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = worker.create_ask(id, &item.id, &wanted, &random()).await?;
	let fourth = say(&office.worker(1), &comment("I need a day")).await?;
	worker.cancel_ask(id, &ask.id, &random()).await?;
	assert_eq!(code(say(&office.worker(1), &comment("Hi")).await), Some(ErrorCode::PreconditionRequired));

	// A reply and a mention name what is there.
	let other = office.assign(2).await?;
	let there = office.person.create_comment(id, &other.id, &comment("Elsewhere"), &random()).await?;
	let astray = CreateComment { reply_to: Some(there.id.clone()), ..comment("Hi") };
	assert_eq!(code(say(&office.person, &astray).await), Some(ErrorCode::InvalidRequest));
	let dan = PutMember::new("Dan", Role::Member);
	let gone = office.person.put_member(id, "dan", &dan).await?.id;
	office.person.remove_member(id, "dan").await?;
	let astray = CreateComment { mentions: vec![gone], ..comment("Hi") };
	assert_eq!(code(say(&office.person, &astray).await), Some(ErrorCode::InvalidRequest));

	// The list has them all in order, page by page, and a run that is over adds nothing.
	let release = Release { reason: String::new(), counts: false, continuation: None, usage: None };
	office.worker(0).release_run(&Held::from(&briefing), &release, &random()).await?;
	assert_eq!(code(say(&worker, &comment("Late")).await), Some(ErrorCode::StaleFence));
	let listed = async |order| {
		let mut listed = vec![];
		let mut page = CommentQuery { order, limit: Some(3), cursor: None };
		loop {
			let found = office.person.list_comments(id, &item.id, &page).await?;
			listed.extend(found.items);
			page.cursor = found.next_cursor;
			if page.cursor.is_none() {
				return Outcome::Ok(listed);
			}
		}
	};
	let mut all = [first, reply, third, fourth];
	all.reverse();
	assert_eq!(listed(Some(EventOrder::Newest)).await?, all);
	all.reverse();
	assert_eq!(listed(Some(EventOrder::Oldest)).await?, all);
	assert_eq!(listed(None).await?, all);
	let refused = office.worker(2).list_comments(id, &item.id, &CommentQuery::default()).await;
	assert_eq!(code(refused), Some(ErrorCode::NotFound));

	// Whoever reads the list reads each one by its id, and only on its own work item.
	let bob = client(&guild.url, "dev-person-bob");
	for reader in [&office.person, &bob, &office.worker(0), &office.worker(1)] {
		assert_eq!(reader.get_comment(id, &item.id, &all[1].id).await?, all[1]);
	}
	for (reader, item, comment) in [
		(&office.worker(2), &item.id, &all[1].id),
		(&office.person, &other.id, &all[1].id),
		(&bob, &item.id, &there.id),
	] {
		assert_eq!(code(reader.get_comment(id, item, comment).await), Some(ErrorCode::NotFound));
	}

	// The worker hears of each one once. No comment gave anyone an offer.
	let heard = bodies(&office.worker(0), &office).await?;
	let added = heard.iter().filter_map(|body| match body {
		EventBody::CommentCreated(added) if added.work_item_id == item.id => Some(added.id.clone()),
		_ => None,
	});
	assert_eq!(added.collect::<Vec<_>>(), all.map(|comment| comment.id));
	let offers = heard.iter().filter(|b| matches!(b, EventBody::WorkItemOffered(o) if o.work_item.id == item.id));
	assert_eq!(offers.count(), 1);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_briefing_holds_the_latest_comments() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let mut said = vec![];
	for n in 0..53 {
		said.push(office.person.create_comment(id, &item.id, &comment(&format!("Note {n}")), &random()).await?);
	}
	let (briefing, _) = hold(&office, 0, &item).await?;
	assert_eq!(briefing.comments, said[3..]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_work_item_takes_so_many_comments_and_artifacts() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let (briefing, worker) = hold(&office, 0, &item).await?;
	let there = |name: &'static str, count: u32| {
		let (id, item) = (id.to_string(), item.id.to_string());
		let docs = (0..count).map(move |n| doc! { "_id": format!("{id}/{n}"), "i": { "item": [&item] } });
		let guild = &guild;
		async move { Outcome::Ok(guild.data().await?.collection::<Document>(name).insert_many(docs).await?) }
	};
	there("comments", 9_999).await?;
	there("artifacts", 998).await?;
	worker.create_comment(id, &item.id, &comment("The last one"), &random()).await?;
	full(worker.create_comment(id, &item.id, &comment("Too many"), &random()).await, StopReason::CommentsPerWorkItem);
	full(
		office.person.create_comment(id, &item.id, &comment("Me too"), &random()).await,
		StopReason::CommentsPerWorkItem,
	);
	worker.create_artifact(id, &item.id, &report("https://example.com/1"), &random()).await?;

	// A result with too many is refused as a whole, and the worker can send it with fewer.
	let submit = |count: usize| Submit {
		result: Submission { summary: "Done".into(), output: None },
		artifacts: vec![report("https://example.com/2"); count],
		model: None,
		usage: None,
		continuation: None,
	};
	full(worker.submit_run(&Held::from(&briefing), &submit(2), &random()).await, StopReason::ArtifactsPerWorkItem);
	let done = worker.submit_run(&Held::from(&briefing), &submit(1), &random()).await?;
	assert_eq!(done.status, Status::Completed);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_holder_and_people_add_artifacts() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let (briefing, worker) = hold(&office, 0, &item).await?;
	let add = async |who: &Client, uri: &str| who.create_artifact(id, &item.id, &report(uri), &random()).await;
	let good = "https://example.com/report";
	let by_agent = add(&worker, good).await?;
	assert_eq!((&by_agent.run_id, &by_agent.uri), (&Some(briefing.run.id.clone()), &good.to_owned()));
	let by_person = add(&office.person, good).await?;
	assert_eq!(by_person.run_id, None);
	assert_eq!(code(add(&office.person, "https://a:b@example.com").await), Some(ErrorCode::InvalidRequest));
	assert_eq!(code(add(&office.worker(0), good).await), Some(ErrorCode::PreconditionRequired));
	let (_, elsewhere) = hold(&office, 0, &office.assign(0).await?).await?;
	assert_eq!(code(add(&elsewhere, good).await), Some(ErrorCode::Forbidden));
	let runtime = office.runtime.as_runtime(&office.runtime_id);
	assert_eq!(code(add(&runtime, good).await), Some(ErrorCode::Forbidden));

	// Someone who may read all work still adds nothing to it.
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkspaceRead];
	office.person.put_connection(id, &office.runtime_id, &PutConnection::new(scopes)).await?;
	let (_, reader) = hold(&office, 1, &office.assign(1).await?).await?;
	assert_eq!(code(add(&reader, good).await), Some(ErrorCode::Forbidden));
	let seen = reader.create_comment(id, &item.id, &comment("Hi"), &random()).await;
	assert_eq!(code(seen), Some(ErrorCode::Forbidden));

	// The result brings its own, and nothing is added after the end. A comment still is.
	let result = Submission { summary: "Done".into(), output: None };
	let done = Submit { result, artifacts: vec![report(good)], model: None, usage: None, continuation: None };
	office.worker(0).submit_run(&Held::from(&briefing), &done, &random()).await?;
	assert_eq!(code(add(&office.person, good).await), Some(ErrorCode::InvalidState));
	office.person.create_comment(id, &item.id, &comment("Thanks"), &random()).await?;
	let all = office.person.list_artifacts(id, &item.id, &PageQuery::default()).await?.items;
	assert_eq!((all.len(), &all[..2]), (3, &[by_agent, by_person][..]));
	assert_eq!(all[2].run_id, Some(briefing.run.id));
	let heard = bodies(&office.person, &office).await?;
	assert_eq!(heard.iter().filter(|body| matches!(body, EventBody::ArtifactCreated(_))).count(), 3);
	guild.clean().await
}
