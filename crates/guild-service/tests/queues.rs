//! A queue that is too long to look at in one transaction, and work for which too many others wait.

mod support;

use std::collections::BTreeMap;

use guild_client::{
	Held,
	contract::{common::*, erasure::*, error::ErrorCode, event::*, ids::WorkItemId, lifecycle::*, runtime::*, work::*},
};
use mongodb::bson::{Document, doc};
use serde_json::{Value, json};
use support::*;

const MANY: usize = 260;

/// Only the search for a closed work item that has not told all of those that wait for it.
const NEXT_PART: Stall = Stall::With(b"i.telling\0");

struct Setup {
	guild: Guild,
	office: Office,
	queue: Vec<WorkItem>,
}

impl Setup {
	/// One agent that takes one work item at a time, with a long queue.
	async fn new() -> Outcome<Self> {
		let guild = Guild::start(1).await?;
		let people = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let office = Office::open_as(people, Delivery::Stream, 1, 1).await?;
		let queue = few_at_a_time((0..MANY).map(|_| office.assign(0))).await?;
		Ok(Self { guild, office, queue })
	}

	async fn count(&self, what: impl Fn(&WorkItem) -> bool) -> Outcome<usize> {
		let items = self.guild.all("work_items").await?;
		let items = items.into_iter().map(|doc| serde_json::from_value::<WorkItem>(doc["item"].clone()));
		Ok(items.collect::<Result<Vec<_>, _>>()?.iter().filter(|item| what(item)).count())
	}

	async fn reach(&self, what: &str, wanted: usize, fits: impl Fn(&WorkItem) -> bool) -> Outcome {
		until(what, 60, async || Ok((self.count(&fits).await? == wanted).then_some(()))).await
	}
}

fn offered(item: &WorkItem) -> bool {
	item.status == Status::Queued && item.holds.is_empty()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_agent_gets_nothing_more_from_a_long_queue() -> Outcome {
	let setup = Setup::new().await?;
	let (id, worker) = (&setup.office.workspace.id, setup.office.worker(0));
	let held = Held::from(&worker.claim_work_item(id, &setup.queue[0].id, &claim(None), &random()).await?);
	// Most of the queue still looks as if it were on offer.
	for item in setup.queue.iter().rev().take(20) {
		let refused = worker.claim_work_item(id, &item.id, &claim(None), &random()).await.unwrap_err();
		assert_eq!(refused.code(), Some(ErrorCode::NotClaimable));
	}
	assert_eq!(
		setup.office.person.get_agent(id, &setup.office.agents[0].id, &Default::default()).await?.active_runs,
		1
	);
	setup.reach("the queue waits for the agent", MANY - 1, |item| item.holds == [Hold::Capacity]).await?;

	let release = serde_json::from_value(json!({ "reason": "Later", "counts": false }))?;
	worker.release_run(&held, &release, &random()).await?;
	setup.reach("the queue is on offer again", MANY, offered).await?;
	assert!(setup.guild.all("queues").await?.is_empty());
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_queue_does_not_keep_a_runtime_connected() -> Outcome {
	let setup = Setup::new().await?;
	let (office, worker) = (&setup.office, setup.office.worker(0));
	let id = &office.workspace.id;
	worker.claim_work_item(id, &setup.queue[MANY - 1].id, &claim(None), &random()).await?;
	office.person.remove_connection(id, &office.runtime_id).await?;
	let refused = worker.claim_work_item(id, &setup.queue[MANY - 2].id, &claim(None), &random()).await;
	assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::NotFound));
	let running = office.person.get_work_item(id, setup.queue[MANY - 1].id.as_str()).await?;
	assert_eq!((running.run_id, running.assignee), (None, None), "what runs comes first");
	setup.reach("nobody has the work", MANY, |item| item.assignee.is_none() && item.status == Status::Waiting).await?;
	assert!(setup.guild.all("queues").await?.is_empty());
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_comes_back_keeps_what_was_not_taken_away_yet() -> Outcome {
	let setup = Setup::new().await?;
	let office = &setup.office;
	let (id, agent) = (&office.workspace.id, &office.agents[0]);
	let put = async |state| {
		let wanted = json!({ "name": agent.name, "state": state,
			"owner": { "type": "person", "id": "alice" }, "max_concurrent_runs": 1 });
		office.runtime.put_agent(id, &office.runtime_id, &agent.external_id, &serde_json::from_value(wanted)?).await?;
		Outcome::Ok(())
	};
	put(AgentState::Archived).await?;
	put(AgentState::Active).await?;
	until("the queue is done", 60, async || Ok(setup.guild.all("queues").await?.is_empty().then_some(()))).await?;
	let kept = setup.count(|item| item.assignee == Some(Assignee::Agent(agent.id.clone()))).await?;
	assert!(kept <= MANY - 100, "{kept}");
	assert_eq!(setup.count(offered).await?, kept);
	assert_eq!(setup.count(|item| item.status == Status::Waiting).await?, MANY - kept);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rest_of_a_queue_goes_with_its_workspace() -> Outcome {
	let setup = Setup::new().await?;
	let (guild, id) = (&setup.guild, &setup.office.workspace.id);
	let queues = guild.data().await?.collection::<Document>("queues");
	setup.office.worker(0).claim_work_item(id, &setup.queue[0].id, &claim(None), &random()).await?;
	let rest = queues.find_one(doc! {}).await?.ok_or("the queue was done too soon")?;
	let whole = CreateErasure {
		workspace_id: id.clone(),
		member: "alice".into(),
		erase_text: false,
		erase_workspace: true,
		new_owner: None,
	};
	let root = client(&guild.url, "dev-person-root");
	let erasure = root.create_erasure(&whole, &random()).await?;
	until("the workspace is gone", 30, async || Ok(guild.all("workspaces").await?.is_empty().then_some(()))).await?;
	// As a request does that began before the erasure and ends after it.
	queues.replace_one(doc! { "_id": rest.get_str("_id")? }, &rest).upsert(true).await?;
	until("the erasure is done", 200, async || {
		Ok((root.get_erasure(&erasure.id).await?.state == ErasureState::Done).then_some(()))
	})
	.await?;
	assert!(guild.all("queues").await?.is_empty());
	setup.guild.clean().await
}

/// Many work items that wait for the same ones, in the order of their ids.
struct Waiting {
	/// The way of all replicas to MongoDB. A test that looks between two parts holds the search for the next one, because
	/// all of them can be over before its next request.
	line: Line,
	guild: Guild,
	office: Office,
	blockers: Vec<WorkItem>,
	items: Vec<WorkItem>,
}

/// What a work item heard, in order. An offer has no number, and a blocker that completed says how many are left.
#[derive(Debug, PartialEq)]
enum Heard {
	Left(u32, Option<String>),
	Offered,
	Stopped,
}

impl Waiting {
	/// The first of two agents has the blockers.
	async fn new(blockers: usize, items: usize, size: usize) -> Outcome<Self> {
		let line = Line::to(mongodb_port()).await?;
		let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
		let guild = Guild::with(2, vec![("GUILD_MONGODB_URL", url)]).await?;
		let people = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let office = Office::open_as(people, Delivery::Stream, 2, 9).await?;
		let blockers = few_at_a_time((0..blockers).map(|_| office.assign(0))).await?;
		let task = CreateWorkItem {
			blocked_by: blockers.iter().map(|item| item.id.clone()).collect(),
			input: (size > 0).then(|| json!("x".repeat(size))),
			..office.task(1)
		};
		let create = async || office.person.create_work_item(&office.workspace.id, &task, &random()).await;
		let mut items = few_at_a_time((0..items).map(|_| create())).await?;
		items.sort_by(|one, other| one.id.cmp(&other.id));
		Ok(Self { line, guild, office, blockers, items })
	}

	async fn hold(&self, blocker: usize) -> Outcome<Held> {
		let (id, item) = (&self.office.workspace.id, &self.blockers[blocker].id);
		Ok(Held::from(&self.office.worker(0).claim_work_item(id, item, &claim(None), &random()).await?))
	}

	async fn complete(&self, held: &Held) -> Outcome {
		let result = Submission { summary: "Done".into(), output: None };
		let done = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
		assert_eq!(self.office.worker(0).submit_run(held, &done, &random()).await?.status, Status::Completed);
		Ok(())
	}

	/// The holds of the last one, as a caller reads them.
	async fn last(&self) -> Outcome<Vec<Hold>> {
		let id = self.items.last().unwrap().id.as_str();
		Ok(self.office.person.get_work_item(&self.office.workspace.id, id).await?.holds)
	}

	/// Waits until every one of them has heard.
	async fn all_heard(&self) -> Outcome {
		until("all of them heard", 60, async || {
			let stored = self.guild.all("work_items").await?;
			Ok(stored.iter().all(|doc| doc["telling"].is_null()).then_some(()))
		})
		.await
	}

	async fn heard(&self) -> Outcome<BTreeMap<WorkItemId, Vec<Heard>>> {
		let mut events = self.guild.all("events").await?;
		events.sort_by_key(|doc| doc["event"]["sequence"].to_string());
		let mut heard: BTreeMap<_, _> = self.items.iter().map(|item| (item.id.clone(), vec![])).collect();
		for doc in events {
			let event: Event = serde_json::from_value(doc["event"].clone())?;
			let (item, what) = match event.body {
				EventBody::WorkItemBlockersChanged(changed) => {
					(changed.work_item.id, Heard::Left(changed.open, event.actorid))
				}
				EventBody::WorkItemOffered(offered) => (offered.work_item.id, Heard::Offered),
				EventBody::WorkItemMoved(moved) if moved.cause == Cause::BlockerFailed => {
					(moved.work_item.id, Heard::Stopped)
				}
				_ => continue,
			};
			heard.entry(item).and_modify(|all| all.push(what));
		}
		Ok(heard)
	}
}

/// The answer to the one that closes does not wait for them. Until its turn comes, each of them says that it still waits.
#[tokio::test(flavor = "multi_thread")]
async fn many_that_wait_for_one_start_part_after_part() -> Outcome {
	// The second time they are few, and each is large.
	for (many, size) in [(MANY, 0), (40, 60_000)] {
		let waiting = Waiting::new(1, many, size).await?;
		let Waiting { office, items, .. } = &waiting;
		let (id, last) = (&office.workspace.id, items.last().unwrap());
		let held = waiting.hold(0).await?;
		waiting.line.hold(NEXT_PART);
		waiting.complete(&held).await?;
		let change = UpdateWorkItem { title: Some("Another".into()), ..Default::default() };
		let changed = office.person.update_work_item(id, &last.id, last.revision, &change, &random()).await?;
		assert_eq!((changed.status, changed.holds), (Status::Queued, vec![Hold::Blocked]), "{many} of {size}");
		let early = office.worker(1).claim_work_item(id, &last.id, &claim(None), &random()).await.unwrap_err();
		assert_eq!(early.code(), Some(ErrorCode::NotClaimable));

		waiting.line.hold(Stall::Nothing);
		waiting.all_heard().await?;
		assert_eq!(waiting.last().await?, []);
		let by = Some(office.agents[0].id.to_string());
		for (item, heard) in waiting.heard().await? {
			assert_eq!(heard, [Heard::Left(0, by.clone()), Heard::Offered], "{item}");
		}
		check_records(&waiting.guild).await?;
		waiting.guild.clean().await?;
	}
	Ok(())
}

/// Nothing is lost and nothing comes twice if the replicas die between two parts, and it does not matter who goes on.
#[tokio::test(flavor = "multi_thread")]
async fn those_who_still_wait_after_a_crash_start_once() -> Outcome {
	let mut waiting = Waiting::new(1, MANY, 0).await?;
	let held = waiting.hold(0).await?;
	waiting.line.hold(NEXT_PART);
	waiting.complete(&held).await?;
	for replica in &mut waiting.guild.replicas {
		replica.kill().await;
	}
	let left = |docs: &[Value]| docs.iter().filter(|doc| doc["item"]["holds"] == json!(["blocked"])).count();
	let left = left(&waiting.guild.all("work_items").await?);
	assert!((1..MANY).contains(&left), "{left} still wait");
	waiting.line.hold(Stall::Nothing);
	waiting.guild.add().await?;
	waiting.guild.add().await?;
	waiting.all_heard().await?;
	for (item, heard) in waiting.heard().await? {
		assert!(matches!(heard[..], [Heard::Left(0, _), Heard::Offered]), "{item}: {heard:?}");
	}
	check_records(&waiting.guild).await?;
	waiting.guild.clean().await
}

/// The second blocker closes while many have not heard of the first one.
#[tokio::test(flavor = "multi_thread")]
async fn each_hears_of_two_blockers_one_after_the_other() -> Outcome {
	let waiting = Waiting::new(2, MANY, 0).await?;
	let held = [waiting.hold(0).await?, waiting.hold(1).await?];
	waiting.line.hold(NEXT_PART);
	waiting.complete(&held[0]).await?;
	waiting.complete(&held[1]).await?;
	assert_eq!(waiting.last().await?, [Hold::Blocked]);
	waiting.line.hold(Stall::Nothing);
	waiting.all_heard().await?;
	for (item, heard) in waiting.heard().await? {
		assert!(matches!(heard[..], [Heard::Left(1, _), Heard::Left(0, _), Heard::Offered]), "{item}: {heard:?}");
	}
	check_records(&waiting.guild).await?;
	waiting.guild.clean().await
}

/// It ends without a result, so a person decides about each that waits for it.
#[tokio::test(flavor = "multi_thread")]
async fn many_that_wait_in_vain_each_get_one_decision() -> Outcome {
	let waiting = Waiting::new(1, MANY, 0).await?;
	let (id, person) = (&waiting.office.workspace.id, &waiting.office.person);
	let close = Close { outcome: CloseAs::Canceled, reason: "Not needed".into() };
	waiting.line.hold(NEXT_PART);
	person.close_work_item(id, &waiting.blockers[0].id, &close, &random()).await?;
	assert_eq!(waiting.last().await?, [Hold::Blocked]);
	waiting.line.hold(Stall::Nothing);
	waiting.all_heard().await?;
	for (item, heard) in waiting.heard().await? {
		assert_eq!(heard, [Heard::Stopped], "{item}");
	}
	let asks = waiting.guild.all("asks").await?;
	let asked: BTreeMap<_, _> = asks.iter().map(|doc| (doc["ask"]["work_item_id"].to_string(), ())).collect();
	assert_eq!((asks.len(), asked.len()), (MANY, MANY));
	waiting.guild.clean().await
}
