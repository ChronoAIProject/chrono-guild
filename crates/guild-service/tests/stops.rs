//! A platform administrator stops all work in one workspace, and ends that again.

mod support;

use std::{
	collections::BTreeSet,
	sync::{
		Arc, Mutex,
		atomic::{AtomicBool, AtomicUsize, Ordering},
	},
	time::{Duration, Instant},
};

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::*,
		error::{Conflict, ErrorCode},
		event::*,
		ids::*,
		inbox::*,
		lifecycle::{Cause, Status},
		operation::EventQuery,
		org::*,
		runtime::*,
		signing::{ID_HEADER, SIGNATURE_HEADER, Secret, TIMESTAMP_HEADER},
		trigger::*,
		work::*,
	},
};
use support::{nyxid::NyxId, *};

const WHY: &str = "Costs rise without a result";

fn person(guild: &Guild, name: &str) -> Client {
	client(&guild.url, &format!("dev-person-{name}"))
}

async fn open(guild: &Guild, agents: usize) -> Outcome<(Office, Client)> {
	let callers = [person(guild, "alice"), client(&guild.url, "dev-service-svc")];
	Ok((Office::open_as(callers, Delivery::Stream, agents, 9).await?, person(guild, "root")))
}

fn because(reason: &str) -> StopWorkspace {
	StopWorkspace { reason: reason.into() }
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

/// The refusal names the stop, so that nobody looks for another cause.
#[track_caller]
fn held_back<T: std::fmt::Debug>(outcome: Result<T, Error>) {
	let Err(Error::Refused(refusal)) = outcome else { panic!("the stop let it through: {outcome:?}") };
	let problem = &refusal.problem;
	assert_eq!(problem.code, ErrorCode::InvalidState, "{problem:?}");
	assert_eq!(problem.conflict, Some(Conflict { stopped: true, ..Default::default() }));
	assert_eq!(problem.current, Some("stopped".into()), "for the drafts");
	assert!(problem.detail.contains("A platform administrator stopped this workspace"), "{problem:?}");
}

fn agent(office: &Office, n: usize) -> Party {
	Party::Agent(office.agents[n].id.clone())
}

async fn create(office: &Office, change: impl FnOnce(&mut CreateWorkItem)) -> Result<WorkItem, Error> {
	let mut task = office.task(0);
	change(&mut task);
	office.person.create_work_item(&office.workspace.id, &task, &random()).await
}

async fn hold(office: &Office, agent: usize, item: &WorkItem) -> Result<Briefing, Error> {
	office.worker(agent).claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await
}

fn done() -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

async fn read(office: &Office, item: &WorkItem) -> Outcome<WorkItem> {
	Ok(office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?)
}

async fn asks(office: &Office, item: &WorkItem) -> Outcome<Vec<Ask>> {
	let query = AskQuery { work_item_id: Some(item.id.clone()), ..Default::default() };
	Ok(office.person.list_asks(&office.workspace.id, &query).await?.items)
}

fn question(to: Party, seconds: Option<u32>) -> CreateAsk {
	CreateAsk {
		to,
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: seconds,
		extensions: Default::default(),
	}
}

fn text(text: &str) -> AnswerAsk {
	AnswerAsk { answer: Answer::Question { text: text.into(), note: None }, usage: None }
}

/// Everything that happened, in order.
async fn events(office: &Office) -> Outcome<Vec<Event>> {
	let mut events = vec![];
	let mut query = EventQuery { after: Sequence::new(0), limit: Some(200), ..Default::default() };
	loop {
		let slice = office.person.list_events(&office.workspace.id, &query).await?;
		events.extend(slice.items);
		if !slice.more {
			return Ok(events);
		}
		query.after = Some(slice.through);
	}
}

async fn asked(office: &Office) -> Outcome<Vec<AskId>> {
	let created = |event: Event| if let EventBody::AskCreated(ask) = event.body { Some(ask.id) } else { None };
	Ok(events(office).await?.into_iter().filter_map(created).collect())
}

async fn offered(office: &Office) -> Outcome<Vec<WorkItemId>> {
	let offer = |event: Event| match event.body {
		EventBody::WorkItemOffered(offer) => Some(offer.work_item.id),
		_ => None,
	};
	Ok(events(office).await?.into_iter().filter_map(offer).collect())
}

async fn seconds(seconds: u64) {
	tokio::time::sleep(Duration::from_secs(seconds)).await;
}

/// Every replica has looked for due work at least once. Without hearing of a commit, it looks every 5 seconds.
async fn a_while() {
	seconds(6).await;
}

/// Lets a stop that still lasts have begun this many hours earlier.
async fn stopped_earlier(guild: &Guild, id: &WorkspaceId, hours: i64) -> Outcome {
	let earlier = |doc: &mut serde_json::Value| {
		let at: jiff::Timestamp = doc["workspace"]["stopped"]["at"].as_str().unwrap().parse().unwrap();
		doc["workspace"]["stopped"]["at"] = (at - jiff::SignedDuration::from_hours(hours)).to_string().into();
	};
	guild.edit("workspaces", id.as_str(), earlier).await
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_result_starts_waits_for_the_end_of_the_stop() -> Outcome {
	let guild = Guild::start(2).await?;
	let (office, root) = open(&guild, 4).await?;
	let id = &office.workspace.id;
	// As an older version stored it.
	let older = |doc: &mut serde_json::Value| {
		doc.as_object_mut().unwrap().retain(|k, _| k != "stopped_ms" && k != "last_ids_at")
	};
	guild.edit("workspaces", id.as_str(), older).await?;
	let department = CreateDepartment {
		name: "Paint".into(),
		description: String::new(),
		instructions: String::new(),
		leader: leads(&agent(&office, 2)),
		members: vec![agent(&office, 2), agent(&office, 3)],
		roles: vec![],
		routing: Routing::Leader,
		max_concurrent_runs: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let department = office.person.create_department(id, &department, &random()).await?;
	let first = create(&office, |_| {}).await?;
	let reviewed = create(&office, |task| task.review = ReviewPolicy::Reviewer { reviewer: agent(&office, 1) }).await?;
	// The first one is all that these two wait for. An agent takes one of them, and the leader routes the other.
	let next = create(&office, |task| task.blocked_by = vec![first.id.clone()]).await?;
	let routed = create(&office, |task| {
		task.blocked_by = vec![first.id.clone()];
		task.assignee = Some(Assignee::from(department.id.clone()));
	})
	.await?;
	let waiting = create(&office, |_| {}).await?;
	let (one, two) = (hold(&office, 0, &first).await?, hold(&office, 0, &reviewed).await?);
	let before = (asked(&office).await?, offered(&office).await?);
	assert_eq!(before.0, []);

	let stopped = root.stop_workspace(id, &because(WHY)).await?;
	assert_eq!((&stopped.workspace_id, stopped.stopped.reason.as_str()), (id, WHY));
	assert_eq!(office.person.get_workspace(id).await?.stopped, Some(stopped.stopped));
	for briefing in [&one, &two] {
		office.worker(0).submit_run(&Held::from(briefing), &done(), &random()).await?;
	}
	a_while().await;
	assert_eq!(read(&office, &first).await?.status, Status::Completed);
	assert_eq!(read(&office, &reviewed).await?.status, Status::InReview);
	for item in [&next, &routed, &waiting] {
		let now = read(&office, item).await?;
		assert_eq!((now.status, now.holds), (Status::Queued, vec![Hold::Stopped]));
	}
	let offers = WorkItemQuery { claimable: Some(true), ..Default::default() };
	assert_eq!(office.worker(0).list_work_items(id, &offers).await?.items, []);
	assert_eq!((asked(&office).await?, offered(&office).await?), before, "something started during the stop");
	assert_eq!(asks(&office, &routed).await?, []);
	let review = asks(&office, &reviewed).await?.remove(0);
	assert_eq!((review.state, &review.to, review.escalates_at), (AskState::Open, &agent(&office, 1), None));
	held_back(hold(&office, 0, &waiting).await);

	let ended = jiff::Timestamp::now();
	root.resume_workspace(id).await?;
	assert_eq!(office.person.get_workspace(id).await?.stopped, None);
	let told =
		until("both agents are asked", 20, async || Ok(Some(asked(&office).await?).filter(|all| all.len() == 2)));
	let told: BTreeSet<_> = told.await?.into_iter().collect();
	let route = asks(&office, &routed).await?.remove(0);
	assert!(matches!(route.body, AskBody::Routing { .. }) && route.to == agent(&office, 2), "{route:?}");
	assert_eq!(told, BTreeSet::from([review.id.clone(), route.id]));
	let review = office.person.get_ask(id, &review.id).await?;
	let hour = jiff::SignedDuration::from_mins(59);
	assert!(review.escalates_at.is_some_and(|at| at.0 > ended + hour), "their time began before they knew: {review:?}");
	until("the queue is on offer", 20, async || {
		let new: BTreeSet<_> = offered(&office).await?.into_iter().skip(before.1.len()).collect();
		Ok((new == BTreeSet::from([next.id.clone(), waiting.id.clone()])).then_some(()))
	})
	.await?;
	let approve =
		AnswerAsk { answer: Answer::Review { verdict: Verdict::Approve, feedback: String::new() }, usage: None };
	office.worker(1).answer_ask(id, &review.id, &approve, &random()).await?;
	assert_eq!(read(&office, &reviewed).await?.status, Status::Completed);
	hold(&office, 0, &next).await?;
	// The time of the stop is over, and nothing is told twice.
	a_while().await;
	assert_eq!(asked(&office).await?.len(), 2);
	check_records(&guild).await?;
	guild.clean().await
}

/// Nobody has to answer meanwhile, and no answer that would cost something is taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_stands_still_during_a_stop() -> Outcome {
	let guild = Guild::start(2).await?;
	let (office, root) = open(&guild, 2).await?;
	let (id, alice, worker) = (&office.workspace.id, &office.person, office.worker(1));
	let item = office.assign(0).await?;
	let ask = alice.create_ask(id, &item.id, &question(agent(&office, 1), Some(60)), &random()).await?;
	let begun = Instant::now();
	root.stop_workspace(id, &because(WHY)).await?;
	let (key, answer) = (random(), text("Red"));
	held_back(worker.answer_ask(id, &ask.id, &answer, &key).await);
	let pass = PassAsk { reason: PassReason::CannotJudge, note: None, usage: None };
	held_back(worker.pass_ask(id, &ask.id, ask.revision, &pass, &random()).await);
	held_back(alice.cancel_ask(id, &ask.id, &random()).await);

	// Its time ran out a second ago, and no stop has been added to it yet. This waits until a replica has noticed.
	let runs_out = async || {
		let late = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1);
		let change = |doc: &mut serde_json::Value| {
			doc["ask"]["escalates_at"] = late.to_string().into();
			doc["outages_before_ms"] = 0.into();
		};
		guild.edit_due(("asks", "i.late"), &format!("{id}/{}", ask.id), late, change).await?;
		let moved = async || {
			Ok(Some(alice.get_ask(id, &ask.id).await?).filter(|now| now.escalates_at != Some(Timestamp(late))))
		};
		Outcome::Ok((late, until("a replica notices it", 30, moved).await?))
	};
	let (_, still) = runs_out().await?;
	assert_eq!((still.state, &still.to, still.revision), (AskState::Open, &ask.to, ask.revision));
	// It gets the length of the stop, which is much longer than the time until a replica looks again. After a stop of
	// a few seconds it could be late again by then, and would rightly go to a person.
	stopped_earlier(&guild, id, 1).await?;
	root.resume_workspace(id).await?;
	let most = jiff::SignedDuration::from_hours(1) + jiff::SignedDuration::try_from(begun.elapsed())?;
	let (late, moved) = runs_out().await?;
	let by = moved.escalates_at.ok_or("it went to a person")?.0.duration_since(late);
	assert!(jiff::SignedDuration::from_hours(1) <= by && by <= most, "it moved by {by}, and the stop took {most}");
	assert_eq!((moved.state, &moved.to, moved.revision), (AskState::Open, &ask.to, ask.revision));
	// The refusal was not kept as the answer to this key.
	assert_eq!(worker.answer_ask(id, &ask.id, &answer, &key).await?.state, AskState::Answered);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_ends_with_its_next_sign_of_life_and_nobody_is_blamed() -> Outcome {
	let guild = Guild::start(2).await?;
	let (office, root) = open(&guild, 1).await?;
	let (id, alice, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let mut held = vec![];
	for _ in 0..4 {
		let item = office.assign(0).await?;
		let briefing = worker.claim_work_item(id, &item.id, &claim(Some(30)), &random()).await?;
		held.push((item, Held::from(&briefing)));
	}
	let me = alice.list_members(id, &Default::default()).await?.items.remove(0).id;
	let own = create(&office, |task| task.assignee = Some(Assignee::Member(me))).await?;
	let own_run = Held::from(&alice.claim_work_item(id, &own.id, &claim(None), &random()).await?);
	let claimed = Instant::now();
	root.stop_workspace(id, &because(WHY)).await?;

	// One beats, one gives back, one fails, and the last one is dead.
	let usage = Usage { spend_micros: 7, ..Default::default() };
	let beat = Heartbeat { usage: Some(usage), continuation: Some("session 7".into()), ..Default::default() };
	let ended = worker.heartbeat_run(&held[0].1, &beat).await?;
	assert_eq!((ended.state, ended.usage.spend_micros), (RunState::Revoked, Some(7)));
	assert_eq!(code(worker.heartbeat_run(&held[0].1, &beat).await), Some(ErrorCode::StaleFence));
	let release = Release { reason: "It stops".into(), counts: false, continuation: None, usage: None };
	worker.release_run(&held[1].1, &release, &random()).await?;
	let failure = Failure { code: "broken".into(), message: "It broke".into() };
	worker.fail_run(&held[2].1, &Fail { failure, retryable: true, usage: None }, &random()).await?;
	let last = until("the lease ends", 45, async || {
		Ok(Some(read(&office, &held[3].0).await?).filter(|item| item.status == Status::Queued))
	});
	last.await?;
	assert!(claimed.elapsed() > Duration::from_secs(25), "the run ended before its lease");
	for (n, (item, _)) in held.iter().enumerate() {
		let now = read(&office, item).await?;
		assert_eq!((now.status, &now.holds, now.run_id), (Status::Queued, &vec![Hold::Stopped], None), "{n}");
		assert_eq!(now.attempts, u32::from(n == 2), "{n}: only a failure of its own counts");
	}
	let runs = alice.list_runs(id, &held[3].0.id, &Default::default()).await?.items;
	assert_eq!(runs[0].state, RunState::Revoked);
	// A person needs no lease, and nothing that costs goes on there.
	alice.heartbeat_run(&own_run, &Heartbeat::default()).await?;
	assert_eq!(read(&office, &own).await?.status, Status::Working);
	assert_eq!(alice.submit_run(&own_run, &done(), &random()).await?.status, Status::Completed);

	root.resume_workspace(id).await?;
	// At once, although the sweep may not have been there yet.
	let again = hold(&office, 0, &held[0].0).await?;
	assert_eq!(again.continuation.as_deref(), Some("session 7"));
	for (item, _) in &held[1..] {
		until("it can be claimed", 20, async || Ok(hold(&office, 0, item).await.ok())).await?;
	}
	for (item, _) in &held {
		assert_eq!(alice.list_runs(id, &item.id, &Default::default()).await?.items.len(), 2);
	}
	guild.clean().await
}

/// A heartbeat or the end of the lease can meet the stop before the runtime hears of it. What its agent has
/// finished counts anyway, until somebody else could have the work.
#[tokio::test(flavor = "multi_thread")]
async fn finished_work_counts_also_after_the_stop_has_ended_its_run() -> Outcome {
	let guild = Guild::start(2).await?;
	let (office, root) = open(&guild, 2).await?;
	let (id, alice, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let stale = Some(ErrorCode::StaleFence);
	let usage = |spend_micros| Some(Usage { spend_micros, ..Default::default() });
	let failure = || Failure { code: "broken".into(), message: "It broke".into() };
	let mut held = vec![];
	for n in 0..5 {
		let task = |task: &mut CreateWorkItem| {
			if n == 1 {
				task.review = ReviewPolicy::Reviewer { reviewer: agent(&office, 1) };
			}
		};
		let item = create(&office, task).await?;
		held.push((Held::from(&hold(&office, 0, &item).await?), item));
	}
	// This one lost the work before the stop, and to somebody else.
	let given = create(&office, |_| {}).await?;
	let lost = Held::from(&hold(&office, 0, &given).await?);
	let to = Assign { assignee: Some(Assignee::Agent(office.agents[1].id.clone())), note: String::new() };
	alice.assign_work_item(id, &given.id, &to, &random()).await?;

	root.stop_workspace(id, &because(WHY)).await?;
	let beat = Heartbeat { usage: usage(3), ..Default::default() };
	for (run, item) in &held {
		assert_eq!(worker.heartbeat_run(run, &beat).await?.state, RunState::Revoked);
		assert_eq!(read(&office, item).await?.status, Status::Queued);
	}
	assert_eq!(code(worker.submit_run(&lost, &done(), &random()).await), stale);

	let (key, submit) = (random(), Submit { usage: usage(5), ..done() });
	let first = worker.submit_run(&held[0].0, &submit, &key).await?;
	assert_eq!((first.status, first.attempts, first.returns, first.run_id), (Status::Completed, 0, 0, None));
	assert_eq!(worker.submit_run(&held[0].0, &submit, &key).await?.revision, first.revision);
	assert_eq!(code(worker.submit_run(&held[0].0, &done(), &random()).await), stale);
	let run = &alice.list_runs(id, &held[0].1.id, &Default::default()).await?.items[0];
	assert_eq!((run.state, run.usage.spend_micros), (RunState::Submitted, Some(5)));
	assert_eq!(run.result, first.result);
	let reviewed = worker.submit_run(&held[1].0, &done(), &random()).await?;
	assert_eq!(reviewed.status, Status::InReview);
	let fail = |retryable| Fail { failure: failure(), retryable, usage: None };
	// Another try is what the stop has already given it.
	assert_eq!(code(worker.fail_run(&held[2].0, &fail(true), &random()).await), stale);
	assert_eq!(worker.fail_run(&held[2].0, &fail(false), &random()).await?.status, Status::Failed);
	let moves = events(&office).await?.into_iter().filter_map(|event| match event.body {
		EventBody::WorkItemMoved(moved) if moved.work_item.id == held[0].1.id => {
			Some((moved.from, moved.cause, moved.work_item.status))
		}
		_ => None,
	});
	let last: Vec<_> = moves.skip_while(|(_, cause, _)| *cause != Cause::Restart).collect();
	let queued = (Status::Working, Cause::Restart, Status::Queued);
	assert_eq!(last, [queued, (Status::Queued, Cause::Submit, Status::Completed)]);

	// After the stop, somebody else can have the work at any time. A second stop does not change that.
	root.resume_workspace(id).await?;
	assert_eq!(code(worker.submit_run(&held[3].0, &done(), &random()).await), stale);
	root.stop_workspace(id, &because(WHY)).await?;
	assert_eq!(code(worker.submit_run(&held[3].0, &done(), &random()).await), stale);
	root.resume_workspace(id).await?;
	let again = until("it can be claimed", 20, async || Ok(hold(&office, 0, &held[4].1).await.ok())).await?;
	root.stop_workspace(id, &because(WHY)).await?;
	assert_eq!(code(worker.submit_run(&held[4].0, &done(), &random()).await), stale);
	assert_eq!(worker.submit_run(&Held::from(&again), &done(), &random()).await?.status, Status::Completed);
	let agents = alice.list_agents(id, &Default::default()).await?.items;
	assert_eq!(agents.iter().map(|agent| agent.active_runs).collect::<Vec<_>>(), [0, 0]);
	root.resume_workspace(id).await?;
	// The review that the late result asked for begins now.
	let asked = until("the reviewer is asked", 20, async || {
		Ok(asks(&office, &reviewed).await?.pop().filter(|ask| ask.escalates_at.is_some()))
	});
	assert_eq!(asked.await?.to, agent(&office, 1));
	guild.clean().await
}

/// The time in which nobody can take work does not count as time in which nobody took it.
#[tokio::test(flavor = "multi_thread")]
async fn work_that_nobody_may_take_is_not_late() -> Outcome {
	let guild = Guild::start(1).await?;
	let (office, root) = open(&guild, 1).await?;
	let id = &office.workspace.id;
	let limits = Limits { max_unclaimed_seconds: Some(60), ..Default::default() };
	let item = create(&office, |task| task.limits = limits).await?;
	root.stop_workspace(id, &because(WHY)).await?;
	until("it is on hold", 20, async || Ok((read(&office, &item).await?.holds == [Hold::Stopped]).then_some(())))
		.await?;
	assert_eq!(read(&office, &item).await?.unclaimed_until, None);
	// The offer and the stop began a day ago.
	guild
		.edit("work_items", &format!("{id}/{}", item.id), |doc| {
			doc["offered_since_ms"] = (doc["offered_since_ms"].as_i64().unwrap() - 24 * 3600 * 1000).into();
		})
		.await?;
	stopped_earlier(&guild, id, 24).await?;
	// Before that, nothing ends for being late.
	let steady = async || Ok(guild.all("outages").await?.first().and_then(|doc| doc["outages"]["reached_ms"].as_i64()));
	until("the record of outages begins", 20, steady).await?;
	root.resume_workspace(id).await?;
	until("it is on offer", 20, async || Ok(read(&office, &item).await?.holds.is_empty().then_some(()))).await?;
	a_while().await;
	let waits = read(&office, &item).await?;
	assert_eq!(waits.status, Status::Queued, "the stop counted as time to take it");
	let left = waits.unclaimed_until.ok_or("no time runs")?.0.duration_since(jiff::Timestamp::now()).as_secs();
	assert!((1..60).contains(&left), "it says that {left} s are left");
	hold(&office, 0, &item).await?;
	guild.clean().await
}

/// A daily schedule that was due this long ago, and that moment.
fn daily(seconds: i64) -> (String, jiff::Timestamp) {
	let minute = (jiff::Timestamp::now().as_second() - seconds) / 60 * 60;
	let at = jiff::Timestamp::from_second(minute).unwrap();
	let there = jiff::tz::TimeZone::UTC.to_datetime(at);
	(format!("{} {} * * *", there.minute(), there.hour()), at)
}

/// Lets a schedule have waited since this moment.
async fn due_since(guild: &Guild, office: &Office, trigger: &TriggerId, at: jiff::Timestamp) -> Outcome {
	let key = format!("{}/{trigger}", office.workspace.id);
	let change = |doc: &mut serde_json::Value| doc["trigger"]["next_fire_at"] = at.to_string().into();
	guild.edit_due(("triggers", "i.fire"), &key, at, change).await
}

async fn firings(office: &Office, trigger: &TriggerId) -> Outcome<Vec<(FiringOutcome, jiff::Timestamp)>> {
	let fired = |event: Event| match event.body {
		EventBody::TriggerFiredEvent(fired) if fired.id == *trigger => Some((fired.outcome, fired.fired_for.0)),
		_ => None,
	};
	Ok(events(office).await?.into_iter().filter_map(fired).collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trigger_waits_and_then_does_what_it_does_with_a_missed_time() -> Outcome {
	let guild = Guild::start(2).await?;
	let (office, root) = open(&guild, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let template = WorkTemplate {
		title: "Look at the news".into(),
		goal: "Say what is new".into(),
		acceptance_criteria: vec![],
		expected_values: vec![],
		priority: Default::default(),
		labels: vec![],
		department_id: None,
		project_id: None,
		assignee: Some(Assignee::Agent(office.agents[0].id.clone())),
		blocker_failed: None,
		on_failure: None,
		review: Default::default(),
		resources: vec![],
		limits: Default::default(),
	};
	let (cron, at) = daily(2 * 3600);
	let days = |n: i64| at - jiff::SignedDuration::from_hours(24 * n);
	let mut schedules = vec![];
	for missed in [Missed::FireOnce, Missed::Skip] {
		let source =
			TriggerSource::Schedule { cron: cron.clone(), time_zone: "UTC".into(), missed, overlap: Overlap::Allow };
		let wanted = CreateTrigger { name: "Daily".into(), source, template: template.clone() };
		schedules.push(alice.create_trigger(id, &wanted, &random()).await?.trigger);
	}
	let wanted = CreateTrigger { name: "News".into(), source: TriggerSource::Webhook, template };
	let hook = alice.create_trigger(id, &wanted, &random()).await?;
	root.stop_workspace(id, &because(WHY)).await?;

	for schedule in &schedules {
		due_since(&guild, &office, &schedule.id, days(3)).await?;
	}
	let secret = Secret::parse(&hook.signing_secret.unwrap().secret)?;
	let send = async |message: &str| {
		let (now, body) = (jiff::Timestamp::now().as_second(), "{}");
		let request = reqwest::Client::new()
			.post(format!("{}/v1/hooks/{}", guild.url, hook.trigger.id))
			.header("content-type", "application/json")
			.header(ID_HEADER, message)
			.header(TIMESTAMP_HEADER, now.to_string())
			.header(SIGNATURE_HEADER, secret.sign(message, now, body.as_bytes()))
			.body(body);
		Outcome::Ok(request.send().await?.status().as_u16())
	};
	assert_eq!(send("m1").await?, 409);
	until("both times have come", 20, async || {
		let mut moved = 0;
		for schedule in &schedules {
			let next = alice.get_trigger(id, &schedule.id).await?.next_fire_at;
			moved += usize::from(next.is_some_and(|next| next.0 > jiff::Timestamp::now()));
		}
		Ok((moved == 2).then_some(()))
	})
	.await?;
	// Another day passes, which must not hide the first one.
	due_since(&guild, &office, &schedules[0].id, days(1)).await?;
	a_while().await;
	let all = WorkItemQuery::default();
	assert_eq!(alice.list_work_items(id, &all).await?.items.len(), 0);
	for trigger in schedules.iter().chain([&hook.trigger]) {
		assert_eq!(firings(&office, &trigger.id).await?, []);
	}

	root.resume_workspace(id).await?;
	for (schedule, expected) in schedules.iter().zip([FiringOutcome::Created, FiringOutcome::SkippedMissed]) {
		let fired = until("it fires", 20, async || {
			Ok(Some(firings(&office, &schedule.id).await?).filter(|fired| !fired.is_empty()))
		});
		assert_eq!(fired.await?, [(expected, at)]);
		assert_eq!(alice.get_trigger(id, &schedule.id).await?.next_fire_at, schedule.next_fire_at);
	}
	// The sender tries the same message again.
	assert_eq!(send("m1").await?, 200);
	a_while().await;
	assert_eq!(alice.list_work_items(id, &all).await?.items.len(), 2);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn everyone_hears_of_the_stop_and_nobody_who_made_it() -> Outcome {
	// Without NyxID, everyone is an administrator.
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	guild.add().await?;
	nyxid.make_operator("root");
	let person = |name: &str| client(&guild.url, &nyxid.person(name));
	let callers = [person("alice"), client(&guild.url, &nyxid.access_for("runner", "svc"))];
	let office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	let (id, alice, root) = (&office.workspace.id, &office.person, person("root"));
	for (name, role) in [("bob", Role::Admin), ("carol", Role::Viewer), ("erin", Role::Member)] {
		alice.put_member(id, name, &PutMember::new(name, role)).await?;
	}
	let (bob, carol, erin) = (person("bob"), person("carol"), person("erin"));
	assert_eq!(code(office.runtime.stop_workspace(id, &because(WHY)).await), Some(ErrorCode::PersonRequired));
	for who in [alice, &bob, &carol] {
		assert_eq!(code(who.stop_workspace(id, &because(WHY)).await), Some(ErrorCode::Forbidden));
		assert_eq!(code(who.resume_workspace(id).await), Some(ErrorCode::Forbidden));
		assert_eq!(code(who.list_stopped_workspaces(&Default::default()).await), Some(ErrorCode::Forbidden));
	}
	for reason in [String::new(), "x".repeat(501)] {
		assert_eq!(code(root.stop_workspace(id, &because(&reason)).await), Some(ErrorCode::InvalidRequest));
	}
	let nowhere: WorkspaceId = "wsp_01k00000000000000000000000".to_owned().try_into()?;
	assert_eq!(code(root.stop_workspace(&nowhere, &because(WHY)).await), Some(ErrorCode::NotFound));

	let wanted = CreateInvitation { role: Role::Member };
	let link = alice.create_invitation(id, &wanted, &random()).await?;

	// This runtime may not read the workspace, and must know it all the same.
	let connection = office.runtime.list_runtime_connections(&office.runtime_id, &Default::default()).await?.items;
	assert!(!connection[0].scopes.contains(&Scope::WorkspaceRead));
	let mut stream = office.runtime.stream_runtime_events(&office.runtime_id).await?;
	let mut heard = async || loop {
		let event = next(&mut stream, 10).await?.ok_or("the stream closed")?;
		if let EventBody::WorkspaceUpdated(changed) = event.body {
			assert_eq!((event.actorid, &changed.change.fields), (None, &vec!["stopped".to_owned()]));
			return Outcome::Ok(changed.stopped);
		}
	};
	let first = root.stop_workspace(id, &because(WHY)).await?;
	assert!(heard().await?);
	let revision = alice.get_workspace(id).await?.revision;
	assert_eq!(root.stop_workspace(id, &because(WHY)).await?, first);
	assert_eq!(alice.get_workspace(id).await?.revision, revision, "the same again changed something");
	let second = root.stop_workspace(id, &because("It is looked into")).await?;
	assert_eq!((second.stopped.at, second.stopped.reason.as_str()), (first.stopped.at, "It is looked into"));
	assert!(heard().await?);
	for who in [alice, &bob, &carol] {
		assert_eq!(who.get_workspace(id).await?.stopped, Some(second.stopped.clone()));
	}
	assert_eq!(root.list_stopped_workspaces(&Default::default()).await?.items, [second]);

	// The owner cannot end it by another way.
	let now = alice.get_workspace(id).await?.revision;
	let archive = UpdateWorkspace { state: Some(Lifecycle::Archived), ..Default::default() };
	held_back(alice.update_workspace(id, now, &archive, &random()).await);
	let token = InvitationToken { token: link.token };
	held_back(person("dave").accept_invitation(id, &link.invitation.id, &token, &random()).await);
	// To take a right away is always possible.
	alice.remove_member(id, "carol").await?;
	erin.remove_member(id, "erin").await?;
	for gone in [&carol, &erin] {
		assert_eq!(code(gone.get_workspace(id).await), Some(ErrorCode::NotFound));
	}
	assert!(bob.get_workspace(id).await?.stopped.is_some(), "nobody ended it by that");

	root.resume_workspace(id).await?;
	assert!(!heard().await?);
	let revision = alice.get_workspace(id).await?.revision;
	root.resume_workspace(id).await?;
	assert_eq!(alice.get_workspace(id).await?.revision, revision);
	assert_eq!(root.list_stopped_workspaces(&Default::default()).await?.items, []);

	let entries = bob.list_inbox(&InboxQuery::default()).await?.items;
	let mut reasons: Vec<_> =
		entries.iter().filter(|entry| entry.workspace_id == *id).map(|entry| entry.reason).collect();
	reasons.reverse();
	assert_eq!(reasons, [InboxReason::WorkspaceStopped, InboxReason::WorkspaceStopped, InboxReason::WorkspaceResumed]);

	// The workspace learns what was done, and only the operators learn who did it.
	let all = PageQuery { limit: Some(200), cursor: None };
	let inside: Vec<_> = alice.list_audit(id, &all).await?.items.into_iter().rev().collect();
	assert!(!serde_json::to_string(&inside)?.contains("root"), "{inside:?}");
	let made = |record: &AuditRecord| ["stopWorkspace", "resumeWorkspace"].contains(&record.operation.as_str());
	let inside: Vec<_> = inside
		.into_iter()
		.filter(made)
		.map(|record| (record.subject, record.operation, record.reason, record.outcome))
		.collect();
	let line = |operation: &str, reason: Option<&str>| {
		("platform_administrator".to_owned(), operation.to_owned(), reason.map(str::to_owned), AuditOutcome::Allowed)
	};
	let expected = [
		line("stopWorkspace", Some(WHY)),
		line("stopWorkspace", Some("It is looked into")),
		line("resumeWorkspace", None),
	];
	assert_eq!(inside, expected);
	let outside = root.list_operator_audit(&all).await?.items;
	let by_root = outside.iter().filter(|record| made(record) && record.subject == "root");
	assert!(by_root.count() >= 5, "every call of an operator is recorded: {outside:?}");
	guild.clean().await
}

/// Claims and new work arrive on two replicas while the stop does.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_slips_through_while_a_stop_begins() -> Outcome {
	let guild = Guild::start(2).await?;
	let (office, root) = open(&guild, 4).await?;
	let office = Arc::new(office);
	let id = &office.workspace.id;
	for round in 0..6 {
		let (over, taken) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
		let last_refusal = Arc::new(Mutex::new(String::new()));
		let workers: Vec<_> = (0..4)
			.map(|n| {
				let (office, over, taken, refusal) =
					(office.clone(), over.clone(), taken.clone(), last_refusal.clone());
				tokio::spawn(async move {
					let mut late = vec![];
					while !over.load(Ordering::Relaxed) {
						let work = async {
							let began = Instant::now();
							let agent = Assignee::Agent(office.agents[n].id.clone());
							let item = create(&office, |task| task.assignee = Some(agent)).await?;
							late.push(began);
							let began = Instant::now();
							let briefing = hold(&office, n, &item).await?;
							late.push(began);
							taken.fetch_add(1, Ordering::Relaxed);
							office.worker(n).submit_run(&Held::from(&briefing), &done(), &random()).await
						};
						if let Err(error) = work.await {
							*refusal.lock().unwrap() = error.to_string();
						}
					}
					late
				})
			})
			.collect();
		// If this takes too long, something keeps the agents busy after the stop before.
		until("a worker takes work", 30, async || Ok((taken.load(Ordering::Relaxed) > 0).then_some(())))
			.await
			.map_err(|error| format!("round {round}: {error}. The last refusal: {}", last_refusal.lock().unwrap()))?;
		tokio::time::sleep(Duration::from_millis(pick(300) as u64)).await;
		root.stop_workspace(id, &because(WHY)).await?;
		let stopped = Instant::now();
		tokio::time::sleep(Duration::from_millis(700)).await;
		over.store(true, Ordering::Relaxed);
		for worker in workers {
			let after = worker.await?.iter().filter(|began| **began > stopped).count();
			assert_eq!(after, 0, "round {round}: a request that began after the stop had an effect");
		}
		root.resume_workspace(id).await?;
	}
	until("all that is left is on offer", 30, async || {
		let queued = WorkItemQuery { status: Some(Status::Queued), limit: Some(200), ..Default::default() };
		let queued = office.person.list_work_items(id, &queued).await?.items;
		Ok(queued.iter().all(|item| item.holds.is_empty()).then_some(()))
	})
	.await?;
	let runs = guild.all("runs").await?;
	assert_eq!(runs.iter().find(|doc| doc["run"]["state"] == "active"), None, "a run was left");
	check_records(&guild).await?;
	guild.clean().await
}

/// More work and more questions than one step takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_queue_and_many_questions_all_come_back() -> Outcome {
	const MANY: usize = 120;
	let guild = Guild::start(2).await?;
	let callers = [person(&guild, "alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 3, MANY as u32 / 2).await?;
	let (id, root) = (&office.workspace.id, person(&guild, "root"));
	let mut queue = vec![];
	for n in 0..MANY {
		let item = create(&office, |task| {
			task.review = ReviewPolicy::Reviewer { reviewer: agent(&office, 2) };
			task.assignee = Some(Assignee::Agent(office.agents[n % 2].id.clone()));
		});
		queue.push(item.await?);
	}
	root.stop_workspace(id, &because(WHY)).await?;
	let held = async || {
		let items = guild.all("work_items").await?;
		Outcome::Ok(items.iter().filter(|doc| doc["item"]["holds"][0] == "stopped").count())
	};
	until("the whole queue is held", 30, async || Ok((held().await? == MANY).then_some(()))).await?;
	root.resume_workspace(id).await?;
	until("the whole queue is on offer", 30, async || Ok((held().await? == 0).then_some(()))).await?;

	let mut runs = vec![];
	for (n, item) in queue.iter().enumerate() {
		runs.push(Held::from(&hold(&office, n % 2, item).await?));
	}
	root.stop_workspace(id, &because(WHY)).await?;
	for (n, run) in runs.iter().enumerate() {
		office.worker(n % 2).submit_run(run, &done(), &random()).await?;
	}
	assert_eq!(asked(&office).await?, []);
	root.resume_workspace(id).await?;
	let asked = until("every reviewer is asked", 30, async || {
		Ok(Some(asked(&office).await?).filter(|asked| asked.len() >= MANY))
	});
	let asked = asked.await?;
	assert_eq!((asked.len(), asked.iter().collect::<BTreeSet<_>>().len()), (MANY, MANY));
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_stop_cannot_repeat_work_with_on_failure_end() -> Outcome {
	let guild = Guild::start(2).await?;
	let (office, root) = open(&guild, 1).await?;
	let (id, worker) = (&office.workspace.id, office.worker(0));
	let mut held = vec![];
	for _ in 0..2 {
		let item = create(&office, |task| task.on_failure = Some(OnFailure::End)).await?;
		let run = Held::from(&hold(&office, 0, &item).await?);
		held.push((item, run));
	}
	root.stop_workspace(id, &because(WHY)).await?;
	let ended = worker.heartbeat_run(&held[0].1, &Heartbeat::default()).await?;
	assert_eq!(ended.state, RunState::Revoked);
	assert_eq!(code(worker.submit_run(&held[0].1, &done(), &random()).await), Some(ErrorCode::StaleFence));
	let release = Release { reason: "Stopped".into(), counts: false, continuation: None, usage: None };
	assert_eq!(worker.release_run(&held[1].1, &release, &random()).await?.status, Status::Failed);
	root.resume_workspace(id).await?;
	for (item, _) in &held {
		assert_eq!(read(&office, item).await?.status, Status::Failed);
		assert!(asks(&office, item).await?.is_empty());
		assert_eq!(code(hold(&office, 0, item).await), Some(ErrorCode::NotClaimable));
	}
	assert_eq!(offered(&office).await?.len(), 2);
	guild.clean().await
}
