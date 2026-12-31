//! Changes to the plan of work, and hand-offs.

mod support;

use futures_util::future::join_all;
use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::*,
		error::ErrorCode,
		event::EventBody,
		lifecycle::{Cause, Status},
		operation::EventQuery,
		org::{PutMember, Role},
		runtime::*,
		work::*,
	},
};
use support::*;

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 9).await
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

async fn hold(office: &Office, agent: usize, item: &WorkItem) -> Outcome<(Held, Client)> {
	let worker = office.worker(agent);
	let run = Held::from(&worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?);
	let held = worker.during(&run);
	Ok((run, held))
}

async fn create(office: &Office, who: &Client, change: impl FnOnce(&mut CreateWorkItem)) -> Outcome<WorkItem> {
	let mut task = office.task(0);
	change(&mut task);
	Ok(who.create_work_item(&office.workspace.id, &task, &random()).await?)
}

fn decision(item: &WorkItem) -> bool {
	matches!(item.waiting_for, Some(WaitFor::Decision { .. }))
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_signs_in_after_a_refusal_can_send_the_same_request() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	let item = create(&office, &office.person, |task| task.limits.max_children = Some(2)).await?;
	let limits = UpdateLimits { max_children: Some(Some(3)), ..Default::default() };
	let more = UpdateWorkItem { limits: Some(limits), ..Default::default() };
	let key = random();
	// The same subject, once without a person there and once with one.
	let absent = client(&guild.url, "dev-service-alice");
	for _ in 0..2 {
		let refused = absent.update_work_item(id, &item.id, item.revision, &more, &key).await;
		assert_eq!(code(refused), Some(ErrorCode::PersonRequired));
	}
	let changed = office.person.update_work_item(id, &item.id, item.revision, &more, &key).await?;
	assert_eq!(changed.limits.max_children, Some(3));
	assert_eq!(office.person.update_work_item(id, &item.id, item.revision, &more, &key).await?, changed);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_needs_the_newest_revision_and_is_on_record() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let old = item.revision;
	let title = |n: usize| UpdateWorkItem {
		title: Some(format!("Title {n}")),
		priority: Some(Priority::High),
		..Default::default()
	};

	// Many people change it at once through both replicas. One of them had read the newest state.
	let tries = (0..6).map(|n| {
		let (person, item, change, key) = (&office.person, &item.id, title(n), random());
		async move {
			loop {
				match person.update_work_item(id, item, old, &change, &key).await {
					Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
					done => return done,
				}
			}
		}
	});
	let (won, lost): (Vec<_>, Vec<_>) = join_all(tries).await.into_iter().partition(Result::is_ok);
	assert_eq!((won.len(), lost.len()), (1, 5));
	assert!(lost.into_iter().all(|outcome| code(outcome) == Some(ErrorCode::RevisionMismatch)));
	let changed = won.into_iter().next().ok_or("nobody won")??;
	assert_eq!((changed.priority, changed.status), (Priority::High, Status::Queued));

	// Nothing new changes nothing, and one that goes back is one more change.
	let same = UpdateWorkItem { title: Some(changed.title.clone()), ..Default::default() };
	let same = office.person.update_work_item(id, &item.id, changed.revision, &same, &random()).await?;
	assert_eq!(same.revision, changed.revision);
	let later = Timestamp(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1));
	let wait = UpdateWorkItem { not_before: Some(Some(later)), ..Default::default() };
	let held = office.person.update_work_item(id, &item.id, same.revision, &wait, &random()).await?;
	assert_eq!(held.holds, [Hold::NotBefore]);
	let outcome = office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await;
	assert_eq!(code(outcome), Some(ErrorCode::NotClaimable));
	let now = UpdateWorkItem { not_before: Some(None), ..Default::default() };
	let free = office.person.update_work_item(id, &item.id, held.revision, &now, &random()).await?;
	assert!(free.holds.is_empty() && free.not_before.is_none(), "{free:?}");
	hold(&office, 0, &free).await?;

	let mut entries = vec![];
	let mut page = PageQuery { limit: Some(2), cursor: None };
	loop {
		let found = office.worker(0).list_work_item_history(id, &item.id, &page).await?;
		entries.extend(found.items);
		page.cursor = found.next_cursor;
		if page.cursor.is_none() {
			break;
		}
	}
	let brief: Vec<_> = entries
		.iter()
		.map(|entry| match &entry.change {
			HistoryChange::Created => "created".to_owned(),
			HistoryChange::Edited { field, .. } => field.clone(),
			HistoryChange::Moved { cause, .. } => format!("{cause:?}"),
			HistoryChange::Unknown => "unknown".into(),
		})
		.collect();
	assert_eq!(brief, ["created", "title", "priority", "not_before", "not_before", "Claim"]);
	assert_eq!(entries[1].sequence, entries[2].sequence);
	let HistoryChange::Edited { before, after, .. } = &entries[1].change else { return Err("no edit".into()) };
	assert_eq!((before, after), (&item.title.into(), &changed.title.into()));

	office
		.person
		.close_work_item(id, &item.id, &Close { outcome: CloseAs::Canceled, reason: "Not needed".into() }, &random())
		.await?;
	let closed = office.person.get_work_item(id, item.id.as_str()).await?;
	let outcome = office.person.update_work_item(id, &item.id, closed.revision, &title(9), &random()).await;
	assert_eq!(code(outcome), Some(ErrorCode::InvalidState));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_holder_of_the_parent_plans_and_only_people_raise_limits() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let id = &office.workspace.id;
	office.person.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let bob = client(&guild.url, "dev-person-bob");
	let parent = office.assign(0).await?;
	let (_, planner) = hold(&office, 0, &parent).await?;
	let limits = Limits { max_children: Some(2), max_attempts: Some(2), ..Default::default() };
	let child = create(&office, &planner, |task| {
		task.parent_id = Some(parent.id.clone());
		task.assignee = Some(Assignee::Agent(office.agents[1].id.clone()));
		task.start = false;
		task.limits = limits.clone();
	})
	.await?;
	assert_eq!(child.status, Status::Backlog);
	let change = |ceilings: Limits| {
		let limits = exactly(&WorkspaceLimits { ceilings, period_seconds: None }).ceilings;
		UpdateWorkItem { limits: Some(limits), ..Default::default() }
	};
	let update = async |who: &Client, change: UpdateWorkItem| {
		let now = office.person.get_work_item(id, child.id.as_str()).await.expect("it is there").revision;
		who.update_work_item(id, &child.id, now, &change, &random()).await
	};

	assert_eq!(code(update(&bob, change(Limits::default())).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(update(&office.worker(0), change(limits.clone())).await), Some(ErrorCode::PreconditionRequired));
	assert_eq!(code(update(&office.worker(2), change(limits.clone())).await), Some(ErrorCode::NotFound));
	for raised in [
		Limits { max_children: Some(3), ..limits.clone() },
		Limits { max_children: None, ..limits.clone() },
		Limits { max_children: Some(1), max_attempts: Some(3), ..Default::default() },
	] {
		assert_eq!(code(update(&planner, change(raised.clone())).await), Some(ErrorCode::PersonRequired));
		update(&office.person, change(raised)).await?;
		update(&office.person, change(limits.clone())).await?;
	}
	let lower = Limits { max_children: Some(1), max_depth: Some(1), ..limits.clone() };
	assert_eq!(update(&planner, change(lower.clone())).await?.limits, lower);
	let link = ResourceRef {
		kind: "document".into(),
		name: "Plan".into(),
		uri: "https://a:b@example.com".into(),
		version: None,
	};
	let link = UpdateWorkItem { resources: Some(vec![link]), ..Default::default() };
	assert_eq!(code(update(&planner, link).await), Some(ErrorCode::InvalidRequest));

	// It starts the child. Only a person takes it back.
	assert_eq!(code(bob.start_work_item(id, &child.id, &random()).await), Some(ErrorCode::Forbidden));
	assert_eq!(planner.start_work_item(id, &child.id, &random()).await?.status, Status::Queued);
	assert_eq!(code(planner.start_work_item(id, &child.id, &random()).await), Some(ErrorCode::InvalidState));
	assert_eq!(code(planner.shelve_work_item(id, &child.id, &random()).await), Some(ErrorCode::Forbidden));
	assert_eq!(office.person.shelve_work_item(id, &child.id, &random()).await?.status, Status::Backlog);
	let outcome = office.worker(1).claim_work_item(id, &child.id, &claim(None), &random()).await;
	assert_eq!(code(outcome), Some(ErrorCode::NotClaimable));
	office.person.start_work_item(id, &child.id, &random()).await?;
	hold(&office, 1, &child).await?;
	assert_eq!(code(office.person.shelve_work_item(id, &child.id, &random()).await), Some(ErrorCode::InvalidState));
	guild.clean().await
}

fn done() -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

/// Fails for good, the way a runtime does that thinks another attempt cannot help.
async fn fail(worker: &Client, run: &Held) -> Outcome<WorkItem> {
	let failure = Failure { code: "no_disk".into(), message: "The disk is full".into() };
	Ok(worker.fail_run(run, &Fail { failure, retryable: false, usage: None }, &random()).await?)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_starts_failed_work_again() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, worker, person) = (&office.workspace.id, office.worker(0), &office.person);
	let item = office.assign(0).await?;
	let waits = create(&office, person, |task| task.blocked_by = vec![item.id.clone()]).await?;
	let (run, held) = hold(&office, 0, &item).await?;
	let child = CreateWorkItem { parent_id: Some(item.id.clone()), ..office.task(0) };
	let child = held.create_work_item(id, &child, &random()).await?;
	let saved = Heartbeat { continuation: Some("page 7".into()), ..Default::default() };
	worker.heartbeat_run(&run, &saved).await?;
	let failed = fail(&worker, &run).await?;
	assert!(failed.status == Status::Failed && failed.closed_at.is_some() && failed.failure.is_some());
	assert!(decision(&person.get_work_item(id, waits.id.as_str()).await?), "whoever waits for it hears of the failure");

	// Neither the agent nor its program, and nobody without a role in the plan.
	assert_eq!(code(worker.start_work_item(id, &item.id, &random()).await), Some(ErrorCode::PreconditionRequired));
	let key = random();
	let again = person.start_work_item(id, &item.id, &key).await?;
	assert_eq!((&again.id, again.status, &again.assignee), (&item.id, Status::Queued, &item.assignee));
	assert!(again.closed_at.is_none() && again.failure.is_none(), "{again:?}");
	assert_eq!(person.start_work_item(id, &item.id, &key).await?, again);
	assert_eq!(code(person.start_work_item(id, &item.id, &random()).await), Some(ErrorCode::InvalidState));

	// At once, without the delay of another attempt, and with everything from before.
	let next = worker.claim_work_item(id, &item.id, &claim(None), &random()).await?;
	assert_eq!(next.continuation.as_deref(), Some("page 7"));
	assert_eq!(next.earlier_runs.iter().map(|run| &run.id).collect::<Vec<_>>(), [&run.run_id]);
	assert_eq!(next.earlier_runs[0].failure.as_ref().map(|failure| failure.code.as_str()), Some("no_disk"));
	assert!(next.run.fence > run.fence);
	assert_eq!(person.get_work_item(id, child.id.as_str()).await?.status, Status::Canceled);
	let done = worker.submit_run(&Held::from(&next), &done(), &random()).await?;
	assert_eq!(done.status, Status::Completed);
	assert_eq!(code(person.start_work_item(id, &item.id, &random()).await), Some(ErrorCode::InvalidState));
	assert_eq!(code(person.start_work_item(id, &child.id, &random()).await), Some(ErrorCode::InvalidState));
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_child_starts_again_only_below_open_work_and_by_a_person() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let parent = office.assign(0).await?;
	let (run, holder) = hold(&office, 0, &parent).await?;
	let part = CreateWorkItem { parent_id: Some(parent.id.clone()), ..office.task(1) };
	let child = holder.create_work_item(id, &part, &random()).await?;
	let (first, _) = hold(&office, 1, &child).await?;
	fail(&office.worker(1), &first).await?;
	assert_eq!(code(holder.start_work_item(id, &child.id, &random()).await), Some(ErrorCode::PersonRequired));
	assert_eq!(person.start_work_item(id, &child.id, &random()).await?.status, Status::Queued);
	let (second, _) = hold(&office, 1, &child).await?;
	fail(&office.worker(1), &second).await?;
	office.worker(0).submit_run(&run, &done(), &random()).await?;
	assert_eq!(code(person.start_work_item(id, &child.id, &random()).await), Some(ErrorCode::InvalidState));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_assignee_declines_and_a_person_decides() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let no = Decline { reason: "I have no access to the archive".into() };
	assert_eq!(code(office.worker(1).decline_work_item(id, &item.id, &no, &random()).await), Some(ErrorCode::NotFound));
	assert_eq!(code(office.person.decline_work_item(id, &item.id, &no, &random()).await), Some(ErrorCode::Forbidden));
	let stopped = office.worker(0).decline_work_item(id, &item.id, &no, &random()).await?;
	let Some(WaitFor::Decision { ask_id }) = &stopped.waiting_for else { return Err("no decision".into()) };
	let AskBody::Decision { reason, detail, .. } = office.person.get_ask(id, ask_id).await?.body else {
		return Err("the ask is no decision".into());
	};
	assert_eq!((reason, detail), (StopReason::Declined, Some(no.reason.clone())));
	assert_eq!(
		code(office.worker(0).decline_work_item(id, &item.id, &no, &random()).await),
		Some(ErrorCode::InvalidState)
	);
	let to = Assign { assignee: Some(Assignee::Agent(office.agents[1].id.clone())), note: String::new() };
	let given = office.person.assign_work_item(id, &item.id, &to, &random()).await?;
	hold(&office, 1, &given).await?;
	assert_eq!(
		code(office.worker(1).decline_work_item(id, &item.id, &no, &random()).await),
		Some(ErrorCode::InvalidState)
	);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn blockers_form_no_loop() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let mut items = vec![];
	for _ in 0..4 {
		items.push(office.assign(0).await?);
	}
	let [a, b, c, d] = &items[..] else { return Err("four items".into()) };
	assert_eq!(code(person.put_blocker(id, &a.id, &a.id).await), Some(ErrorCode::DependencyCycle));
	assert_eq!(person.put_blocker(id, &a.id, &b.id).await?.holds, [Hold::Blocked]);
	let once = person.put_blocker(id, &b.id, &c.id).await?;
	assert_eq!(person.put_blocker(id, &b.id, &c.id).await?.revision, once.revision);
	assert_eq!(code(person.put_blocker(id, &c.id, &a.id).await), Some(ErrorCode::DependencyCycle));

	// Two halves of a loop at the same time, one through each replica.
	let halves = [(c, d), (d, c)].map(|(item, blocker)| async move {
		loop {
			match person.put_blocker(id, &item.id, &blocker.id).await {
				Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
				done => return done,
			}
		}
	});
	let (good, bad): (Vec<_>, Vec<_>) = join_all(halves).await.into_iter().partition(Result::is_ok);
	assert_eq!((good.len(), bad.len()), (1, 1));
	assert!(bad.into_iter().all(|outcome| code(outcome) == Some(ErrorCode::DependencyCycle)));
	person.remove_blocker(id, &c.id, &d.id).await?;
	person.remove_blocker(id, &d.id, &c.id).await?;

	// A parent waits for its children, so a child cannot wait for what waits for the parent.
	let (run, planner) = hold(&office, 0, d).await?;
	person.put_blocker(id, &c.id, &d.id).await?;
	let below = |blocker: &WorkItem| {
		let blocked_by = vec![blocker.id.clone()];
		|task: &mut CreateWorkItem| {
			task.parent_id = Some(d.id.clone());
			task.blocked_by = blocked_by;
		}
	};
	let outcome = create(&office, person, below(a)).await;
	assert!(outcome.unwrap_err().to_string().contains("dependency_cycle"));
	let mut task = office.task(0);
	task.parent_id = Some(d.id.clone());
	let child = planner.create_work_item(id, &task, &random()).await?;
	assert_eq!(code(person.put_blocker(id, &child.id, &a.id).await), Some(ErrorCode::DependencyCycle));

	// An agent takes back what an agent added, and nothing else.
	let free = office.assign(0).await?;
	person.put_blocker(id, &child.id, &free.id).await?;
	assert_eq!(code(planner.remove_blocker(id, &child.id, &free.id).await), Some(ErrorCode::Forbidden));
	person.remove_blocker(id, &child.id, &free.id).await?;
	assert_eq!(planner.put_blocker(id, &child.id, &free.id).await?.blocked_by, std::slice::from_ref(&free.id));
	assert!(planner.remove_blocker(id, &child.id, &free.id).await?.holds.is_empty());
	planner.put_blocker(id, &child.id, &free.id).await?;

	let hidden = create(&office, person, |task| {
		task.assignee = Some(Assignee::Agent(office.agents[1].id.clone()));
	})
	.await?;
	assert_eq!(code(planner.put_blocker(id, &child.id, &hidden.id).await), Some(ErrorCode::NotFound));

	// The blocker fails, so a person decides, and the agent cannot remove the question with the blocker.
	let (failing, _) = hold(&office, 0, &free).await?;
	let failure = Failure { code: "gone".into(), message: "Gone".into() };
	let fail = Fail { failure, retryable: false, usage: None };
	office.worker(0).fail_run(&failing, &fail, &random()).await?;
	assert!(decision(&person.get_work_item(id, child.id.as_str()).await?));
	assert_eq!(code(planner.remove_blocker(id, &child.id, &free.id).await), Some(ErrorCode::PersonRequired));
	assert_eq!(code(planner.put_blocker(id, &child.id, &b.id).await), Some(ErrorCode::PersonRequired));
	let now = person.get_work_item(id, child.id.as_str()).await?.revision;
	let change = UpdateWorkItem { goal: Some("Nothing".into()), ..Default::default() };
	let outcome = planner.update_work_item(id, &child.id, now, &change, &random()).await;
	assert_eq!(code(outcome), Some(ErrorCode::PersonRequired));
	person.update_work_item(id, &child.id, now, &change, &random()).await?;

	office.worker(0).heartbeat_run(&run, &Heartbeat::default()).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocker_a_person_puts_is_the_persons() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let parent = office.assign(0).await?;
	let (_, planner) = hold(&office, 0, &parent).await?;
	let child = create(&office, person, |task| task.parent_id = Some(parent.id.clone())).await?;
	let (kept, failing) = (office.assign(0).await?, office.assign(0).await?);
	let refused = |outcome| assert_eq!(code(outcome), Some(ErrorCode::Forbidden));

	// An agent that asks twice may still take it back.
	planner.put_blocker(id, &child.id, &kept.id).await?;
	planner.put_blocker(id, &child.id, &kept.id).await?;
	planner.remove_blocker(id, &child.id, &kept.id).await?;

	// A person asks for what an agent has already added.
	let before = planner.put_blocker(id, &child.id, &kept.id).await?.revision;
	assert_eq!(person.put_blocker(id, &child.id, &kept.id).await?.revision, before);
	refused(planner.remove_blocker(id, &child.id, &kept.id).await);
	person.remove_blocker(id, &child.id, &kept.id).await?;

	// An agent's blocker fails and leaves through the decision. Then a person adds it to the running work.
	planner.put_blocker(id, &child.id, &failing.id).await?;
	let (run, _) = hold(&office, 0, &failing).await?;
	let failure = Failure { code: "gone".into(), message: "Gone".into() };
	office.worker(0).fail_run(&run, &Fail { failure, retryable: false, usage: None }, &random()).await?;
	let stopped = person.get_work_item(id, child.id.as_str()).await?;
	let Some(WaitFor::Decision { ask_id }) = &stopped.waiting_for else { return Err("no decision".into()) };
	let go_on = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	person.answer_ask(id, ask_id, &AnswerAsk { answer: go_on, usage: None }, &random()).await?;
	assert!(person.get_work_item(id, child.id.as_str()).await?.blocked_by.is_empty());
	hold(&office, 0, &child).await?;
	person.put_blocker(id, &child.id, &failing.id).await?;
	refused(planner.remove_blocker(id, &child.id, &failing.id).await);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_off_carries_the_note_and_ends_at_the_limit() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let id = &office.workspace.id;
	let item = create(&office, &office.person, |task| {
		task.limits = Limits { max_handoffs: Some(2), ..Default::default() };
	})
	.await?;
	let to = |agent: usize, spend: u64| HandOff {
		to: Assignee::Agent(office.agents[agent].id.clone()),
		note: format!("For agent {agent}"),
		usage: Some(Usage { spend_micros: spend, ..Default::default() }),
	};
	let (first, planner) = hold(&office, 0, &item).await?;
	let mut stale = first.clone();
	stale.fence.0 += 1;
	assert_eq!(code(office.worker(0).hand_off_run(&stale, &to(1, 5), &random()).await), Some(ErrorCode::StaleFence));
	let child = create(&office, &planner, |task| task.parent_id = Some(item.id.clone())).await?;
	let given = office.worker(0).hand_off_run(&first, &to(1, 5), &random()).await?;
	assert_eq!((given.status, given.handoffs, given.usage.spend_micros), (Status::Queued, 1, Some(5)));
	assert_eq!(given.returns + given.attempts, 0);
	let run = office.person.get_run(id, &first.run_id).await?;
	assert_eq!((run.state, run.note.as_deref()), (RunState::HandedOff, Some("For agent 1")));
	let outcome = office.worker(0).heartbeat_run(&first, &Heartbeat::default()).await;
	assert_eq!(code(outcome), Some(ErrorCode::StaleFence));
	let outcome = office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await;
	assert_eq!(code(outcome), Some(ErrorCode::NotClaimable));

	// The next one reads the note. A hand-off of the child counts too.
	let briefing = office.worker(1).claim_work_item(id, &item.id, &claim(None), &random()).await?;
	assert_eq!(briefing.earlier_runs[0].note.as_deref(), Some("For agent 1"));
	let (below, _) = hold(&office, 0, &child).await?;
	office.worker(0).hand_off_run(&below, &to(2, 0), &random()).await?;

	// At the limit the run ends, its report is kept, and a person decides. Then it goes on as wanted.
	let held = Held::from(&briefing);
	let refused = office.worker(1).hand_off_run(&held, &to(2, 7), &random()).await.unwrap_err();
	assert_eq!((refused.code(), refused.ends_run()), (Some(ErrorCode::LimitReached), true));
	let run = office.person.get_run(id, &held.run_id).await?;
	assert_eq!(
		(run.state, run.usage.spend_micros, run.note.as_deref()),
		(RunState::Revoked, Some(7), Some("For agent 2"))
	);
	let stopped = office.person.get_work_item(id, item.id.as_str()).await?;
	let Some(WaitFor::Decision { ask_id }) = &stopped.waiting_for else { return Err("no decision".into()) };
	let go_on = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	office.person.answer_ask(id, ask_id, &AnswerAsk { answer: go_on, usage: None }, &random()).await?;
	let (last, _) = hold(&office, 2, &item).await?;

	office.worker(2).hand_off_run(&last, &to(0, 0), &random()).await?;

	// A person who asks for more is only told.
	let alice = office.person.get_me().await?.memberships[0].member_id.clone();
	let own = create(&office, &office.person, |task| {
		task.assignee = Some(Assignee::Member(alice));
		task.limits = Limits { max_handoffs: Some(0), ..Default::default() };
	})
	.await?;
	let mine = Held::from(&office.person.claim_work_item(id, &own.id, &claim(None), &random()).await?);
	let refused = office.person.hand_off_run(&mine, &to(0, 0), &random()).await.unwrap_err();
	assert_eq!((refused.code(), refused.ends_run()), (Some(ErrorCode::LimitReached), false));
	assert_eq!(office.person.get_run(id, &mine.run_id).await?.state, RunState::Active);

	let causes: Vec<_> = office
		.person
		.list_work_item_history(id, &item.id, &PageQuery::default())
		.await?
		.items
		.into_iter()
		.filter_map(|entry| match entry.change {
			HistoryChange::Moved { cause, .. } => Some((cause, entry.note)),
			_ => None,
		})
		.collect();
	assert_eq!(causes[1], (Cause::HandOff, Some("For agent 1".to_owned())));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_originator_can_withdraw_stopped_work_without_signing_in() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let member = client(&guild.url, "dev-service-alice");
	let parent = office.assign(0).await?;
	let (_, holder) = hold(&office, 0, &parent).await?;
	let blocker = office.assign(1).await?;
	let child = create(&office, &member, |task| {
		task.parent_id = Some(parent.id.clone());
		task.blocked_by.push(blocker.id.clone());
	})
	.await?;
	let (run, _) = hold(&office, 1, &blocker).await?;
	fail(&office.worker(1), &run).await?;
	let stopped = member.get_work_item(id, child.id.as_str()).await?;
	let Some(WaitFor::Decision { ask_id }) = &stopped.waiting_for else { return Err("no decision".into()) };
	let cancel = Close { outcome: CloseAs::Canceled, reason: "No longer needed".into() };
	let reject = Close { outcome: CloseAs::Rejected, reason: String::new() };
	assert_eq!(code(holder.close_work_item(id, &child.id, &cancel, &random()).await), Some(ErrorCode::PersonRequired));
	assert_eq!(code(member.close_work_item(id, &child.id, &reject, &random()).await), Some(ErrorCode::PersonRequired));
	for choice in [Choice::Cancel, Choice::Continue, Choice::Accept, Choice::Reassign] {
		let answer = Answer::Decision { choice, assignee: None, note: String::new() };
		let refused = member.answer_ask(id, ask_id, &AnswerAsk { answer, usage: None }, &random()).await;
		assert_eq!(code(refused), Some(ErrorCode::PersonRequired));
	}
	let key = random();
	let closed = member.close_work_item(id, &child.id, &cancel, &key).await?;
	assert_eq!(closed.status, Status::Canceled);
	assert!(closed.waiting_for.is_none());
	assert_eq!(member.close_work_item(id, &child.id, &cancel, &key).await?, closed);
	assert_eq!(person.get_ask(id, ask_id).await?.state, AskState::Canceled);
	let events = person.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
	let withdrawn = events.items.iter().filter(|e| matches!(&e.body, EventBody::AskCanceled(a) if a.id == *ask_id));
	assert_eq!(withdrawn.count(), 1);
	let history = person.list_work_item_history(id, &child.id, &PageQuery::default()).await?;
	let last = history.items.last().unwrap();
	assert!(matches!(last.change, HistoryChange::Moved { cause: Cause::Cancel, .. }));
	assert_eq!(last.actor, Actor::Member(child.originator));
	assert_eq!(last.note, Some(cancel.reason));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_waits_hears_of_each_blocker() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let (first, second, item) = (office.assign(0).await?, office.assign(0).await?, office.assign(0).await?);
	person.put_blocker(id, &item.id, &first.id).await?;
	person.put_blocker(id, &item.id, &second.id).await?;
	let (run, _) = hold(&office, 0, &first).await?;
	let result = Submission { summary: "Done".into(), output: None };
	let done = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	office.worker(0).submit_run(&run, &done, &random()).await?;
	let close = Close { outcome: CloseAs::Canceled, reason: "Not needed".into() };
	person.close_work_item(id, &second.id, &close, &random()).await?;
	let stopped = person.get_work_item(id, item.id.as_str()).await?;
	let Some(WaitFor::Decision { ask_id }) = &stopped.waiting_for else { return Err("no decision".into()) };
	let go_on = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	person.answer_ask(id, ask_id, &AnswerAsk { answer: go_on, usage: None }, &random()).await?;
	assert_eq!(person.get_work_item(id, item.id.as_str()).await?.blocked_by, std::slice::from_ref(&first.id));

	let query = EventQuery { limit: Some(200), ..Default::default() };
	let events = office.worker(0).list_events(id, &query).await?.items;
	let heard: Vec<_> = events
		.into_iter()
		.filter_map(|event| match event.body {
			EventBody::WorkItemBlockersChanged(c) if c.work_item.id == item.id => Some((c.added, c.removed, c.open)),
			_ => None,
		})
		.collect();
	let (one, two) = (vec![first.id.clone()], vec![second.id.clone()]);
	assert_eq!(heard, [(one, vec![], 1), (two.clone(), vec![], 2), (vec![], vec![], 1), (vec![], two, 0)]);
	guild.clean().await
}
