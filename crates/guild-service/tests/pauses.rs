//! Pauses, what ends them, and work that goes in circles.

mod support;

use std::time::Duration;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::{Limits, Party, Timestamp, Usage, Used},
		error::ErrorCode,
		event::{EventBody, WorkMoved},
		ids::RunId,
		lifecycle::{Cause, Status},
		operation::EventQuery,
		org::{PutMember, Role},
		runtime::Delivery,
		work::*,
	},
};
use serde_json::{Value, json};
use support::*;

async fn open(guild: &Guild, agents: usize, at_once: u32) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, at_once).await
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn pause(until: WaitFor) -> Pause {
	Pause { until, continuation: None, usage: None }
}

fn sign_in() -> WaitFor {
	WaitFor::Authorization { reason: "Sign in".into(), url: Some("https://example.com/grant".into()) }
}

fn after(seconds: i64) -> WaitFor {
	WaitFor::Time { until: Timestamp(jiff::Timestamp::now() + jiff::SignedDuration::from_secs(seconds)) }
}

fn resume(run: Option<&Held>) -> Resume {
	Resume { run_id: run.map(|run| run.run_id.clone()), note: "Granted".into() }
}

async fn check_restart_keeps_pause(office: &Office, item: &WorkItem) -> Outcome {
	let before = read(office, item).await?;
	assert_eq!(before.status, Status::Waiting);
	let restart = SendGuidance { text: "Use the new plan".into(), to: Recipient::Worker, restart: true };
	let sent = office.person.send_guidance(&office.workspace.id, &item.id, &restart, &random()).await?;
	assert_eq!(sent.effect, Some(GuidanceEffect::NextStart));
	assert_eq!(read(office, item).await?, before);
	Ok(())
}

fn text(text: &str) -> AnswerAsk {
	AnswerAsk { answer: Answer::Question { text: text.into(), note: None }, usage: None }
}

fn close() -> Close {
	Close { outcome: CloseAs::Canceled, reason: String::new() }
}

async fn take(office: &Office, agent: usize, item: &WorkItem) -> Outcome<(Briefing, Held)> {
	let run = office.worker(agent).claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?;
	let held = Held::from(&run);
	Ok((run, held))
}

async fn read(office: &Office, item: &WorkItem) -> Outcome<WorkItem> {
	Ok(office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?)
}

/// The paused run that the work item names, which is the same one in a list.
async fn paused_run(office: &Office, item: &WorkItem) -> Outcome<Option<RunId>> {
	let listed = office.person.list_work_items(&office.workspace.id, &WorkItemQuery::default()).await?.items;
	let listed = listed.into_iter().find(|listed| listed.id == item.id).ok_or("it is not in the list")?;
	let named = read(office, item).await?.paused_run_id;
	assert_eq!(listed.paused_run_id, named);
	Ok(named)
}

/// Every resume of this work item that its runtime was told of.
async fn resumes(office: &Office, item: &WorkItem) -> Outcome<Vec<WorkMoved>> {
	let query = EventQuery { limit: Some(200), ..Default::default() };
	let events = office.worker(0).list_events(&office.workspace.id, &query).await?.items;
	let moves = events.into_iter().filter_map(|event| match event.body {
		EventBody::WorkItemMoved(moved) if moved.work_item.id == item.id && moved.cause == Cause::Resume => Some(moved),
		_ => None,
	});
	Ok(moves.collect())
}

/// Lets the work item have waited for longer.
async fn has_waited(guild: &Guild, office: &Office, item: &WorkItem, seconds: i64) -> Outcome {
	let key = format!("{}/{}", office.workspace.id, item.id);
	let since = jiff::Timestamp::now().as_millisecond() - seconds * 1000;
	guild.edit("work_items", &key, |doc| doc["paused_ms"] = since.into()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_ends_with_the_last_answer() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, 1).await?;
	let id = &office.workspace.id;
	let alice = office.person.get_me().await?.memberships[0].member_id.clone();
	let item = office.assign(0).await?;
	let next = office.assign(0).await?;
	let (_, held) = take(&office, 0, &item).await?;
	let worker = office.worker(0);
	let asker = worker.during(&held);
	let ask = async |to: Party| {
		let wanted = CreateAsk {
			to,
			text: "Which?".into(),
			choices: vec![],
			escalate_after_seconds: None,
			extensions: Default::default(),
		};
		asker.create_ask(id, &item.id, &wanted, &random()).await
	};
	let expert = Party::Agent(office.agents[1].id.clone());
	let (first, second) = (ask(expert.clone()).await?, ask(Party::Member(alice)).await?);
	let both = WaitFor::Asks { ask_ids: vec![first.id.clone(), second.id.clone()] };
	assert_eq!(read(&office, &next).await?.holds, [Hold::Capacity]);
	let wanted = Pause { continuation: Some("session 7".into()), ..pause(both.clone()) };
	let paused = worker.pause_run(&held, &wanted, &random()).await?;
	assert_eq!((paused.status, paused.waiting_for), (Status::Waiting, Some(both)));
	check_restart_keeps_pause(&office, &item).await?;
	assert_eq!((paused.run_id, paused.paused_run_id.as_ref()), (None, Some(&held.run_id)));
	assert_eq!(paused_run(&office, &item).await?.as_ref(), Some(&held.run_id));
	assert_eq!(office.person.get_run(id, &held.run_id).await?.state, RunState::Paused);
	// The run is over. It gives its place to other work, and its fence is worth nothing.
	assert_eq!(read(&office, &next).await?.holds, []);
	let beat = Heartbeat::default();
	assert_eq!(code(worker.heartbeat_run(&held, &beat).await), Some(ErrorCode::StaleFence));
	let again = worker.pause_run(&held, &pause(after(60)), &random()).await;
	assert_eq!(code(again), Some(ErrorCode::StaleFence));

	office.worker(1).answer_ask(id, &first.id, &text("blue"), &random()).await?;
	assert_eq!(read(&office, &item).await?.status, Status::Waiting);
	// A person ends it, so it does not count and nobody waits.
	office.person.answer_ask(id, &second.id, &text("red"), &random()).await?;
	let back = read(&office, &item).await?;
	assert_eq!((back.status, back.returns, back.holds, back.waiting_for), (Status::Queued, 0, vec![], None));
	assert_eq!(paused_run(&office, &item).await?, None);
	let (run, held) = take(&office, 0, &item).await?;
	assert_eq!(run.continuation.as_deref(), Some("session 7"));
	assert_eq!((run.asks.len(), run.run.fence.0), (2, 2));

	// An agent ends it, so it counts, and the work is on offer at once. A withdrawn ask ends a pause too.
	let asker = office.worker(0).during(&held);
	let wanted = CreateAsk {
		to: expert,
		text: "Which?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let third = asker.create_ask(id, &item.id, &wanted, &random()).await?;
	let fourth = asker.create_ask(id, &item.id, &wanted, &random()).await?;
	let ids = vec![third.id.clone(), fourth.id.clone()];
	worker.pause_run(&held, &pause(WaitFor::Asks { ask_ids: ids }), &random()).await?;
	office.person.cancel_ask(id, &third.id, &random()).await?;
	assert_eq!(read(&office, &item).await?.status, Status::Waiting);
	office.worker(1).answer_ask(id, &fourth.id, &text("green"), &random()).await?;
	let back = read(&office, &item).await?;
	assert_eq!((back.status, back.returns, back.holds), (Status::Queued, 1, vec![]));
	assert_eq!(resumes(&office, &item).await?.len(), 2);

	// The last ask can also be withdrawn.
	let (_, held) = take(&office, 0, &next).await?;
	let only = office.worker(0).during(&held).create_ask(id, &next.id, &wanted, &random()).await?;
	worker.pause_run(&held, &pause(WaitFor::Asks { ask_ids: vec![only.id.clone()] }), &random()).await?;
	office.person.cancel_ask(id, &only.id, &random()).await?;
	assert_eq!(read(&office, &next).await?.status, Status::Queued);

	// Only asks about this work item can be waited for, and nobody can pause on a decision.
	let (_, held) = take(&office, 0, &next).await?;
	for until in [WaitFor::Asks { ask_ids: vec![first.id.clone()] }, WaitFor::Decision { ask_id: first.id }] {
		let refused = worker.pause_run(&held, &pause(until), &random()).await;
		assert_eq!(code(refused), Some(ErrorCode::InvalidRequest));
	}
	assert_eq!(read(&office, &next).await?.status, Status::Working);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_ends_when_the_last_child_closes() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, 9).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let (_, held) = take(&office, 0, &item).await?;
	let worker = office.worker(0);
	let mut task = office.task(0);
	task.parent_id = Some(item.id.clone());
	let mut children = vec![];
	for _ in 0..4 {
		let child = worker.during(&held).create_work_item(id, &task, &random()).await?;
		children.push((take(&office, 0, &child).await?.1, child));
	}
	worker.pause_run(&held, &pause(WaitFor::Children { or_failed: false }), &random()).await?;
	assert_eq!(paused_run(&office, &item).await?.as_ref(), Some(&held.run_id));
	check_restart_keeps_pause(&office, &item).await?;

	// They all end at once, through both replicas, in three ways. The parent comes back once.
	let done = |held: &Held| {
		let result = Submission { summary: "Done".into(), output: None };
		let (held, worker) = (held.clone(), worker.clone());
		let done = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
		async move { worker.submit_run(&held, &done, &random()).await }
	};
	let failure = Failure { code: "broken".into(), message: "It broke".into() };
	let fail = Fail { failure, usage: None, retryable: false };
	let keys = [random(), random()];
	let gone = close();
	let ended = tokio::join!(
		done(&children[0].0),
		done(&children[1].0),
		worker.fail_run(&children[2].0, &fail, &keys[0]),
		office.person.close_work_item(id, &children[3].1.id, &gone, &keys[1]),
	);
	for ended in [ended.0, ended.1, ended.2, ended.3] {
		assert!(ended?.status.is_terminal());
	}
	let back = read(&office, &item).await?;
	assert_eq!((back.status, back.returns), (Status::Queued, 0));
	assert_eq!(resumes(&office, &item).await?.len(), 1);

	// Also when an agent closes the last one, which would count for any other wait.
	let (_, held) = until("the next offer", 15, async || Ok(take(&office, 0, &item).await.ok())).await?;
	let last = worker.during(&held).create_work_item(id, &task, &random()).await?;
	let below = take(&office, 0, &last).await?.1;
	worker.pause_run(&held, &pause(WaitFor::Children { or_failed: false }), &random()).await?;
	done(&below).await?;
	let back = read(&office, &item).await?;
	assert_eq!((back.status, back.returns), (Status::Queued, 0));

	// With no open child there is nothing to wait for. That counts, or the work would go round for ever.
	let (_, held) = until("the next offer", 15, async || Ok(take(&office, 0, &item).await.ok())).await?;
	let back = worker.pause_run(&held, &pause(WaitFor::Children { or_failed: false }), &random()).await?;
	assert_eq!((back.status, back.returns, back.holds), (Status::Queued, 1, vec![]));

	// Work that was slowed down for such pauses still comes back at once after its children.
	for holds in [vec![], vec![Hold::NotBefore]] {
		let (_, held) = take(&office, 0, &item).await?;
		let back = worker.pause_run(&held, &pause(WaitFor::Children { or_failed: false }), &random()).await?;
		assert_eq!((back.status, back.holds), (Status::Queued, holds));
	}
	let (_, held) = until("the next offer", 15, async || Ok(take(&office, 0, &item).await.ok())).await?;
	let last = worker.during(&held).create_work_item(id, &task, &random()).await?;
	let below = take(&office, 0, &last).await?.1;
	worker.pause_run(&held, &pause(WaitFor::Children { or_failed: false }), &random()).await?;
	done(&below).await?;
	let back = read(&office, &item).await?;
	assert_eq!((back.status, back.returns, back.holds), (Status::Queued, 3, vec![]));
	guild.clean().await
}

/// Fails for good.
fn gives_up() -> Fail {
	Fail { failure: Failure { code: "stuck".into(), message: "No way".into() }, usage: None, retryable: false }
}

/// The parts of this work, which its agent has already.
async fn parts(office: &Office, item: &WorkItem, held: &Held, count: usize) -> Outcome<Vec<(WorkItem, Held)>> {
	let mut task = office.task(0);
	task.parent_id = Some(item.id.clone());
	let mut parts = vec![];
	for _ in 0..count {
		let part = office.worker(0).during(held).create_work_item(&office.workspace.id, &task, &random()).await?;
		let (_, held) = take(office, 0, &part).await?;
		parts.push((part, held));
	}
	Ok(parts)
}

const OR_FAILED: WaitFor = WaitFor::Children { or_failed: true };

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_can_end_when_a_child_fails() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, 9).await?;
	let id = &office.workspace.id;
	let worker = office.worker(0);
	let (item, other) = (office.assign(0).await?, office.assign(0).await?);
	let (_, held) = take(&office, 0, &item).await?;
	let parts = parts(&office, &item, &held, 7).await?;
	let fail = async |n: usize| worker.fail_run(&parts[n].1, &gives_up(), &random()).await;
	let done = Submit {
		result: Submission { summary: "Done".into(), output: None },
		artifacts: vec![],
		model: None,
		usage: None,
		continuation: None,
	};
	let wait = async |held: &Held| worker.pause_run(held, &pause(OR_FAILED), &random()).await;

	// Another end of a part changes nothing.
	wait(&held).await?;
	worker.submit_run(&parts[0].1, &done, &random()).await?;
	office.person.close_work_item(id, &parts[1].0.id, &close(), &random()).await?;
	let still = read(&office, &item).await?;
	assert_eq!((still.status, still.waiting_for), (Status::Waiting, Some(OR_FAILED)));
	fail(2).await?;
	let back = read(&office, &item).await?;
	assert_eq!((back.status, back.returns, back.holds), (Status::Queued, 0, vec![]));

	// The next run reads of it, and the same failure does not end its pause.
	let (told, held) = take(&office, 0, &item).await?;
	let failed = told.related.iter().find(|part| part.work_item_id == parts[2].0.id).ok_or("it is not told")?;
	assert_eq!((failed.status, &failed.failure), (Status::Failed, &Some(gives_up().failure)));
	assert_eq!(wait(&held).await?.status, Status::Waiting);

	// Two at once bring it back once.
	let (one, two) = tokio::join!(fail(3), fail(4));
	one?;
	two?;
	assert_eq!(read(&office, &item).await?.status, Status::Queued);
	assert_eq!(resumes(&office, &item).await?.len(), 2);
	let (_, held) = take(&office, 0, &item).await?;
	assert_eq!(wait(&held).await?.status, Status::Waiting);
	assert_eq!(resumes(&office, &item).await?.len(), 2);
	fail(5).await?;

	// A pause without it goes on until every part is closed, also for a part that failed in the run.
	let (_, held) = take(&office, 0, &item).await?;
	worker.pause_run(&held, &pause(WaitFor::Children { or_failed: false }), &random()).await?;
	fail(6).await?;
	let back = read(&office, &item).await?;
	assert_eq!((back.status, back.returns), (Status::Queued, 0));

	let (_, held) = take(&office, 0, &other).await?;
	let below = self::parts(&office, &other, &held, 3).await?;
	let fail = async |n: usize| worker.fail_run(&below[n].1, &gives_up(), &random()).await;
	// One that fails in the run ends the pause after it, once. It waited for the others, so it does not count.
	fail(0).await?;
	let back = wait(&held).await?;
	assert_eq!((back.status, back.returns, back.holds), (Status::Queued, 0, vec![]));
	let (_, held) = take(&office, 0, &other).await?;
	worker.pause_run(&held, &pause(WaitFor::Children { or_failed: false }), &random()).await?;
	fail(1).await?;
	assert_eq!(read(&office, &other).await?.status, Status::Waiting);
	fail(2).await?;
	assert_eq!(read(&office, &other).await?.status, Status::Queued);
	// With no open part there is nothing to wait for, whatever failed before.
	let (_, held) = take(&office, 0, &other).await?;
	assert_eq!(wait(&held).await?.returns, 1);
	guild.clean().await
}

/// Whether a part failed before or after the run began is clear, whatever the clocks of the replicas say.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_child_ends_one_pause_whatever_the_clocks_say() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1, 9).await?;
	let id = &office.workspace.id;
	let worker = office.worker(0);
	let item = office.assign(0).await?;
	let (_, held) = take(&office, 0, &item).await?;
	let parts = parts(&office, &item, &held, 4).await?;
	let fail = async |n: usize| worker.fail_run(&parts[n].1, &gives_up(), &random()).await;
	let wait = async |held: &Held| worker.pause_run(held, &pause(OR_FAILED), &random()).await;
	assert_eq!(wait(&held).await?.status, Status::Waiting);
	fail(0).await?;

	// A replica whose clock is a minute ahead takes the next claim, and this one ends a part right after it.
	let ahead = |seconds| jiff::Timestamp::now() + jiff::SignedDuration::from_secs(seconds);
	let set_clock =
		async |at: String| guild.edit("workspaces", id.as_str(), |doc| doc["last_ids_at"] = at.into()).await;
	let (_, held) = take(&office, 0, &item).await?;
	let at = ahead(60).to_string();
	guild.edit("runs", &format!("{id}/{}", held.run_id), |doc| doc["run"]["started_at"] = at.clone().into()).await?;
	set_clock(at).await?;
	fail(1).await?;
	assert_eq!(wait(&held).await?.status, Status::Queued);

	// It ends a part, and then this one takes the claim.
	let at = ahead(120).to_string();
	let ended = format!("{id}/{}", parts[1].0.id);
	guild.edit("work_items", &ended, |doc| doc["item"]["closed_at"] = at.clone().into()).await?;
	set_clock(at).await?;
	let (_, held) = take(&office, 0, &item).await?;
	assert_eq!(wait(&held).await?.status, Status::Waiting);

	// An older version waits for every part. This one looks again some minutes after the pause.
	let key = format!("{id}/{}", item.id);
	guild.edit("work_items", &key, |doc| doc["item"]["waiting_for"] = json!({ "type": "children" })).await?;
	fail(2).await?;
	assert_eq!(read(&office, &item).await?.status, Status::Waiting);
	let due = jiff::Timestamp::now();
	let look = |doc: &mut Value| {
		doc["item"]["waiting_for"] = json!(OR_FAILED);
		doc["wake_ms"] = due.as_millisecond().into();
	};
	guild.edit_due(("work_items", "i.wake"), &key, due, look).await?;
	let back = until("the pause ends", 40, async || {
		Ok(Some(read(&office, &item).await?).filter(|now| now.status == Status::Queued))
	});
	assert_eq!(back.await?.returns, 0);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_resumes_only_the_time_pause_they_read() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, 1).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let worker = office.worker(0);
	let (_, first) = take(&office, 0, &item).await?;
	worker.pause_run(&first, &pause(after(3600)), &random()).await?;
	let wanted = Resume { run_id: paused_run(&office, &item).await?, note: String::new() };
	assert_eq!(wanted.run_id, Some(first.run_id));
	let resume = async || office.person.resume_work_item(id, &item.id, &wanted, &random()).await;
	let back = resume().await?;
	assert_eq!((back.status, back.returns, back.holds), (Status::Queued, 0, vec![]));
	let (_, second) = take(&office, 0, &item).await?;
	worker.pause_run(&second, &pause(after(3600)), &random()).await?;
	assert_eq!(code(resume().await), Some(ErrorCode::StaleFence));
	assert_eq!(paused_run(&office, &item).await?, Some(second.run_id));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_product_ends_its_own_authorization() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, 9).await?;
	let id = &office.workspace.id;
	let member = PutMember::new("Bob", Role::Member);
	office.person.put_member(id, "bob", &member).await?;
	let bob = client(&guild.url, "dev-person-bob");
	let runtime = office.runtime.as_runtime(&office.runtime_id);
	let worker = office.worker(0);
	let item = office.assign(0).await?;
	let (_, elsewhere) = take(&office, 0, &office.assign(0).await?).await?;
	let resumed =
		async |who: &Client, run: Option<&Held>| who.resume_work_item(id, &item.id, &resume(run), &random()).await;
	let (_, first) = take(&office, 0, &item).await?;
	let private = WaitFor::Authorization { reason: "Sign in".into(), url: Some("https://a:b@example.com".into()) };
	let refused = worker.pause_run(&first, &pause(private), &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::InvalidRequest));
	worker.pause_run(&first, &pause(sign_in()), &random()).await?;
	assert_eq!(code(resumed(&runtime, None).await), Some(ErrorCode::InvalidRequest));
	assert_eq!(code(resumed(&bob, None).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(resumed(&runtime, Some(&elsewhere)).await), Some(ErrorCode::Forbidden));
	assert_eq!(read(&office, &item).await?.status, Status::Waiting);
	assert_eq!(runtime.get_work_item(id, item.id.as_str()).await?.paused_run_id.as_ref(), Some(&first.run_id));
	let back = resumed(&runtime, Some(&first)).await?;
	assert_eq!(back.paused_run_id, None);
	assert_eq!((back.status, back.returns, back.holds), (Status::Queued, 1, vec![]));
	assert_eq!(code(resumed(&runtime, Some(&first)).await), Some(ErrorCode::StaleFence));
	assert_eq!(code(resumed(&office.person, None).await), Some(ErrorCode::InvalidState));

	// A person's word does not count and needs no run. An old run cannot end the wait of a later one.
	let (_, second) = until("the next offer", 15, async || Ok(take(&office, 0, &item).await.ok())).await?;
	worker.pause_run(&second, &pause(sign_in()), &random()).await?;
	assert_eq!(paused_run(&office, &item).await?.as_ref(), Some(&second.run_id));
	assert_eq!(code(resumed(&runtime, Some(&first)).await), Some(ErrorCode::StaleFence));
	let back = resumed(&office.person, None).await?;
	assert_eq!((back.status, back.returns, back.holds), (Status::Queued, 1, vec![]));

	// The approval comes first. The pause that follows ends at once, and the one after it does not.
	let (_, third) = take(&office, 0, &item).await?;
	assert_eq!(paused_run(&office, &item).await?, None);
	let back = resumed(&office.person, Some(&third)).await?;
	assert_eq!((back.status, back.run_id.as_ref()), (Status::Working, Some(&third.run_id)));
	let back = worker.pause_run(&third, &pause(sign_in()), &random()).await?;
	assert_eq!((back.status, back.returns, back.holds), (Status::Queued, 1, vec![]));
	let (_, fourth) = take(&office, 0, &item).await?;
	assert_eq!(worker.pause_run(&fourth, &pause(sign_in()), &random()).await?.status, Status::Waiting);

	// A long pause is on offer at once, also when a runtime ends it.
	has_waited(&guild, &office, &item, 61).await?;
	let back = resumed(&runtime, Some(&fourth)).await?;
	assert_eq!((back.status, back.returns, back.holds), (Status::Queued, 2, vec![]));

	// Only the last answer ends a wait for answers.
	let (_, fifth) = take(&office, 0, &item).await?;
	let to = Party::Member(office.workspace.escalation_contact.clone());
	let wanted = CreateAsk {
		to,
		text: "Which?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = worker.during(&fifth).create_ask(id, &item.id, &wanted, &random()).await?;
	worker.pause_run(&fifth, &pause(WaitFor::Asks { ask_ids: vec![ask.id] }), &random()).await?;
	for refused in [resumed(&office.person, None).await, resumed(&runtime, Some(&fifth)).await] {
		assert_eq!(code(refused), Some(ErrorCode::InvalidState));
	}
	guild.clean().await
}

/// The replica that took the pause dies. The other one ends the pause when its time comes.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_outlives_its_replica() -> Outcome {
	let mut guild = Guild::start(2).await?;
	let office = open(&guild, 1, 9).await?;
	let id = &office.workspace.id;
	let (item, other) = (office.assign(0).await?, office.assign(0).await?);
	let (_, held) = take(&office, 0, &item).await?;
	let (_, asking) = take(&office, 0, &other).await?;
	let worker = office.worker(0);
	let to = Party::Member(office.workspace.escalation_contact.clone());
	let wanted = CreateAsk {
		to,
		text: "Which?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = worker.during(&asking).create_ask(id, &other.id, &wanted, &random()).await?;
	worker.pause_run(&asking, &pause(WaitFor::Asks { ask_ids: vec![ask.id.clone()] }), &random()).await?;
	let paused = worker.pause_run(&held, &pause(after(3)), &random()).await?;
	assert_eq!(paused.status, Status::Waiting);
	guild.replicas[0].kill().await;

	// An older version withdrew this ask and did not know that work waits for it.
	guild.edit("asks", &format!("{id}/{}", ask.id), |doc| doc["ask"]["state"] = "canceled".into()).await?;
	let key = format!("{id}/{}", other.id);
	let due = jiff::Timestamp::now();
	let wake = |doc: &mut Value| doc["wake_ms"] = due.as_millisecond().into();
	guild.edit_due(("work_items", "i.wake"), &key, due, wake).await?;

	let person = client(&guild.replicas[1].url, "dev-person-alice");
	for item in [&item, &other] {
		let back = until("the pause ends", 40, async || {
			let now = person.get_work_item(id, item.id.as_str()).await?;
			Ok(Some(now).filter(|now| now.status == Status::Queued))
		});
		assert_eq!(back.await?.returns, 1);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_that_goes_in_circles_stops() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, 9).await?;
	let id = &office.workspace.id;
	let worker = office.worker(0);
	let mut task = office.task(0);
	task.limits = Limits { max_returns: Some(5), ..Default::default() };
	let item = office.person.create_work_item(id, &task, &random()).await?;
	let calm = office.person.create_work_item(id, &task, &random()).await?;

	// The first two short pauses bring it back at once, and the third does not. A long one starts anew.
	let (_, oldest) = take(&office, 0, &item).await?;
	let short = worker.pause_run(&oldest, &pause(after(-1)), &random()).await?;
	assert_eq!((short.returns, short.holds), (1, vec![]));
	let (_, held) = take(&office, 0, &item).await?;
	let short = worker.pause_run(&held, &pause(after(-1)), &random()).await?;
	assert_eq!((short.returns, short.holds), (2, vec![]));
	let (_, held) = take(&office, 0, &item).await?;
	let short = worker.pause_run(&held, &pause(after(-1)), &random()).await?;
	assert_eq!((short.returns, short.holds), (3, vec![Hold::NotBefore]));
	let began = std::time::Instant::now();
	let (_, held) = until("the next offer", 15, async || Ok(take(&office, 0, &item).await.ok())).await?;
	assert!(began.elapsed() > Duration::from_secs(8), "it was on offer after {:?}", began.elapsed());
	worker.pause_run(&held, &pause(sign_in()), &random()).await?;
	has_waited(&guild, &office, &item, 3600).await?;
	worker.resume_work_item(id, &item.id, &resume(Some(&held)), &random()).await?;
	let (_, held) = take(&office, 0, &item).await?;
	let stopped = worker.pause_run(&held, &pause(after(-1)), &random()).await?;
	assert_eq!((stopped.status, stopped.returns), (Status::Waiting, 5));
	let Some(WaitFor::Decision { ask_id }) = stopped.waiting_for else { return Err("nobody was asked".into()) };
	assert_eq!((stopped.paused_run_id, paused_run(&office, &item).await?), (None, None));
	for (who, run) in [(&worker, &held), (&office.person, &held), (&worker, &oldest)] {
		let refused = who.resume_work_item(id, &item.id, &resume(Some(run)), &random()).await;
		assert_eq!(code(refused), Some(ErrorCode::InvalidState));
	}
	assert_eq!(take(&office, 0, &calm).await?.0.work_item.returns, 0);

	// The person lets it go on. It is on offer at once and gets one more full allowance.
	let answer = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	office.person.answer_ask(id, &ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
	let (_, held) = take(&office, 0, &item).await?;
	let back = worker.pause_run(&held, &pause(after(-1)), &random()).await?;
	assert_eq!((back.status, back.returns, back.holds), (Status::Queued, 6, vec![]));

	// The next short pause would be the third in a row, but a person ends the one before it.
	let (_, held) = take(&office, 0, &item).await?;
	worker.pause_run(&held, &pause(sign_in()), &random()).await?;
	office.person.resume_work_item(id, &item.id, &resume(None), &random()).await?;
	let (_, held) = take(&office, 0, &item).await?;
	let back = worker.pause_run(&held, &pause(after(-1)), &random()).await?;
	assert_eq!((back.returns, back.holds), (7, vec![]));
	guild.clean().await
}

/// What a run reports with its pause is kept. The decision takes the place of the wait.
#[tokio::test(flavor = "multi_thread")]
async fn a_pause_over_the_spend_limit_stops() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1, 9).await?;
	let id = &office.workspace.id;
	let mut task = office.task(0);
	task.limits = Limits { max_spend_micros_per_root: Some(100), ..Default::default() };
	let item = office.person.create_work_item(id, &task, &random()).await?;
	let (_, held) = take(&office, 0, &item).await?;
	let usage = Usage { spend_micros: 100, ..Default::default() };
	let wanted = Pause { usage: Some(usage), ..pause(after(3600)) };
	let stopped = office.worker(0).pause_run(&held, &wanted, &random()).await?;
	assert!(matches!(stopped.waiting_for, Some(WaitFor::Decision { .. })), "{:?}", stopped.waiting_for);
	let run = office.person.get_run(id, &held.run_id).await?;
	let of_item = Used { runs_of_unknown_cost: Some(0), ..usage.into() };
	assert_eq!((stopped.usage, run.usage, run.state), (of_item, usage.into(), RunState::Paused));
	guild.clean().await
}

/// One more full allowance is given, however far past the limit the work already was.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_counts_also_far_past_the_limit_of_a_root() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1, 9).await?;
	let id = &office.workspace.id;
	let mut task = office.task(0);
	task.limits = Limits { max_spend_micros_per_root: Some(100), ..Default::default() };
	let item = office.person.create_work_item(id, &task, &random()).await?;
	let (_, held) = take(&office, 0, &item).await?;
	let usage = Some(Usage { spend_micros: 250, ..Default::default() });
	office.worker(0).heartbeat_run(&held, &Heartbeat { usage, ..Default::default() }).await?;
	let stopped = office.person.get_work_item(id, item.id.as_str()).await?;
	let Some(WaitFor::Decision { ask_id }) = stopped.waiting_for else { panic!("it does not wait for a person") };
	let answer = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	office.person.answer_ask(id, &ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
	assert_eq!(office.person.get_work_item(id, item.id.as_str()).await?.holds, []);
	take(&office, 0, &item).await?;
	guild.clean().await
}
