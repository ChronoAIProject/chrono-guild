//! What the leader of a department does.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{ask::*, common::*, error::ErrorCode, inbox::*, lifecycle::Status, org::*, runtime::*, work::*},
};
use support::*;

async fn open(guild: &Guild, agents: usize, limits: Limits) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let limits = WorkspaceLimits { ceilings: limits, period_seconds: None };
	Office::limited(callers, Delivery::Stream, agents, 9, limits).await
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn agent(office: &Office, n: usize) -> Party {
	Party::Agent(office.agents[n].id.clone())
}

fn contact(office: &Office) -> Party {
	Party::Member(office.workspace.escalation_contact.clone())
}

async fn led_by(office: &Office, leader: &Party, routing: Routing) -> Outcome<Department> {
	let wanted = CreateDepartment {
		name: "Research".into(),
		description: String::new(),
		instructions: String::new(),
		leader: leader.clone(),
		members: (0..office.agents.len()).map(|n| agent(office, n)).collect(),
		routing,
		max_concurrent_runs: None,
		limits: Limits::default(),
		extensions: Default::default(),
	};
	Ok(office.person.create_department(&office.workspace.id, &wanted, &random()).await?)
}

async fn create(office: &Office, change: impl FnOnce(&mut CreateWorkItem)) -> Result<WorkItem, Error> {
	let mut task = office.task(0);
	change(&mut task);
	office.person.create_work_item(&office.workspace.id, &task, &random()).await
}

async fn work_for(office: &Office, department: &Department) -> Outcome<WorkItem> {
	Ok(create(office, |task| task.assignee = Some(Assignee::Department(department.id.clone()))).await?)
}

async fn read(office: &Office, item: &WorkItem) -> Outcome<WorkItem> {
	Ok(office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?)
}

async fn asks(office: &Office, item: &WorkItem) -> Outcome<Vec<Ask>> {
	let query = AskQuery { work_item_id: Some(item.id.clone()), ..Default::default() };
	let mut asks = office.person.list_asks(&office.workspace.id, &query).await?.items;
	asks.sort_by(|a, b| (a.created_at.0, &a.id).cmp(&(b.created_at.0, &b.id)));
	Ok(asks)
}

/// The one open ask of a work item.
async fn asked(office: &Office, item: &WorkItem) -> Outcome<Ask> {
	let mut open: Vec<Ask> = asks(office, item).await?.into_iter().filter(|a| a.state == AskState::Open).collect();
	if open.len() == 1 { Ok(open.remove(0)) } else { Err(format!("{open:?}").into()) }
}

fn route(reason: Option<&str>, unclaimed: bool) -> AskBody {
	AskBody::Routing { declined_reason: reason.map(Into::into), unclaimed }
}

async fn name(office: &Office, caller: &Client, ask: &Ask, assignee: Party) -> Result<Ask, Error> {
	let assignee = match assignee {
		Party::Agent(id) => Assignee::Agent(id),
		Party::Member(id) => Assignee::Member(id),
	};
	let answer = Answer::Routing { assignee, note: "You know this best".into() };
	caller.answer_ask(&office.workspace.id, &ask.id, &AnswerAsk { answer, usage: None }, &random()).await
}

async fn take(office: &Office, n: usize, item: &WorkItem) -> Result<Briefing, Error> {
	office.worker(n).claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await
}

async fn submit(office: &Office, n: usize, briefing: &Briefing) -> Result<WorkItem, Error> {
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	office.worker(n).submit_run(&Held::from(briefing), &submit, &random()).await
}

async fn decline(office: &Office, n: usize, item: &WorkItem) -> Result<WorkItem, Error> {
	let no = Decline { reason: "I cannot read French".into() };
	office.worker(n).decline_work_item(&office.workspace.id, &item.id, &no, &random()).await
}

async fn assign(
	office: &Office,
	caller: &Client,
	item: &WorkItem,
	assignee: Option<Assignee>,
) -> Result<WorkItem, Error> {
	let wanted = Assign { assignee, note: String::new() };
	caller.assign_work_item(&office.workspace.id, &item.id, &wanted, &random()).await
}

async fn set_state(office: &Office, n: usize, state: AgentState) -> Outcome {
	let agent = &office.agents[n];
	let wanted = PutAgent {
		name: agent.name.clone(),
		description: agent.description.clone(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: Some(agent.access),
		state: Some(state),
		max_concurrent_runs: Some(agent.max_concurrent_runs),
		capabilities: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	office.runtime.put_agent(&office.workspace.id, &office.runtime_id, &agent.external_id, &wanted).await?;
	Ok(())
}

async fn change(office: &Office, department: &Department, wanted: UpdateDepartment) -> Outcome<Department> {
	let (id, alice) = (&office.workspace.id, &office.person);
	let now = alice.get_department(id, &department.id).await?.revision;
	Ok(alice.update_department(id, &department.id, now, &wanted, &random()).await?)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_leader_names_the_worker() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3, Limits::default()).await?;
	let research = led_by(&office, &agent(&office, 0), Routing::Leader).await?;
	let reviewed = create(&office, |task| {
		task.assignee = Some(Assignee::Department(research.id.clone()));
		task.review = ReviewPolicy::Reviewer { reviewer: agent(&office, 2) };
	})
	.await?;
	assert_eq!((reviewed.status, &reviewed.holds[..]), (Status::Queued, &[Hold::Unrouted][..]));
	let ask = asked(&office, &reviewed).await?;
	assert_eq!((&ask.to, &ask.body, &ask.escalated_from), (&agent(&office, 0), &route(None, false), &None));
	assert!(ask.escalates_at.is_some());
	// The leader sees it. The others do not know of it yet.
	assert_eq!(code(take(&office, 0, &reviewed).await), Some(ErrorCode::NotClaimable));
	assert_eq!(code(take(&office, 1, &reviewed).await), Some(ErrorCode::NotFound));

	let leader = office.worker(0);
	assert_eq!(code(name(&office, &office.worker(1), &ask, agent(&office, 1)).await), Some(ErrorCode::NotFound));
	assert_eq!(code(name(&office, &leader, &ask, agent(&office, 2)).await), Some(ErrorCode::NotIndependent));
	let other = AnswerAsk { answer: Answer::Question { text: "No".into() }, usage: None };
	let other = leader.answer_ask(&office.workspace.id, &ask.id, &other, &random()).await;
	assert_eq!(code(other), Some(ErrorCode::InvalidRequest));
	let answered = name(&office, &leader, &ask, agent(&office, 1)).await?;
	assert_eq!((answered.state, answered.answered_by), (AskState::Answered, Some(agent(&office, 0))));
	let now = read(&office, &reviewed).await?;
	assert_eq!((&now.holds[..], &now.department_id), (&[][..], &Some(research.id.clone())));
	assert_eq!(code(take(&office, 0, &reviewed).await), Some(ErrorCode::NotClaimable));
	take(&office, 1, &reviewed).await?;
	assert_eq!(asks(&office, &reviewed).await?.len(), 1);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn declined_unclaimed_and_orphaned_work_goes_back_to_the_leader() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3, Limits { max_returns: Some(3), ..Default::default() }).await?;
	let id = &office.workspace.id;
	// Every department has a leader, also one with open routing.
	let research = led_by(&office, &agent(&office, 0), Routing::Open).await?;
	let item = create(&office, |task| {
		task.department_id = Some(research.id.clone());
		task.assignee = Some(Assignee::Agent(office.agents[1].id.clone()));
	})
	.await?;
	assert_eq!(asks(&office, &item).await?, []);
	let back = decline(&office, 1, &item).await?;
	assert_eq!((back.status, back.returns, &back.holds[..]), (Status::Queued, 1, &[Hold::Unrouted][..]));
	let ask = asked(&office, &item).await?;
	assert_eq!((&ask.to, &ask.body), (&agent(&office, 0), &route(Some("I cannot read French"), false)));
	assert_eq!(code(take(&office, 2, &item).await), Some(ErrorCode::NotFound));
	name(&office, &office.worker(0), &ask, agent(&office, 2)).await?;

	// As if nobody had taken it for an hour and a half.
	guild
		.edit("work_items", &format!("{id}/{}", item.id), |doc| {
			let since = doc["offered_since_ms"].as_i64().expect("the time runs");
			doc["offered_since_ms"] = (since - 5_400_000).into();
		})
		.await?;
	let urgent = UpdateWorkItem { priority: Some(Priority::Urgent), ..Default::default() };
	let now = read(&office, &item).await?.revision;
	office.person.update_work_item(id, &item.id, now, &urgent, &random()).await?;
	let ask = asked(&office, &item).await?;
	assert_eq!((&ask.to, &ask.body), (&agent(&office, 0), &route(None, true)));
	name(&office, &office.worker(0), &ask, agent(&office, 1)).await?;
	assert_eq!(read(&office, &item).await?.returns, 2);

	// It cannot go around for ever.
	decline(&office, 1, &item).await?;
	let ask = asked(&office, &item).await?;
	assert!(matches!(ask.body, AskBody::Decision { reason: StopReason::Returns, .. }), "{ask:?}");
	assert_eq!(ask.to, contact(&office));

	// An agent that is gone leaves its work to the leader, with a run or without.
	let held = office.assign(1).await?;
	let given = |task: &mut CreateWorkItem| {
		task.department_id = Some(research.id.clone());
		task.assignee = Some(Assignee::Agent(office.agents[1].id.clone()));
	};
	let (running, queued) = (create(&office, given).await?, create(&office, given).await?);
	take(&office, 1, &running).await?;
	set_state(&office, 1, AgentState::Archived).await?;
	for item in [&running, &queued] {
		let ask = asked(&office, item).await?;
		assert_eq!((&ask.to, &ask.body), (&agent(&office, 0), &route(None, true)));
		assert_eq!(read(&office, item).await?.holds, [Hold::Unrouted]);
	}
	// Without a department there is no leader.
	let ask = asked(&office, &held).await?;
	assert!(matches!(ask.body, AskBody::Decision { reason: StopReason::AssigneeGone, .. }), "{ask:?}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_can_always_answer() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3, Limits::default()).await?;
	let research = led_by(&office, &agent(&office, 0), Routing::Leader).await?;
	let first = work_for(&office, &research).await?;
	set_state(&office, 0, AgentState::Paused).await?;
	let second = work_for(&office, &research).await?;
	let ask = asked(&office, &second).await?;
	assert_eq!((&ask.to, &ask.escalated_from), (&contact(&office), &Some(agent(&office, 0))));
	name(&office, &office.person, &ask, agent(&office, 2)).await?;
	take(&office, 2, &second).await?;

	// A new leader gets what the old one left.
	let old = asked(&office, &first).await?;
	assert_eq!(old.to, agent(&office, 0));
	change(&office, &research, UpdateDepartment { leader: Some(agent(&office, 1)), ..Default::default() }).await?;
	let new = asked(&office, &first).await?;
	assert_eq!(new.to, agent(&office, 1));
	assert_eq!(asks(&office, &first).await?[0].state, AskState::Canceled);

	// Without `leader` routing, the department takes it by itself.
	change(&office, &research, UpdateDepartment { routing: Some(Routing::Open), ..Default::default() }).await?;
	assert!(asked(&office, &first).await.is_err());
	take(&office, 2, &first).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_ask_ends_when_the_work_moves_on() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, Limits::default()).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let research = led_by(&office, &agent(&office, 0), Routing::Leader).await?;
	let item = work_for(&office, &research).await?;
	let ask = asked(&office, &item).await?;
	assign(&office, alice, &item, Some(Assignee::Agent(office.agents[1].id.clone()))).await?;
	assert_eq!(alice.get_ask(id, &ask.id).await?.state, AskState::Canceled);
	assert_eq!(code(name(&office, &office.worker(0), &ask, agent(&office, 1)).await), Some(ErrorCode::AlreadyAnswered));

	// Without an assignee it goes to its department, whose leader is asked.
	assign(&office, alice, &item, None).await?;
	let ask = asked(&office, &item).await?;
	alice.shelve_work_item(id, &item.id, &random()).await?;
	assert_eq!(alice.get_ask(id, &ask.id).await?.state, AskState::Canceled);
	alice.start_work_item(id, &item.id, &random()).await?;
	let ask = asked(&office, &item).await?;
	let close = Close { outcome: CloseAs::Canceled, reason: "Not needed".into() };
	alice.close_work_item(id, &item.id, &close, &random()).await?;
	assert_eq!(alice.get_ask(id, &ask.id).await?.state, AskState::Canceled);
	guild.clean().await
}

/// Nobody has to choose a worker for work that cannot start.
#[tokio::test(flavor = "multi_thread")]
async fn a_leader_is_asked_when_work_can_start_and_that_counts() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, Limits { max_runs_per_period: Some(2), ..Default::default() }).await?;
	let id = &office.workspace.id;
	let research = led_by(&office, &agent(&office, 0), Routing::Leader).await?;
	let blocker = office.assign(1).await?;
	let blocked = create(&office, |task| {
		task.assignee = Some(Assignee::Department(research.id.clone()));
		task.blocked_by = vec![blocker.id.clone()];
	})
	.await?;
	assert_eq!(asks(&office, &blocked).await?, []);
	let briefing = take(&office, 1, &blocker).await?;
	submit(&office, 1, &briefing).await?;
	let ask = asked(&office, &blocked).await?;
	// The run and the ask used up the period.
	let next = work_for(&office, &research).await?;
	assert!(next.holds.contains(&Hold::Limit), "{next:?}");
	assert_eq!(asks(&office, &next).await?, []);
	name(&office, &office.worker(0), &ask, agent(&office, 1)).await?;
	assert_eq!(code(take(&office, 1, &blocked).await), Some(ErrorCode::NotClaimable));
	let more = Limits { max_runs_per_period: Some(9), ..Default::default() };
	let more = WorkspaceLimits { ceilings: more, period_seconds: None };
	let more = UpdateWorkspace { limits: Some(more), ..Default::default() };
	office.person.update_workspace(id, office.workspace.revision, &more, &random()).await?;
	until("the leader is asked", 60, async || Ok(asked(&office, &next).await.ok())).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leader_plans_and_steers_the_work_of_the_department() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3, Limits::default()).await?;
	let (id, leader) = (&office.workspace.id, office.worker(0));
	let research = led_by(&office, &agent(&office, 0), Routing::Open).await?;
	let item = work_for(&office, &research).await?;
	let outside = office.assign(1).await?;
	let urgent = UpdateWorkItem { priority: Some(Priority::Urgent), ..Default::default() };

	// The leader also sees what a person gave to one agent of the department.
	let direct = create(&office, |task| {
		task.department_id = Some(research.id.clone());
		task.assignee = Some(Assignee::Agent(office.agents[1].id.clone()));
	})
	.await?;
	assert_eq!(leader.get_work_item(id, direct.id.as_str()).await?.id, direct.id);
	assert_eq!(code(office.worker(2).get_work_item(id, direct.id.as_str()).await), Some(ErrorCode::NotFound));

	assert!(office.worker(2).update_work_item(id, &item.id, item.revision, &urgent, &random()).await.is_err());
	assert!(leader.update_work_item(id, &outside.id, outside.revision, &urgent, &random()).await.is_err());
	let changed = leader.update_work_item(id, &item.id, item.revision, &urgent, &random()).await?;
	assert_eq!(changed.priority, Priority::Urgent);
	let more = Limits { max_children: Some(50), ..Default::default() };
	let less =
		UpdateWorkItem { limits: Some(Limits { max_children: Some(1), ..Default::default() }), ..Default::default() };
	let lowered = leader.update_work_item(id, &item.id, changed.revision, &less, &random()).await?;
	let more = UpdateWorkItem { limits: Some(more), ..Default::default() };
	let raised = leader.update_work_item(id, &item.id, lowered.revision, &more, &random()).await;
	assert_eq!(code(raised), Some(ErrorCode::PersonRequired));

	leader.shelve_work_item(id, &item.id, &random()).await?;
	leader.start_work_item(id, &item.id, &random()).await?;
	assign(&office, &leader, &item, Some(Assignee::Agent(office.agents[1].id.clone()))).await?;
	let held = Held::from(&take(&office, 1, &item).await?);
	let guidance = |restart| SendGuidance { to: Recipient::Worker, text: "Start with the summary".into(), restart };
	leader.send_guidance(id, &item.id, &guidance(false), &random()).await?;
	assert!(office.worker(2).send_guidance(id, &item.id, &guidance(false), &random()).await.is_err());
	leader.send_guidance(id, &item.id, &guidance(true), &random()).await?;
	let late = office.worker(1).heartbeat_run(&held, &Heartbeat::default()).await;
	assert_eq!(code(late), Some(ErrorCode::StaleFence));
	let close = Close { outcome: CloseAs::Canceled, reason: "Not needed".into() };
	assert_eq!(leader.close_work_item(id, &item.id, &close, &random()).await?.status, Status::Canceled);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn decisions_go_to_a_person_who_leads_an_old_department() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, Limits { max_attempts: Some(1), ..Default::default() }).await?;
	let (id, alice, bob) = (&office.workspace.id, &office.person, client(&guild.url, "dev-person-bob"));
	let member = PutMember { role: Role::Member, display_name: "Bob".into() };
	let bob_id = Party::Member(alice.put_member(id, "bob", &member).await?.id);
	let research = led_by(&office, &agent(&office, 0), Routing::Open).await?;
	let research = guild.led_by_person(&office, &research, &bob_id).await?;
	let fail = async |item: &WorkItem| -> Outcome<Ask> {
		let held = Held::from(&take(&office, 1, item).await?);
		let release = Release { counts: true, reason: "Broken".into(), usage: None, continuation: None };
		office.worker(1).release_run(&held, &release, &random()).await?;
		asked(&office, item).await
	};
	let item = work_for(&office, &research).await?;
	let ask = fail(&item).await?;
	assert_eq!(ask.to, bob_id);
	let inbox = bob.list_inbox(&InboxQuery::default()).await?.items;
	assert!(inbox.iter().any(|entry| entry.ask_id.as_ref() == Some(&ask.id)), "{inbox:?}");
	let go = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	bob.answer_ask(id, &ask.id, &AnswerAsk { answer: go, usage: None }, &random()).await?;
	assert_eq!(read(&office, &item).await?.status, Status::Queued);

	// An agent cannot decide, so the originator does.
	change(&office, &research, UpdateDepartment { leader: Some(agent(&office, 0)), ..Default::default() }).await?;
	assert_eq!(fail(&work_for(&office, &research).await?).await?.to, contact(&office));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_leader_reviews_unless_they_did_the_work() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3, Limits::default()).await?;
	let id = &office.workspace.id;
	let nowhere = create(&office, |task| task.review = ReviewPolicy::Leader).await;
	let Err(Error::Refused(refusal)) = nowhere else { panic!("{nowhere:?}") };
	let named = (refusal.problem.code, refusal.problem.errors[0].field.as_str());
	assert_eq!(named, (ErrorCode::InvalidRequest, "/review/type"));
	let research = led_by(&office, &agent(&office, 0), Routing::Open).await?;
	let reviewed = |task: &mut CreateWorkItem| {
		task.assignee = Some(Assignee::Department(research.id.clone()));
		task.review = ReviewPolicy::Leader;
	};
	let item = create(&office, reviewed).await?;
	let done = submit(&office, 1, &take(&office, 1, &item).await?).await?;
	assert_eq!(done.status, Status::InReview);
	let ask = asked(&office, &item).await?;
	assert!(matches!(ask.body, AskBody::Review { .. }));
	assert_eq!(ask.to, agent(&office, 0));
	let good = Answer::Review { verdict: Verdict::Approve, feedback: String::new() };
	let good = AnswerAsk { answer: good, usage: None };
	office.worker(0).answer_ask(id, &ask.id, &good, &random()).await?;
	assert_eq!(read(&office, &item).await?.status, Status::Completed);

	let own = create(&office, reviewed).await?;
	submit(&office, 0, &take(&office, 0, &own).await?).await?;
	let ask = asked(&office, &own).await?;
	assert_eq!((&ask.to, &ask.escalated_from), (&contact(&office), &Some(agent(&office, 0))));

	// A new leader reviews what still waits.
	let waits = create(&office, reviewed).await?;
	submit(&office, 1, &take(&office, 1, &waits).await?).await?;
	change(&office, &research, UpdateDepartment { leader: Some(agent(&office, 2)), ..Default::default() }).await?;
	assert_eq!(asked(&office, &waits).await?.to, agent(&office, 2));
	guild.clean().await
}
