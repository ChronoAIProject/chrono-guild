//! A queue that is too long to look at in one transaction, and work for which too many others wait.

mod support;

use std::{collections::BTreeMap, time::Duration};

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
		Self::on(Guild::start(1).await?).await
	}

	async fn on(guild: Guild) -> Outcome<Self> {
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

	/// The offers of all these come again at this time, and not five minutes after the last one.
	async fn repeat_at(&self, items: &[WorkItem], at: jiff::Timestamp) -> Outcome {
		let again = |doc: &mut Value| doc["wake_ms"] = at.as_millisecond().into();
		let edit = async |item: &WorkItem| {
			let key = format!("{}/{}", item.workspace_id, item.id);
			self.guild.edit_due(("work_items", "i.wake"), &key, at, again).await
		};
		few_at_a_time(items.iter().map(edit)).await.map(drop)
	}

	/// How often each of them was on offer.
	async fn offers(&self) -> Outcome<BTreeMap<WorkItemId, usize>> {
		let mut offers = BTreeMap::new();
		for doc in self.guild.all("events").await? {
			if let EventBody::WorkItemOffered(offered) = serde_json::from_value::<Event>(doc["event"].clone())?.body {
				*offers.entry(offered.work_item.id).or_default() += 1;
			}
		}
		Ok(offers)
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

/// The database is far away here. One step for each offer would take half a minute, and the other workspace would wait.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_queue_does_not_hold_up_another_workspace() -> Outcome {
	let line = Line::to(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let setup = Setup::on(Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?).await?;
	let people = [client(&setup.guild.url, "dev-person-alice"), client(&setup.guild.url, "dev-service-svc")];
	let other = Office::open_as(people, Delivery::Stream, 1, 1).await?;
	assert!(setup.offers().await?.values().all(|times| *times == 1));

	let at = jiff::Timestamp::now() + Duration::from_secs(15);
	let later = Timestamp(at + Duration::from_millis(1));
	let task = CreateWorkItem { not_before: Some(later), ..other.task(0) };
	let item = other.person.create_work_item(&other.workspace.id, &task, &random()).await?;
	assert_eq!(item.holds, [Hold::NotBefore]);
	setup.repeat_at(&setup.queue, at).await?;
	assert!(jiff::Timestamp::now() < at, "the computer is too slow for this test");
	line.slow(Duration::from_millis(10));
	until("the other workspace gets its offer", 15 + 12, async || {
		let item = other.person.get_work_item(&other.workspace.id, item.id.as_str()).await?;
		Ok(item.holds.is_empty().then_some(()))
	})
	.await?;
	line.slow(Duration::ZERO);

	let offers = until("each offer came again", 60, async || {
		let offers = setup.offers().await?;
		Ok(setup.queue.iter().all(|item| offers[&item.id] > 1).then_some(offers))
	})
	.await?;
	assert!(setup.queue.iter().all(|item| offers[&item.id] == 2), "{offers:?}");
	setup.guild.clean().await
}

/// The others go without it, and it holds up none of them.
#[tokio::test(flavor = "multi_thread")]
async fn one_that_cannot_go_on_does_not_keep_those_that_are_due_with_it() -> Outcome {
	let setup = Setup::new().await?;
	let (few, at) = (&setup.queue[..5], jiff::Timestamp::now() + Duration::from_secs(4));
	let broken = format!("{}/{}", few[2].workspace_id, few[2].id);
	setup
		.guild
		.edit("work_items", &broken, |doc| doc["item"]["assignee"]["id"] = "agt_00000000000000000000000000".into())
		.await?;
	setup.repeat_at(few, at).await?;
	until("the others are on offer again", 30, async || {
		let offers = setup.offers().await?;
		let again: Vec<_> = few.iter().map(|item| offers[&item.id]).collect();
		Ok((again == [2, 2, 1, 2, 2]).then_some(()))
	})
	.await?;
	setup.guild.clean().await
}

/// Nobody took any of them in time, so a person is asked about each. That is the longest way a timed step goes.
#[tokio::test(flavor = "multi_thread")]
async fn offers_that_run_out_together_go_to_a_person_once_each() -> Outcome {
	let guild = Guild::start(1).await?;
	let people = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(people, Delivery::Stream, 1, 5).await?;
	let id = &office.workspace.id;
	let limits = Limits { max_unclaimed_seconds: Some(60), ..Default::default() };
	let task = CreateWorkItem { limits, ..office.task(0) };
	let items = few_at_a_time(
		(0..5).map(|_| async { Outcome::Ok(office.person.create_work_item(id, &task, &random()).await?) }),
	)
	.await?;
	let at = jiff::Timestamp::now() + Duration::from_secs(6);
	let runs_out = |doc: &mut Value| {
		doc["offered_since_ms"] = (at.as_millisecond() - 60_000).into();
		doc["wake_ms"] = at.as_millisecond().into();
	};
	for item in &items {
		guild.edit_due(("work_items", "i.wake"), &format!("{id}/{}", item.id), at, runs_out).await?;
	}
	assert!(jiff::Timestamp::now() < at, "the computer is too slow for this test");
	let asked = async || {
		let mut asked = BTreeMap::new();
		for doc in guild.all("asks").await? {
			*asked.entry(doc["ask"]["work_item_id"].to_string()).or_insert(0) += 1;
		}
		Outcome::Ok(asked.into_values().collect::<Vec<_>>())
	};
	until("a person is asked about each", 30, async || Ok((asked().await?.len() == 5).then_some(()))).await?;
	for item in &items {
		assert_eq!(office.person.get_work_item(id, item.id.as_str()).await?.status, Status::Waiting);
	}
	// Another look finds nothing more.
	tokio::time::sleep(Duration::from_secs(6)).await;
	assert_eq!(asked().await?, [1; 5]);
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_and_questions_that_are_late_together_are_told_once_each() -> Outcome {
	let guild = Guild::start(2).await?;
	let people = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(people, Delivery::Stream, 2, 5).await?;
	let id = &office.workspace.id;
	let mut both = vec![];
	for _ in 0..5 {
		let item = office.assign(0).await?;
		let held = Held::from(&office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await?);
		let question = json!({ "to": { "type": "agent", "id": office.agents[1].id }, "text": "Which colour?" });
		let question = serde_json::from_value(question)?;
		let ask = office.worker(0).during(&held).create_ask(id, &item.id, &question, &random()).await?;
		both.push((format!("{id}/{}", item.id), format!("{id}/{}", ask.id)));
	}
	let at = jiff::Timestamp::now() + Duration::from_secs(6);
	for (item, ask) in &both {
		guild.edit_due(("work_items", "i.due"), item, at, |doc| doc["item"]["due_at"] = at.to_string().into()).await?;
		let late = |doc: &mut Value| doc["ask"]["escalates_at"] = at.to_string().into();
		guild.edit_due(("asks", "i.late"), ask, at, late).await?;
	}
	assert!(jiff::Timestamp::now() < at, "the computer is too slow for this test");
	let told = async || {
		let (mut late, mut moved) = (BTreeMap::new(), BTreeMap::new());
		for doc in guild.all("events").await? {
			match serde_json::from_value::<Event>(doc["event"].clone())?.body {
				EventBody::WorkItemOverdue(notice) => *late.entry(notice.work_item.id).or_insert(0) += 1,
				EventBody::AskEscalated(changed) => *moved.entry(changed.id).or_insert(0) += 1,
				_ => {}
			}
		}
		Outcome::Ok([late.into_values().collect::<Vec<_>>(), moved.into_values().collect()])
	};
	until("all of them are told", 30, async || Ok(told().await?.iter().all(|told| told.len() == 5).then_some(())))
		.await?;
	// Another look finds nothing more.
	tokio::time::sleep(Duration::from_secs(6)).await;
	assert_eq!(told().await?, [[1; 5], [1; 5]]);
	check_records(&guild).await?;
	guild.clean().await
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
	async fn new(blockers: usize, items: usize, size: usize, blocker_failed: Option<BlockerFailed>) -> Outcome<Self> {
		let line = Line::to(mongodb_port()).await?;
		let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
		let guild = Guild::with(2, vec![("GUILD_MONGODB_URL", url)]).await?;
		let people = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let office = Office::open_as(people, Delivery::Stream, 2, 9).await?;
		let blockers = few_at_a_time((0..blockers).map(|_| office.assign(0))).await?;
		let task = CreateWorkItem {
			blocker_failed,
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
		let waiting = Waiting::new(1, many, size, None).await?;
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
	let mut waiting = Waiting::new(1, MANY, 0, None).await?;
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
	let waiting = Waiting::new(2, MANY, 0, None).await?;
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
	let waiting = Waiting::new(1, MANY, 0, None).await?;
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

/// The blocker fails, and somebody starts it again before all have heard. When it completes, fewer wait for it.
#[tokio::test(flavor = "multi_thread")]
async fn those_who_missed_the_first_end_hear_of_the_second_once() -> Outcome {
	const FIRST_PART: usize = 100;
	let waiting = Waiting::new(1, FIRST_PART + 10, 0, None).await?;
	let Waiting { office, items, blockers, .. } = &waiting;
	let (id, person) = (&office.workspace.id, &office.person);
	let held = waiting.hold(0).await?;
	waiting.line.hold(NEXT_PART);
	let failure = Failure { code: "broken".into(), message: "No".into() };
	office.worker(0).fail_run(&held, &Fail { failure, retryable: false, usage: None }, &random()).await?;
	assert_eq!(waiting.last().await?, [Hold::Blocked]);
	person.start_work_item(id, &blockers[0].id, &random()).await?;
	let no_longer = async |item: &WorkItem| person.remove_blocker(id, &item.id, &blockers[0].id).await;
	few_at_a_time(items[..20].iter().map(no_longer)).await?;
	let held = waiting.hold(0).await?;
	waiting.complete(&held).await?;
	waiting.line.hold(Stall::Nothing);
	waiting.all_heard().await?;
	let heard = waiting.heard().await?;
	for item in &items[FIRST_PART..] {
		let heard = &heard[&item.id];
		assert!(matches!(heard[..], [Heard::Left(0, _), Heard::Offered]), "{}: {heard:?}", item.id);
	}
	check_records(&waiting.guild).await?;
	waiting.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_blocker_cancels_its_dependents_in_batches() -> Outcome {
	let waiting = Waiting::new(1, MANY, 0, Some(BlockerFailed::Cancel)).await?;
	let (id, person) = (&waiting.office.workspace.id, &waiting.office.person);
	let run = waiting.hold(0).await?;
	let failure = Failure { code: "no_result".into(), message: "No result".into() };
	waiting.line.hold(NEXT_PART);
	waiting.office.worker(0).fail_run(&run, &Fail { failure, retryable: false, usage: None }, &random()).await?;
	assert_eq!(waiting.last().await?, [Hold::Blocked]);
	waiting.line.hold(Stall::Nothing);
	waiting.all_heard().await?;
	let query = WorkItemQuery { status: Some(Status::Canceled), limit: Some(200), ..Default::default() };
	let first = person.list_work_items(id, &query).await?;
	let more = WorkItemQuery { cursor: first.next_cursor, ..query };
	assert_eq!(first.items.len() + person.list_work_items(id, &more).await?.items.len(), MANY);
	assert!(waiting.guild.all("asks").await?.is_empty());
	check_records(&waiting.guild).await?;
	waiting.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chain_of_cancellations_shares_one_batch_per_transaction() -> Outcome {
	for (length, size) in [(MANY, 0), (60, 60_000)] {
		let waiting = Waiting::new(1, 0, 0, None).await?;
		let Waiting { office, guild, blockers, .. } = &waiting;
		let (id, person) = (&office.workspace.id, &office.person);
		let mut last = blockers[0].clone();
		let mut task = CreateWorkItem {
			blocker_failed: Some(BlockerFailed::Cancel),
			input: (size > 0).then(|| json!("x".repeat(size))),
			..office.task(1)
		};
		let mut previous = BTreeMap::new();
		for _ in 0..length {
			task.blocked_by = vec![last.id];
			let dependent = person.create_work_item(id, &task, &random()).await?;
			previous.insert(dependent.id.clone(), last.key);
			last = dependent;
		}
		let run = waiting.hold(0).await?;
		let failure = Failure { code: "no_result".into(), message: "No result".into() };
		waiting.line.hold(NEXT_PART);
		office.worker(0).fail_run(&run, &Fail { failure, retryable: false, usage: None }, &random()).await?;
		let items = guild.data().await?.collection::<Document>("work_items");
		let canceled = async || items.count_documents(doc! { "i.status": "canceled" }).await;
		let first = canceled().await?;
		if size == 0 {
			assert_eq!(first, 100);
		} else {
			assert!(
				(1..=(2_u64 << 20).div_ceil(size as u64)).contains(&first),
				"{first} large items in the first transaction"
			);
		}
		assert_eq!(person.get_work_item(id, last.id.as_str()).await?.holds, [Hold::Blocked]);
		waiting.line.hold(Stall::Nothing);
		until("the whole chain closed", 60, async || Ok((canceled().await? == length as u64).then_some(()))).await?;
		waiting.all_heard().await?;
		let actor = &office.agents[0].id;
		let mut events = BTreeMap::new();
		for doc in guild.all("events").await? {
			let event: Event = serde_json::from_value(doc["event"].clone())?;
			if let EventBody::WorkItemMoved(moved) = event.body
				&& moved.cause == Cause::Cancel
			{
				assert_eq!(event.actorid.as_deref(), Some(actor.as_str()));
				assert!(events.insert(moved.work_item.id, event.sequence).is_none());
			}
		}
		for doc in guild.all("history").await? {
			if doc["entry"]["change"]["cause"] == "cancel" {
				let item: WorkItemId = serde_json::from_value(doc["work_item_id"].clone())?;
				let entry: HistoryEntry = serde_json::from_value(doc["entry"].clone())?;
				assert_eq!(entry.actor, Actor::Agent(actor.clone()));
				assert_eq!(events.remove(&item), Some(entry.sequence));
				assert!(entry.note.unwrap().contains(&previous.remove(&item).unwrap()));
			}
		}
		assert!(previous.is_empty() && events.is_empty());
		waiting.guild.clean().await?;
	}
	Ok(())
}
