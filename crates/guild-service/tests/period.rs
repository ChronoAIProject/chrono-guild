//! The limits on runs and spend in a period.

mod support;

use std::time::Duration;

use futures_util::future::join_all;
use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::*,
		error::{ErrorCode, Problem},
		event::*,
		ids::*,
		inbox::*,
		lifecycle::Status,
		operation::EventQuery,
		org::*,
		runtime::Delivery,
		work::*,
	},
};
use support::*;
use tokio::time::Instant;

fn most(runs: Option<u32>, spend: Option<u64>) -> Limits {
	Limits { max_runs_per_period: runs, max_spend_micros_per_period: spend, ..Default::default() }
}

async fn open(guild: &Guild, agents: usize, ceilings: Limits, period_seconds: Option<u32>) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let limits = WorkspaceLimits { ceilings, period_seconds };
	Office::limited(callers, Delivery::Stream, agents, 100, limits).await
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

async fn create(office: &Office, change: impl FnOnce(&mut CreateWorkItem)) -> Outcome<WorkItem> {
	let mut task = office.task(0);
	change(&mut task);
	Ok(office.person.create_work_item(&office.workspace.id, &task, &random()).await?)
}

async fn take(office: &Office, item: &WorkItem) -> Result<Briefing, Error> {
	let (worker, key) = (office.worker(0), random());
	loop {
		match worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &key).await {
			Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
			done => return done,
		}
	}
}

async fn read(office: &Office, item: &WorkItem) -> Outcome<WorkItem> {
	Ok(office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?)
}

async fn holds(office: &Office, item: &WorkItem) -> Outcome<Vec<Hold>> {
	Ok(read(office, item).await?.holds)
}

/// The hold comes with the claim or, for the rest of a long queue, soon after it.
async fn held(office: &Office, item: &WorkItem) -> Outcome {
	until("it is held", 30, async || Ok((holds(office, item).await? == [Hold::Limit]).then_some(()))).await
}

async fn spends(office: &Office, held: &Held, spend_micros: u64) -> Result<Run, Error> {
	let usage = Some(Usage { spend_micros, ..Default::default() });
	office.worker(0).heartbeat_run(held, &Heartbeat { usage, ..Default::default() }).await
}

/// Every `limit.reached`, in order.
async fn told(office: &Office) -> Outcome<Vec<LimitUsedUp>> {
	let (mut found, mut after) = (vec![], None);
	loop {
		let query = EventQuery { limit: Some(200), after, ..Default::default() };
		let page = office.person.list_events(&office.workspace.id, &query).await?.items;
		let Some(last) = page.last() else { return Ok(found) };
		after = Some(last.sequence);
		found.extend(page.into_iter().filter_map(|event| match event.body {
			EventBody::LimitReached(limit) => Some(limit),
			_ => None,
		}));
	}
}

async fn notices(person: &Client) -> Outcome<usize> {
	let query = InboxQuery { limit: Some(200), ..Default::default() };
	let entries = person.list_inbox(&query).await?.items;
	Ok(entries.iter().filter(|entry| entry.reason == InboxReason::LimitReached).count())
}

async fn stopped(office: &Office, item: &WorkItem) -> Outcome<(AskId, StopReason)> {
	let item = read(office, item).await?;
	let Some(WaitFor::Decision { ask_id }) = item.waiting_for else { return Err(format!("{item:?}").into()) };
	match office.person.get_ask(&office.workspace.id, &ask_id).await?.body {
		AskBody::Decision { reason, .. } => Ok((ask_id, reason)),
		other => Err(format!("{other:?}").into()),
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn all_replicas_together_start_exactly_as_many_runs() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, most(Some(5), None), None).await?;
	let member = PutMember::new("Bob", Role::Member);
	office.person.put_member(&office.workspace.id, "bob", &member).await?;
	let bob = client(&guild.url, "dev-person-bob");
	let mut items = vec![];
	for _ in 0..20 {
		items.push(office.assign(0).await?);
	}
	let claims = join_all(items.iter().map(|item| take(&office, item))).await;
	let (won, lost): (Vec<_>, Vec<_>) = claims.into_iter().partition(Result::is_ok);
	assert_eq!((won.len(), lost.len()), (5, 15));
	assert!(lost.into_iter().all(|outcome| code(outcome) == Some(ErrorCode::NotClaimable)));
	for item in &items {
		if read(&office, item).await?.status == Status::Queued {
			held(&office, item).await?;
		}
	}
	// A new root is no way around it.
	let new = office.assign(0).await?;
	assert_eq!((new.status, &new.holds[..]), (Status::Queued, &[Hold::Limit][..]));
	assert_eq!(code(take(&office, &new).await), Some(ErrorCode::NotClaimable));

	let told = told(&office).await?;
	assert_eq!(told.len(), 1, "{told:?}");
	assert_eq!((told[0].reason, &told[0].department_id, &told[0].root_id), (StopReason::RunsPerPeriod, &None, &None));
	let resets_in = told[0].resets_at.ok_or("no time")?.0.duration_since(jiff::Timestamp::now()).as_secs();
	assert!((86_000..=87_900).contains(&resets_in), "{resets_in}");
	assert_eq!((notices(&office.person).await?, notices(&bob).await?), (1, 0));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn new_replicas_and_an_empty_valkey_know_the_count() -> Outcome {
	let valkey = OwnValkey::start().await?;
	let mut guild = Guild::with(2, vec![("GUILD_VALKEY_URL", valkey.url.clone())]).await?;
	let office = open(&guild, 1, most(Some(4), None), None).await?;
	let mut items = vec![];
	for _ in 0..8 {
		items.push(office.assign(0).await?);
	}
	take(&office, &items[0]).await?;
	take(&office, &items[1]).await?;
	valkey.stop().await?;
	take(&office, &items[2]).await?;
	for replica in &mut guild.replicas {
		replica.kill().await;
	}
	valkey.start_again().await?;
	guild.add().await?;
	guild.add().await?;
	let claims = join_all(items[3..].iter().map(|item| take(&office, item))).await;
	assert_eq!(claims.iter().filter(|claim| claim.is_ok()).count(), 1);
	assert!(claims.into_iter().filter(Result::is_err).all(|c| code(c) == Some(ErrorCode::NotClaimable)));
	valkey.cli(&["flushall"]).await?;
	assert_eq!(code(take(&office, &office.assign(0).await?).await), Some(ErrorCode::NotClaimable));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_goes_on_by_itself_when_the_period_has_room() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, most(Some(2), None), Some(60)).await?;
	let items = [office.assign(0).await?, office.assign(0).await?, office.assign(0).await?];
	let first = Instant::now();
	take(&office, &items[0]).await?;
	tokio::time::sleep(Duration::from_secs(20)).await;
	take(&office, &items[1]).await?;
	held(&office, &items[2]).await?;
	until("it is on offer", 120, async || Ok(holds(&office, &items[2]).await?.is_empty().then_some(()))).await?;
	assert!(first.elapsed() >= Duration::from_secs(59), "it was on offer after {:?}", first.elapsed());
	take(&office, &items[2]).await?;
	// The limit is reached again within a period of the last time, and nobody hears of it twice.
	held(&office, &office.assign(0).await?).await?;
	assert_eq!(told(&office).await?.len(), 1);
	guild.clean().await
}

/// The answer says why, also when the background worker has not held the work yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_claim_stores_the_hold() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, most(Some(1), None), None).await?;
	let (one, two) = (office.assign(0).await?, office.assign(0).await?);
	take(&office, &one).await?;
	held(&office, &two).await?;
	guild
		.edit("work_items", &format!("{}/{}", office.workspace.id, two.id), |doc| {
			doc["item"]["holds"] = serde_json::json!([]);
			doc["candidates"] = serde_json::json!([{ "type": "agent", "id": office.agents[0].id }]);
		})
		.await?;
	let refused = take(&office, &two).await.expect_err("one too many");
	assert_eq!(refused.code(), Some(ErrorCode::NotClaimable));
	assert!(format!("{refused:?}").contains("limit"), "{refused:?}");
	assert_eq!(holds(&office, &two).await?, [Hold::Limit]);
	guild.clean().await
}

/// One look holds 100 of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_queue_is_held_too() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, most(Some(1), None), None).await?;
	let items = few_at_a_time((0..230).map(|_| office.assign(0))).await?;
	take(&office, &items[0]).await?;
	until("all are held", 60, async || {
		let docs = guild.all("work_items").await?;
		let held = docs.iter().filter(|doc| doc["item"]["holds"][0] == "limit").count();
		Ok((held == items.len() - 1).then_some(()))
	})
	.await?;
	assert_eq!(told(&office).await?.len(), 1);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_run_that_reports_too_much_spend_stops() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, most(None, Some(100)), None).await?;
	let (one, two, three) = (office.assign(0).await?, office.assign(0).await?, office.assign(0).await?);
	let first = Held::from(&take(&office, &one).await?);
	let second = Held::from(&take(&office, &two).await?);
	assert_eq!(spends(&office, &first, 60).await?.state, RunState::Active);
	assert_eq!(spends(&office, &second, 39).await?.state, RunState::Active);
	assert_eq!(holds(&office, &three).await?, []);
	assert_eq!(spends(&office, &second, 41).await?.state, RunState::Revoked);
	let (ask, reason) = stopped(&office, &two).await?;
	assert_eq!(reason, StopReason::SpendPerPeriod);
	held(&office, &three).await?;

	// The other run goes on until it reports more itself. The same report again is not more.
	assert_eq!(spends(&office, &first, 60).await?.state, RunState::Active);
	assert_eq!(spends(&office, &first, 61).await?.state, RunState::Revoked);
	assert_eq!(stopped(&office, &one).await?.1, StopReason::SpendPerPeriod);
	assert_eq!(told(&office).await?.len(), 1);

	// A person lets one piece of work go on, and that frees no other.
	let go = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	let go = AnswerAsk { answer: go, usage: None };
	office.person.answer_ask(&office.workspace.id, &ask, &go, &random()).await?;
	assert_eq!(holds(&office, &two).await?, []);
	let again = Held::from(&take(&office, &two).await?);
	assert_eq!(spends(&office, &again, 50).await?.state, RunState::Active);
	assert_eq!(holds(&office, &three).await?, [Hold::Limit]);
	assert_eq!(code(take(&office, &three).await), Some(ErrorCode::NotClaimable));
	assert_eq!(spends(&office, &again, 100).await?.state, RunState::Revoked);
	guild.clean().await
}

/// Each way to end a run can carry the report that goes over.
#[tokio::test(flavor = "multi_thread")]
async fn a_last_report_counts_and_is_kept() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, most(None, Some(100)), None).await?;
	let (one, two) = (office.assign(0).await?, office.assign(0).await?);
	let run = Held::from(&take(&office, &one).await?);
	let result = Submission { summary: "Done".into(), output: None };
	let usage = Some(Usage { spend_micros: 120, ..Default::default() });
	let submit = Submit { result: result.clone(), artifacts: vec![], model: None, usage, continuation: None };
	let item = office.worker(0).submit_run(&run, &submit, &random()).await?;
	assert_eq!((item.status, item.result, item.usage.spend_micros), (Status::Waiting, Some(result), Some(120)));
	let (ask, reason) = stopped(&office, &one).await?;
	assert_eq!(reason, StopReason::SpendPerPeriod);
	held(&office, &two).await?;
	let accept = Answer::Decision { choice: Choice::Accept, assignee: None, note: String::new() };
	let accept = AnswerAsk { answer: accept, usage: None };
	office.person.answer_ask(&office.workspace.id, &ask, &accept, &random()).await?;
	assert_eq!(read(&office, &one).await?.status, Status::Completed);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_to_an_agent_counts_like_a_run() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, most(Some(2), Some(100)), None).await?;
	let id = &office.workspace.id;
	let me = office.person.get_me().await?.memberships[0].member_id.clone();
	let ask = |to: Party| CreateAsk {
		to,
		text: "Why?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let expert = Party::Agent(office.agents[1].id.clone());
	let item = office.assign(0).await?;
	let run = Held::from(&take(&office, &item).await?);
	let worker = office.worker(0).during(&run);
	let asked = worker.create_ask(id, &item.id, &ask(expert.clone()), &random()).await?;
	let over = worker.create_ask(id, &item.id, &ask(expert), &random()).await.expect_err("one too many");
	assert_eq!(over.code(), Some(ErrorCode::LimitReached));
	assert!(format!("{over:?}").contains("RunsPerPeriod"), "{over:?}");
	// The run goes on, and a person can be asked.
	worker.create_ask(id, &item.id, &ask(Party::Member(me)), &random()).await?;
	assert_eq!(read(&office, &item).await?.status, Status::Working);

	// What the answer cost counts too, and stops nobody by itself.
	let usage = Some(Usage { spend_micros: 100, ..Default::default() });
	let answer = AnswerAsk { answer: Answer::Question { text: "So".into(), note: None }, usage };
	office.worker(1).answer_ask(id, &asked.id, &answer, &random()).await?;
	assert_eq!(read(&office, &item).await?.status, Status::Working);
	let reasons: Vec<_> = told(&office).await?.into_iter().map(|limit| limit.reason).collect();
	assert_eq!(reasons, [StopReason::RunsPerPeriod, StopReason::SpendPerPeriod]);
	assert_eq!(spends(&office, &run, 1).await?.state, RunState::Revoked);
	guild.clean().await
}

/// Finished work does not wait for the period, but the reviewer's start counts.
#[tokio::test(flavor = "multi_thread")]
async fn a_review_by_an_agent_counts_and_is_never_refused() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, most(Some(2), None), None).await?;
	let reviewer = Party::Agent(office.agents[1].id.clone());
	let reviewed = create(&office, |task| task.review = ReviewPolicy::Reviewer { reviewer: reviewer.clone() }).await?;
	let (other, last) = (office.assign(0).await?, office.assign(0).await?);
	let submit = || Submit {
		result: Submission { summary: "Done".into(), output: None },
		artifacts: vec![],
		model: None,
		usage: None,
		continuation: None,
	};
	let run = Held::from(&take(&office, &reviewed).await?);
	assert_eq!(office.worker(0).submit_run(&run, &submit(), &random()).await?.status, Status::InReview);
	held(&office, &other).await?;
	assert_eq!(code(take(&office, &last).await), Some(ErrorCode::NotClaimable));
	assert_eq!(told(&office).await?.len(), 1);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn departments_and_work_items_have_limits_of_their_own() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, Limits::default(), None).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let agent = Party::Agent(office.agents[0].id.clone());
	let wanted = CreateDepartment {
		name: "Research".into(),
		description: String::new(),
		instructions: String::new(),
		leader: leads(&agent),
		members: vec![],
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: most(Some(2), None),
		external_id: None,
		extensions: Default::default(),
	};
	let research = alice.create_department(id, &wanted, &random()).await?;
	let inside = |task: &mut CreateWorkItem| task.department_id = Some(research.id.clone());
	let root = create(&office, inside).await?;
	let part = create(&office, |task| task.parent_id = Some(root.id.clone())).await?;
	let next = create(&office, inside).await?;
	assert_eq!(part.department_id, None);
	take(&office, &root).await?;
	take(&office, &part).await?;
	held(&office, &next).await?;
	take(&office, &office.assign(0).await?).await?;
	let limits = told(&office).await?;
	assert_eq!(limits.len(), 1);
	assert_eq!((&limits[0].department_id, &limits[0].root_id), (&Some(research.id.clone()), &None));

	// More room counts at once, and the new limit is told of when it is reached.
	let more = UpdateDepartment { limits: Some(most(Some(3), None).into()), ..Default::default() };
	alice.update_department(id, &research.id, research.revision, &more, &random()).await?;
	assert_eq!(holds(&office, &next).await?, []);
	take(&office, &next).await?;
	assert_eq!(told(&office).await?.len(), 2);

	// The limit of one work item holds for it and all below it.
	let whole = create(&office, |task| task.limits = most(Some(1), None)).await?;
	let below = create(&office, |task| task.parent_id = Some(whole.id.clone())).await?;
	take(&office, &whole).await?;
	held(&office, &below).await?;
	take(&office, &office.assign(0).await?).await?;
	let limits = told(&office).await?;
	assert_eq!((limits.len(), &limits[2].department_id, &limits[2].root_id), (3, &None, &Some(whole.id.clone())));
	let more = UpdateWorkItem { limits: Some(most(Some(2), None).into()), ..Default::default() };
	let now = read(&office, &whole).await?.revision;
	alice.update_work_item(id, &whole.id, now, &more, &random()).await?;
	assert_eq!(holds(&office, &below).await?, []);
	take(&office, &below).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_in_a_workspace_gets_past_the_day_of_the_deployment() -> Outcome {
	let settings = vec![("GUILD_MAX_RUNS_PER_DAY", "4".into()), ("GUILD_MAX_SPEND_PER_DAY", "1".into())];
	let guild = Guild::with(2, settings).await?;
	// It allows more by its own limit, which is the default.
	let office = open(&guild, 1, Limits::default(), None).await?;
	let id = &office.workspace.id;
	let mut items = vec![];
	for _ in 0..12 {
		items.push(office.assign(0).await?);
	}
	let claims = join_all(items.iter().map(|item| take(&office, item))).await;
	let (mut won, mut lost) = (vec![], vec![]);
	for (item, claim) in items.iter().zip(claims) {
		match claim {
			Ok(briefing) => won.push((item, Held::from(&briefing))),
			Err(Error::Refused(refusal)) => lost.push((item, refusal.problem)),
			Err(error) => return Err(error.into()),
		}
	}
	assert_eq!((won.len(), lost.len()), (4, 8));
	let in_a_day = |problem: &Problem| -> Outcome {
		let at = problem.conflict.as_ref().and_then(|conflict| conflict.resets_at).ok_or("no time")?;
		assert_eq!(
			problem.current.as_ref().map(|current| &current["resets_at"]),
			Some(&serde_json::json!(at)),
			"for the drafts"
		);
		let seconds = at.0.duration_since(jiff::Timestamp::now()).as_secs();
		assert!((86_000..=87_900).contains(&seconds), "{seconds}");
		Ok(())
	};
	for (item, problem) in &lost {
		// Also for one that was held before its claim arrived, so that it was not on offer any more.
		assert_eq!((problem.code, problem.limit), (ErrorCode::NotClaimable, Some(StopReason::RunsPerDay)));
		in_a_day(problem)?;
		held(&office, item).await?;
	}
	let Err(Error::Refused(again)) = take(&office, lost[0].0).await else { return Err("it was held".into()) };
	assert_eq!((again.problem.code, again.problem.limit), (ErrorCode::NotClaimable, Some(StopReason::RunsPerDay)));
	in_a_day(&again.problem)?;
	let heard = told(&office).await?;
	assert_eq!(heard.iter().map(|limit| limit.reason).collect::<Vec<_>>(), [StopReason::RunsPerDay]);
	let question = CreateAsk {
		to: Party::Agent(office.agents[0].id.clone()),
		text: "Ready?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let Err(Error::Refused(refusal)) = office.person.create_ask(id, &won[0].0.id, &question, &random()).await else {
		return Err("an agent started".into());
	};
	assert_eq!((refusal.problem.code, refusal.problem.limit), (ErrorCode::LimitReached, Some(StopReason::RunsPerDay)));
	in_a_day(&refusal.problem)?;

	// The owner cannot raise it. A shorter period does not help either.
	let raise = async |runs, spend, period_seconds| {
		let limits = WorkspaceLimits { ceilings: most(runs, spend), period_seconds };
		let revision = office.person.get_workspace(id).await?.revision;
		let change = UpdateWorkspace { limits: Some(exactly(&limits)), ..Default::default() };
		office.person.update_workspace(id, revision, &change, &random()).await
	};
	for (runs, spend, period, field) in [
		(Some(5), None, None, "/limits/max_runs_per_period"),
		(Some(5), None, Some(60), "/limits/max_runs_per_period"),
		(None, Some(1_000_001), None, "/limits/max_spend_micros_per_period"),
		(Some(9), None, Some(2 * 86_400), "/limits/max_runs_per_period"),
	] {
		let Err(Error::Refused(refusal)) = raise(runs, spend, period).await else {
			return Err(format!("{runs:?} and {spend:?} in {period:?} were taken").into());
		};
		assert_eq!(
			(refusal.problem.code, refusal.problem.errors[0].field.as_str()),
			(ErrorCode::InvalidRequest, field)
		);
	}
	let promising = CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Person("ann".into()),
		name: "Test".into(),
		key_prefix: "MORE".into(),
		spend_unit: None,
		limits: WorkspaceLimits { ceilings: most(Some(5), None), period_seconds: None },
		external_id: None,
		extensions: Default::default(),
	};
	let refused = client(&guild.url, "dev-person-ann").create_workspace(&promising, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::InvalidRequest));
	raise(Some(8), None, Some(2 * 86_400)).await?;
	raise(Some(4), None, Some(60)).await?;
	held(&office, lost[0].0).await?;
	guild.clean().await
}

/// Runs are left, so only the spend can hold the work item.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_lets_work_go_on_does_not_get_past_the_day() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_MAX_SPEND_PER_DAY", "1".into())]).await?;
	let office = open(&guild, 1, Limits::default(), None).await?;
	let item = office.assign(0).await?;
	let run = Held::from(&take(&office, &item).await?);
	assert_eq!(spends(&office, &run, 1_000_000).await?.state, RunState::Revoked);
	let (ask, reason) = stopped(&office, &item).await?;
	assert_eq!(reason, StopReason::SpendPerDay);
	let answer = AnswerAsk {
		answer: Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() },
		usage: None,
	};
	office.person.answer_ask(&office.workspace.id, &ask, &answer, &random()).await?;
	held(&office, &item).await?;
	guild.clean().await
}

fn part(of: &PeriodUse, reason: StopReason, department: Option<&DepartmentId>) -> Option<PeriodLimit> {
	let fits = |limit: &&PeriodLimit| limit.reason == reason && limit.department_id.as_ref() == department;
	of.limits.iter().find(fits).cloned()
}

/// The read says that there is room exactly when a claim gets it.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_shows_what_a_claim_looks_at() -> Outcome {
	let guild = Guild::start(2).await?;
	// The length leaves a slow machine enough time to look at a full period.
	let office = open(&guild, 2, most(Some(3), Some(1_000)), Some(60)).await?;
	let id = &office.workspace.id;
	let there = client(&guild.replicas[1].url, "dev-person-alice");
	let everything = PeriodUseQuery::default();
	let none = there.get_period_use(id, &everything).await?;
	assert_eq!((none.limits.len(), none.used_up, none.resets_at), (4, false, None), "{none:?}");
	assert!(none.limits.iter().all(|limit| limit.used == Some(0) && limit.next_room_at.is_none()), "{none:?}");

	let department = CreateDepartment {
		name: "Research".into(),
		description: String::new(),
		instructions: String::new(),
		leader: Leader::Agent(office.agents[1].id.clone()),
		members: vec![Party::Agent(office.agents[0].id.clone())],
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: most(Some(1), None),
		external_id: None,
		extensions: Default::default(),
	};
	let department = office.person.create_department(id, &department, &random()).await?.id;
	let of_department = PeriodUseQuery { department_id: Some(department.clone()) };
	let inside = create(&office, |task| task.department_id = Some(department.clone())).await?;
	let first = Held::from(&take(&office, &inside).await?);
	spends(&office, &first, 400).await?;

	let whole = there.get_period_use(id, &everything).await?;
	let runs = part(&whole, StopReason::RunsPerPeriod, None).ok_or("no limit on runs")?;
	assert_eq!((runs.limit, runs.used, runs.used_up, runs.period_seconds), (3, Some(1), false, 60));
	assert!(runs.next_room_at.is_some() && runs.resets_at.is_none(), "{runs:?}");
	assert_eq!(part(&whole, StopReason::SpendPerPeriod, None).ok_or("no limit on spend")?.used, Some(400));
	let day = part(&whole, StopReason::RunsPerDay, None).ok_or("no limit for a day")?;
	assert_eq!((day.used, day.period_seconds), (Some(1), 86_400));
	assert!(!whole.used_up);
	// The department is full while the workspace is not.
	let there_too = there.get_period_use(id, &of_department).await?;
	let own = part(&there_too, StopReason::RunsPerPeriod, Some(&department)).ok_or("no limit of the department")?;
	assert_eq!((own.limit, own.used, own.used_up), (1, Some(1), true));
	assert_eq!((there_too.used_up, there_too.resets_at), (true, own.resets_at));
	let second = create(&office, |task| task.department_id = Some(department.clone())).await?;
	assert_eq!(code(take(&office, &second).await), Some(ErrorCode::NotClaimable));

	// The spend of the period is used up later than the runs of the department, so it ends the wait.
	tokio::time::sleep(Duration::from_secs(2)).await;
	spends(&office, &first, 1_400).await?;
	let both = there.get_period_use(id, &of_department).await?;
	let spend = part(&both, StopReason::SpendPerPeriod, None).ok_or("no limit on spend")?;
	assert!(spend.used_up && spend.resets_at > own.resets_at, "{both:?}");
	assert_eq!(both.resets_at, spend.resets_at);

	// A member and a viewer see the runs, and that the spend stops work, and not how much was spent.
	for (name, role) in [("bob", Role::Member), ("vera", Role::Viewer)] {
		office.person.put_member(id, name, &PutMember::new(name, role)).await?;
		let seen = client(&guild.url, &format!("dev-person-{name}")).get_period_use(id, &of_department).await?;
		let spend = part(&seen, StopReason::SpendPerPeriod, None).ok_or("no limit on spend")?;
		assert_eq!((spend.used, spend.used_up), (None, true), "{name}");
		assert_eq!(part(&seen, StopReason::SpendPerDay, None).ok_or("no limit for a day")?.used, None, "{name}");
		assert_eq!(part(&seen, StopReason::RunsPerPeriod, None).ok_or("no limit on runs")?.used, Some(1), "{name}");
		assert_eq!((seen.used_up, seen.resets_at), (both.used_up, both.resets_at), "{name}");
	}
	assert_eq!(code(office.worker(0).get_period_use(id, &everything).await), Some(ErrorCode::Forbidden));
	let stranger = client(&guild.url, "dev-person-mallory");
	assert_eq!(code(stranger.get_period_use(id, &everything).await), Some(ErrorCode::NotFound));
	let unknown = PeriodUseQuery { department_id: Some(guild_service::vault::new_id(jiff::Timestamp::now())) };
	assert_eq!(code(there.get_period_use(id, &unknown).await), Some(ErrorCode::NotFound));

	// When it says that there is room, there is.
	let now = jiff::Timestamp::now();
	let wait = both.resets_at.ok_or("it never ends")?.0.duration_since(now);
	tokio::time::sleep(Duration::try_from(wait)? + Duration::from_millis(500)).await;
	assert!(!there.get_period_use(id, &of_department).await?.used_up);
	take(&office, &second).await?;
	guild.clean().await
}

/// Whoever lets work go on past a limit gives it one more full allowance, however much was used before.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_counts_also_far_past_the_limit() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, most(None, Some(100)), None).await?;
	let one = office.assign(0).await?;
	let first = Held::from(&take(&office, &one).await?);
	assert_eq!(spends(&office, &first, 250).await?.state, RunState::Revoked);
	go_on(&office, &one).await?;
	assert_eq!(holds(&office, &one).await?, []);
	let again = Held::from(&take(&office, &one).await?);
	assert_eq!(spends(&office, &again, 99).await?.state, RunState::Active);
	assert_eq!(spends(&office, &again, 100).await?.state, RunState::Revoked);
	guild.clean().await
}

/// Other work can use what a person allowed on top. Then the work waits again, and names the limit as it was set. A yes
/// that an older version stored counts as more of the limit, which nobody has set.
#[tokio::test(flavor = "multi_thread")]
async fn work_that_waits_again_after_a_yes_names_the_limit_that_was_set() -> Outcome {
	let guild = Guild::start(2).await?;
	for older in [false, true] {
		let office = open(&guild, 1, most(None, Some(100)), None).await?;
		let (one, two) = (office.assign(0).await?, office.assign(0).await?);
		let (first, second) = (Held::from(&take(&office, &one).await?), Held::from(&take(&office, &two).await?));
		assert_eq!(spends(&office, &first, 150).await?.state, RunState::Revoked);
		go_on(&office, &one).await?;
		if older {
			let key = format!("{}/{}", office.workspace.id, one.id);
			guild.edit("work_items", &key, |doc| drop(doc.as_object_mut().unwrap().remove("yes"))).await?;
		}
		assert_eq!(read(&office, &one).await?.used_up_limit, None);
		assert_eq!(spends(&office, &second, 100).await?.state, RunState::Revoked);
		// Guild looked through the queue when the first report reached the limit, so now the claim brings the hold.
		take(&office, &one).await.expect_err("the other run used what the yes had allowed");
		let limit = read(&office, &one).await?.used_up_limit.ok_or("nobody says which limit it is")?;
		assert_eq!((limit.reason, limit.limit, limit.used), (StopReason::SpendPerPeriod, 100, Some(250)));
	}
	guild.clean().await
}

/// What one work item was allowed on top does not count against the yes for another one.
#[tokio::test(flavor = "multi_thread")]
async fn each_yes_lets_its_own_work_go_on() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, most(None, Some(100)), None).await?;
	let (one, two) = (office.assign(0).await?, office.assign(0).await?);
	let (first, second) = (Held::from(&take(&office, &one).await?), Held::from(&take(&office, &two).await?));
	assert_eq!(spends(&office, &first, 99).await?.state, RunState::Active);
	assert_eq!(spends(&office, &second, 1).await?.state, RunState::Revoked);
	go_on(&office, &two).await?;
	let second = Held::from(&take(&office, &two).await?);
	assert_eq!(spends(&office, &second, 100).await?.state, RunState::Revoked);
	assert_eq!(spends(&office, &first, 100).await?.state, RunState::Revoked);
	go_on(&office, &one).await?;
	assert_eq!(holds(&office, &one).await?, []);
	take(&office, &one).await?;
	guild.clean().await
}

/// Both may go on, and what either of them uses counts for both. So the limit is used once more, and not twice.
#[tokio::test(flavor = "multi_thread")]
async fn work_with_a_yes_at_the_same_time_shares_the_limit() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, most(None, Some(100)), None).await?;
	let (one, two) = (office.assign(0).await?, office.assign(0).await?);
	let (first, second) = (Held::from(&take(&office, &one).await?), Held::from(&take(&office, &two).await?));
	assert_eq!(spends(&office, &first, 130).await?.state, RunState::Revoked);
	assert_eq!(spends(&office, &second, 1).await?.state, RunState::Revoked);
	go_on(&office, &one).await?;
	go_on(&office, &two).await?;
	let (first, second) = (Held::from(&take(&office, &one).await?), Held::from(&take(&office, &two).await?));
	assert_eq!(spends(&office, &first, 60).await?.state, RunState::Active);
	assert_eq!(spends(&office, &second, 39).await?.state, RunState::Active);
	assert_eq!(spends(&office, &second, 40).await?.state, RunState::Revoked);
	assert_eq!(spends(&office, &first, 61).await?.state, RunState::Revoked);
	guild.clean().await
}

/// The yes and the report of another run come at once, on two replicas. Then the report counts before the yes or
/// after it, and never both or not at all.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_and_a_report_that_come_together_are_in_some_order() -> Outcome {
	let guild = Guild::start(2).await?;
	for round in 0..12 {
		let office = open(&guild, 1, most(None, Some(100)), None).await?;
		let there = client(&guild.replicas[1].url, "dev-service-svc");
		let (one, two) = (office.assign(0).await?, office.assign(0).await?);
		let (first, second) = (Held::from(&take(&office, &one).await?), Held::from(&take(&office, &two).await?));
		assert_eq!(spends(&office, &first, 130).await?.state, RunState::Revoked);
		let (ask, _) = stopped(&office, &one).await?;
		let id = &office.workspace.id;
		let usage = Some(Usage { spend_micros: 30, ..Default::default() });
		let beat = Heartbeat { usage, ..Default::default() };
		let agent = there.as_agent(&office.agents[0].id);
		let (yes, key, late) = (yes(), random(), Duration::from_millis(round));
		let answer = async {
			tokio::time::sleep(if round % 2 == 0 { late } else { Duration::ZERO }).await;
			office.person.answer_ask(id, &ask, &yes, &key).await
		};
		let report = async {
			tokio::time::sleep(if round % 2 == 1 { late } else { Duration::ZERO }).await;
			agent.heartbeat_run(&second, &beat).await
		};
		let (answered, reported) = tokio::join!(answer, report);
		answered?;
		assert_eq!(reported?.state, RunState::Revoked);
		assert_eq!(holds(&office, &one).await?, []);
		let again = Held::from(&take(&office, &one).await?);
		assert_eq!(spends(&office, &again, 69).await?.state, RunState::Active);
		// Whoever comes second sees what the other one stored.
		if spends(&office, &again, 70).await?.state == RunState::Active {
			assert_eq!(spends(&office, &again, 99).await?.state, RunState::Active);
			assert_eq!(spends(&office, &again, 100).await?.state, RunState::Revoked);
		}
	}
	guild.clean().await
}

/// In the next period, the work gets the limit once, and nothing for what was used in the last one.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_is_over_with_its_period() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, most(None, Some(100)), Some(60)).await?;
	let item = office.assign(0).await?;
	let first = Held::from(&take(&office, &item).await?);
	assert_eq!(spends(&office, &first, 250).await?.state, RunState::Revoked);
	go_on(&office, &item).await?;
	assert_eq!(holds(&office, &item).await?, []);
	tokio::time::sleep(Duration::from_secs(63)).await;
	let second = Held::from(&take(&office, &item).await?);
	assert_eq!(spends(&office, &second, 99).await?.state, RunState::Active);
	assert_eq!(spends(&office, &second, 100).await?.state, RunState::Revoked);
	guild.clean().await
}

/// Someone raised the limit first, so nothing stops the work any more when the yes comes. Then the new limit counts once.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_that_comes_when_there_is_room_gives_nothing_on_top() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, most(None, Some(100)), None).await?;
	let item = office.assign(0).await?;
	let first = Held::from(&take(&office, &item).await?);
	assert_eq!(spends(&office, &first, 130).await?.state, RunState::Revoked);
	let revision = office.person.get_workspace(&office.workspace.id).await?.revision;
	let limits = WorkspaceLimits { ceilings: most(None, Some(200)), ..Default::default() };
	let change = UpdateWorkspace { limits: Some(exactly(&limits)), ..Default::default() };
	office.person.update_workspace(&office.workspace.id, revision, &change, &random()).await?;
	go_on(&office, &item).await?;
	let second = Held::from(&take(&office, &item).await?);
	assert_eq!(spends(&office, &second, 69).await?.state, RunState::Active);
	assert_eq!(spends(&office, &second, 70).await?.state, RunState::Revoked);
	guild.clean().await
}

/// An older version stores only how often a person said yes. Then the limit counts as often, as it did there.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_that_an_older_version_stored_still_counts() -> Outcome {
	let guild = Guild::start(1).await?;
	let limits = Limits { max_spend_micros_per_root: Some(1_000), ..most(None, Some(100)) };
	let office = open(&guild, 1, limits, None).await?;
	let item = office.assign(0).await?;
	let first = Held::from(&take(&office, &item).await?);
	assert_eq!(spends(&office, &first, 150).await?.state, RunState::Revoked);
	go_on(&office, &item).await?;
	let key = format!("{}/{}", office.workspace.id, item.id);
	guild
		.edit("work_items", &key, |doc| {
			assert_eq!(doc["passes"], serde_json::json!({ "spend_per_period": 1 }));
			assert!(doc.as_object_mut().unwrap().remove("yes").is_some());
		})
		.await?;
	let second = Held::from(&take(&office, &item).await?);
	assert_eq!(spends(&office, &second, 49).await?.state, RunState::Active);
	assert_eq!(spends(&office, &second, 50).await?.state, RunState::Revoked);
	guild.clean().await
}

fn yes() -> AnswerAsk {
	AnswerAsk {
		answer: Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() },
		usage: None,
	}
}

async fn go_on(office: &Office, item: &WorkItem) -> Outcome {
	let (ask, _) = stopped(office, item).await?;
	office.person.answer_ask(&office.workspace.id, &ask, &yes(), &random()).await?;
	Ok(())
}

/// A yes for one limit takes nothing away from the yes for another, also if an older version stored that one.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_yes_keeps_what_an_older_version_stored() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1, most(None, Some(100)), None).await?;
	let item = create(&office, |task| task.limits = most(None, Some(60))).await?;
	let first = Held::from(&take(&office, &item).await?);
	assert_eq!(spends(&office, &first, 110).await?.state, RunState::Revoked);
	go_on(&office, &item).await?;
	let key = format!("{}/{}", office.workspace.id, item.id);
	guild.edit("work_items", &key, |doc| drop(doc.as_object_mut().unwrap().remove("yes"))).await?;
	let second = Held::from(&take(&office, &item).await?);
	assert_eq!(spends(&office, &second, 15).await?.state, RunState::Revoked);
	go_on(&office, &item).await?;
	assert_eq!(holds(&office, &item).await?, []);
	take(&office, &item).await?;
	guild.clean().await
}
