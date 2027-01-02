//! What the leader of a department does.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*, common::*, error::ErrorCode, inbox::InboxQuery, lifecycle::Status, org::*, runtime::*, work::*,
	},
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
		leader: leads(leader),
		members: (0..office.agents.len()).map(|n| agent(office, n)).collect(),
		roles: vec![],
		routing,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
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
	Ok(create(office, |task| task.assignee = Some(Assignee::from(department.id.clone()))).await?)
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

/// What the runtime says about this agent to change nothing.
fn unchanged(agent: &Agent) -> PutAgent {
	PutAgent {
		name: agent.name.clone(),
		description: agent.description.clone(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: Some(agent.access),
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(agent.max_concurrent_runs),
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	}
}

async fn set_state(office: &Office, n: usize, state: AgentState) -> Outcome {
	let agent = &office.agents[n];
	let wanted = PutAgent { state: Some(state), ..unchanged(agent) };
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
		task.assignee = Some(Assignee::from(research.id.clone()));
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
	let other = AnswerAsk { answer: Answer::Question { text: "No".into(), note: None }, usage: None };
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
	assert_eq!(ask.pass_reason, Some(PassReason::AgentStopped));
	name(&office, &office.person, &ask, agent(&office, 2)).await?;
	take(&office, 2, &second).await?;

	// A new leader gets what the old one left.
	let old = asked(&office, &first).await?;
	assert_eq!((old.to, old.pass_reason), (contact(&office), Some(PassReason::AgentStopped)));
	change(&office, &research, UpdateDepartment { leader: Some(leads(&agent(&office, 1))), ..Default::default() })
		.await?;
	let new = asked(&office, &first).await?;
	assert_eq!(new.to, agent(&office, 1));
	assert_eq!(asks(&office, &first).await?[0].state, AskState::Canceled);

	// Without `leader` routing, the department takes it by itself.
	change(&office, &research, UpdateDepartment { routing: Some(Routing::Open), ..Default::default() }).await?;
	assert!(asked(&office, &first).await.is_err());
	take(&office, 2, &first).await?;

	// The leader is there, and is not for everyone.
	change(&office, &research, UpdateDepartment { routing: Some(Routing::Leader), ..Default::default() }).await?;
	let id = &office.workspace.id;
	office.person.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let task = CreateWorkItem { assignee: Some(Assignee::from(research.id.clone())), ..office.task(0) };
	let his = client(&guild.url, "dev-person-bob").create_work_item(id, &task, &random()).await?;
	let ask = asked(&office, &his).await?;
	assert_eq!((&ask.to, &ask.escalated_from), (&contact(&office), &Some(agent(&office, 1))));
	assert_eq!(ask.pass_reason, Some(PassReason::NoAccess));

	// The connection of the leader's runtime does not let its agents work.
	let no_work = PutConnection::new(vec![Scope::AgentsManage]);
	office.person.put_connection(id, &office.runtime_id, &no_work).await?;
	let ask = asked(&office, &work_for(&office, &research).await?).await?;
	assert_eq!((&ask.to, &ask.escalated_from), (&contact(&office), &Some(agent(&office, 1))));
	assert_eq!(ask.pass_reason, Some(PassReason::Disconnected));
	guild.clean().await
}

/// Nobody waits an hour for a leader on a computer that is switched off.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_chooses_at_once_when_the_leader_is_offline() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3, Limits::default()).await?;
	let (id, alice, leader) = (&office.workspace.id, &office.person, agent(&office, 0));
	let research = led_by(&office, &leader, Routing::Leader).await?;
	let to = |task: &mut CreateWorkItem| {
		task.department_id = Some(research.id.clone());
		task.assignee = Some(Assignee::Agent(office.agents[1].id.clone()));
	};
	let instead = (contact(&office), Some(leader.clone()), Some(PassReason::Disconnected));
	let whom = async |item: &WorkItem| {
		let ask = asked(&office, item).await?;
		Outcome::Ok((ask.to, ask.escalated_from, ask.pass_reason))
	};
	let before = work_for(&office, &research).await?;
	let unclaimed = create(&office, to).await?;

	// A short cut does not count.
	guild.silent_for(id, &office.runtime_id, 150).await?;
	assert_eq!(whom(&work_for(&office, &research).await?).await?, (leader.clone(), None, None));
	guild.silent_for(id, &office.runtime_id, 200).await?;
	let routed = work_for(&office, &research).await?;
	assert_eq!(whom(&routed).await?, instead);
	let key = format!("{id}/{}", unclaimed.id);
	guild.edit("work_items", &key, |doc| doc["offered_since_ms"] = 1.into()).await?;
	let urgent = UpdateWorkItem { priority: Some(Priority::Urgent), ..Default::default() };
	alice.update_work_item(id, &unclaimed.id, unclaimed.revision, &urgent, &random()).await?;
	assert_eq!(whom(&unclaimed).await?, instead);
	assert_eq!(asked(&office, &unclaimed).await?.body, route(None, true));
	let declined = create(&office, to).await?;
	decline(&office, 1, &declined).await?;
	assert_eq!(whom(&declined).await?, instead);
	// The leader has the choice that it was asked for while it was there, and its time runs.
	assert_eq!(whom(&before).await?, (leader.clone(), None, None));
	// Whoever asks this agent itself waits for it.
	let question = CreateAsk {
		to: leader.clone(),
		text: "Which one?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let direct = alice.create_ask(id, &before.id, &question, &random()).await?;
	assert_eq!((direct.to, direct.escalated_from), (leader.clone(), None));
	assert!(direct.escalates_at.is_some());

	// It comes back. The person keeps what they were asked, can give it back, and new work goes to the leader.
	guild.silent_for(id, &office.runtime_id, 0).await?;
	alice.update_work_item(id, &routed.id, routed.revision, &urgent, &random()).await?;
	for item in [&routed, &unclaimed, &declined] {
		assert_eq!(whom(item).await?, instead);
	}
	let ask = asked(&office, &routed).await?;
	assert_eq!(code(name(&office, &office.worker(0), &ask, agent(&office, 2)).await), Some(ErrorCode::Forbidden));
	name(&office, alice, &ask, agent(&office, 2)).await?;
	take(&office, 2, &routed).await?;
	assign(&office, alice, &unclaimed, Some(Assignee::from(research.id.clone()))).await?;
	assert_eq!(whom(&unclaimed).await?, (leader.clone(), None, None));
	assert_eq!(whom(&work_for(&office, &research).await?).await?, (leader, None, None));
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
		task.assignee = Some(Assignee::from(research.id.clone()));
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
	let more = UpdateWorkspace { limits: Some(more.into()), ..Default::default() };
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
	let children = |most| {
		let limits = UpdateLimits { max_children: Some(most), ..Default::default() };
		UpdateWorkItem { limits: Some(limits), ..Default::default() }
	};
	let (less, more) = (children(Some(1)), children(Some(50)));
	let lowered = leader.update_work_item(id, &item.id, changed.revision, &less, &random()).await?;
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
async fn a_department_that_a_person_led_goes_on_without_a_leader() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, Limits { max_attempts: Some(1), ..Default::default() }).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let member = PutMember::new("Bob", Role::Member);
	let bob = Party::Member(alice.put_member(id, "bob", &member).await?.id);
	let research = led_by(&office, &agent(&office, 0), Routing::Leader).await?;
	let research = guild.led_by_person(&office, &research, &bob).await?;
	assert_eq!(research.leader, None);
	assert!(research.members.contains(&bob), "{:?}", research.members);
	assert_eq!(alice.list_departments(id, &Default::default()).await?.items, std::slice::from_ref(&research));

	// The escalation contact chooses who works, and reviews.
	let item = create(&office, |task| {
		task.assignee = Some(Assignee::from(research.id.clone()));
		task.review = ReviewPolicy::Leader { role: None };
	});
	let item = item.await?;
	let ask = asked(&office, &item).await?;
	assert!(matches!(ask.body, AskBody::Routing { .. }), "{ask:?}");
	assert_eq!((&ask.to, &ask.escalated_from), (&contact(&office), &None));
	let to = Answer::Routing { assignee: Assignee::Agent(office.agents[1].id.clone()), note: String::new() };
	alice.answer_ask(id, &ask.id, &AnswerAsk { answer: to, usage: None }, &random()).await?;
	submit(&office, 1, &take(&office, 1, &item).await?).await?;
	let ask = asked(&office, &item).await?;
	assert!(matches!(ask.body, AskBody::Review { .. }), "{ask:?}");
	assert_eq!((&ask.to, &ask.escalated_from), (&contact(&office), &None));

	// Everything else can change without a leader. A new one gets what still waits.
	let others = Some(vec![agent(&office, 1), bob.clone()]);
	let quiet = UpdateDepartment { members: others.clone(), description: Some("Quiet".into()), ..Default::default() };
	let quiet = change(&office, &research, quiet).await?;
	assert_eq!((&quiet.leader, Some(&quiet.members)), (&None, others.as_ref()));
	let led = UpdateDepartment { leader: Some(leads(&agent(&office, 0))), ..Default::default() };
	let led = change(&office, &quiet, led).await?;
	assert_eq!(led.leader, Some(leads(&agent(&office, 0))));
	assert_eq!(led.members, [agent(&office, 0), agent(&office, 1), bob]);
	assert_eq!(asked(&office, &item).await?.to, agent(&office, 0));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_leader_reviews_unless_they_did_the_work() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3, Limits::default()).await?;
	let id = &office.workspace.id;
	let nowhere = create(&office, |task| task.review = ReviewPolicy::Leader { role: None }).await;
	let Err(Error::Refused(refusal)) = nowhere else { panic!("{nowhere:?}") };
	let named = (refusal.problem.code, refusal.problem.errors[0].field.as_str());
	assert_eq!(named, (ErrorCode::InvalidRequest, "/review/type"));
	let research = led_by(&office, &agent(&office, 0), Routing::Open).await?;
	let reviewed = |task: &mut CreateWorkItem| {
		task.assignee = Some(Assignee::from(research.id.clone()));
		task.review = ReviewPolicy::Leader { role: None };
	};
	let item = create(&office, reviewed).await?;
	assert_eq!(serde_json::to_value(&item)?["notes"][0]["code"], "review_by_itself");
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
	assert_eq!(ask.pass_reason, Some(PassReason::NotIndependent));

	// A new leader reviews what still waits.
	let waits = create(&office, reviewed).await?;
	submit(&office, 1, &take(&office, 1, &waits).await?).await?;
	change(&office, &research, UpdateDepartment { leader: Some(leads(&agent(&office, 2))), ..Default::default() })
		.await?;
	assert_eq!(asked(&office, &waits).await?.to, agent(&office, 2));
	guild.clean().await
}

/// From now on, an agent reaches people through whoever leads it.
async fn through_a_lead(office: &Office) -> Outcome<Workspace> {
	set(office, UpdateWorkspace { questions_to_people: Some(QuestionsToPeople::ThroughLead), ..Default::default() })
		.await
}

async fn set(office: &Office, wanted: UpdateWorkspace) -> Outcome<Workspace> {
	let (id, alice) = (&office.workspace.id, &office.person);
	let now = alice.get_workspace(id).await?.revision;
	Ok(alice.update_workspace(id, now, &wanted, &random()).await?)
}

async fn coordinated_by(office: &Office, n: usize) -> Outcome<Workspace> {
	let coordinator = Some(Some(office.agents[n].id.clone()));
	set(office, UpdateWorkspace { coordinator, coordinator_reads_all: true, ..Default::default() }).await
}

/// Work that agent `n` holds, given to it by a person who is not asked anything.
async fn hold(office: &Office, n: usize, item: &WorkItem) -> Outcome<Client> {
	Ok(office.worker(n).during(&Held::from(&take(office, n, item).await?)))
}

async fn question(office: &Office, caller: &Client, item: &WorkItem, to: &Party) -> Result<Ask, Error> {
	let question = CreateAsk {
		to: to.clone(),
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	caller.create_ask(&office.workspace.id, &item.id, &question, &random()).await
}

/// Who has it, whom it is meant for, who had it or could not get it, and why.
fn way(ask: Ask) -> (Party, Option<Party>, Option<Party>, Option<PassReason>) {
	(ask.to, ask.meant_for.map(Party::Member), ask.escalated_from, ask.pass_reason)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_to_a_person_goes_to_the_nearest_lead_that_can_answer() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 5, Limits::default()).await?;
	let id = &office.workspace.id;
	let bob = office.other_contact().await?;
	let alice = Party::Member(office.workspace.escalation_contact.clone());
	let [worker, giver, leader, above, coordinator] = [0, 1, 2, 3, 4].map(|n| agent(&office, n));
	let research = led_by(&office, &leader, Routing::Open).await?;
	coordinated_by(&office, 4).await?;

	// Four agents lead this work, each for another reason.
	let parent = office.assign(3).await?;
	let at_parent = hold(&office, 3, &parent).await?;
	let part = CreateWorkItem {
		parent_id: Some(parent.id.clone()),
		department_id: Some(research.id.clone()),
		..office.task(1)
	};
	let part = at_parent.create_work_item(id, &part, &random()).await?;
	let held = Held::from(&take(&office, 1, &part).await?);
	let to = Assignee::Agent(office.agents[0].id.clone());
	office.worker(1).hand_off_run(&held, &HandOff { to, note: "Go on".into(), usage: None }, &random()).await?;
	let asks = hold(&office, 0, &part).await?;

	let direct = question(&office, &asks, &part, &alice).await?;
	assert_eq!(way(direct), (alice.clone(), None, None, None));
	assert!(!serde_json::to_string(&office.person.get_workspace(id).await?)?.contains("questions_to_people"));
	let set = through_a_lead(&office).await?;
	assert_eq!(set.questions_to_people, QuestionsToPeople::ThroughLead);

	let answer = AnswerAsk { answer: Answer::Question { text: "Blue".into(), note: None }, usage: None };
	for (n, lead) in [(1, &giver), (2, &leader), (3, &above), (4, &coordinator)] {
		let ask = question(&office, &asks, &part, &alice).await?;
		assert_eq!(way(ask.clone()), (lead.clone(), Some(alice.clone()), None, None));
		assert!(ask.escalates_at.is_some());
		assert_eq!(office.worker(n).get_work_item(id, part.id.as_str()).await?.id, part.id);
		let answered = office.worker(n).answer_ask(id, &ask.id, &answer, &random()).await?;
		assert_eq!((answered.state, answered.answered_by), (AskState::Answered, Some(lead.clone())));
		set_state(&office, n, AgentState::Paused).await?;
	}
	// Nobody leads it now, so the person hears it at once and sees who could not.
	let left = question(&office, &asks, &part, &alice).await?;
	assert!(left.escalates_at.is_none());
	assert_eq!(way(left), (alice, None, Some(giver), Some(PassReason::AgentStopped)));

	// The rule is for questions of agents to people.
	set_state(&office, 4, AgentState::Active).await?;
	assert_eq!(way(question(&office, &office.person, &part, &bob).await?), (bob, None, None, None));
	assert_eq!(way(question(&office, &asks, &part, &coordinator).await?), (coordinator, None, None, None));
	assert_ne!(worker, above);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_cannot_answer_a_question_from_a_lead_or_repeat_an_answer() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, Limits::default()).await?;
	let id = &office.workspace.id;
	let set = async |role| office.person.put_member(id, "bob", &PutMember::new("Bob", role)).await;
	let person = Party::Member(set(Role::Member).await?.id);
	let bob = client(&guild.url, "dev-person-bob");
	let team = led_by(&office, &agent(&office, 0), Routing::Open).await?;
	through_a_lead(&office).await?;
	let item = work_for(&office, &team).await?;
	let worker = hold(&office, 1, &item).await?;
	let ask = async || question(&office, &worker, &item, &person).await;
	let pass = PassAsk { reason: PassReason::NeedsPerson, note: None, usage: None };
	let forward = async |ask: Ask| office.worker(0).pass_ask(id, &ask.id, ask.revision, &pass, &random()).await;
	let answered = forward(ask().await?).await?;
	let answer = AnswerAsk { answer: Answer::Question { text: "Red".into(), note: None }, usage: None };
	let key = random();
	let send = async || bob.answer_ask(id, &answered.id, &answer, &key).await;
	let first = send().await?;
	let open = forward(ask().await?).await?;
	let at_lead = ask().await?;
	assert_eq!(open.to, person);

	set(Role::Viewer).await?;
	let repeat = send().await;
	let fresh = bob.answer_ask(id, &open.id, &answer, &random()).await;
	assert_eq!(code(repeat), Some(ErrorCode::Forbidden));
	assert_eq!(code(fresh), Some(ErrorCode::Forbidden));
	for ask in [office.person.get_ask(id, &open.id).await?, forward(at_lead).await?] {
		assert_eq!(ask.to, contact(&office));
		office.person.answer_ask(id, &ask.id, &answer, &random()).await?;
	}
	set(Role::Member).await?;
	assert_eq!(send().await?, first);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_lead_does_not_answer_goes_to_the_person_it_is_meant_for() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3, Limits::default()).await?;
	let id = &office.workspace.id;
	let alice = contact(&office);
	let bob = office.person.put_member(id, "bob", &PutMember::new("someone", Role::Member)).await?.id;
	let bob = Party::Member(bob);
	let lead = agent(&office, 0);
	let research = led_by(&office, &lead, Routing::Open).await?;
	through_a_lead(&office).await?;
	let item = work_for(&office, &research).await?;
	let asks = hold(&office, 1, &item).await?;
	let next = async || question(&office, &asks, &item, &bob).await;
	let now = async |ask: &Ask| Outcome::Ok(way(office.person.get_ask(id, &ask.id).await?));
	let moved = |why| (bob.clone(), Some(bob.clone()), Some(lead.clone()), Some(why));
	let bobs = client(&guild.url, "dev-person-bob");
	let waits_for_bob = async || Outcome::Ok(bobs.list_inbox(&InboxQuery::default()).await?.items.len());

	// The lead passes it on in its own words. Until then, the person has nothing to do.
	let ask = next().await?;
	assert_eq!(way(ask.clone()), (lead.clone(), Some(bob.clone()), None, None));
	assert_eq!(waits_for_bob().await?, 0);
	let note = "The colour is a matter of taste. I would take blue";
	let pass = PassAsk { reason: PassReason::NeedsPerson, note: Some(note.into()), usage: None };
	let passed = office.worker(0).pass_ask(id, &ask.id, ask.revision, &pass, &random()).await?;
	assert_eq!((passed.pass_note.as_deref(), passed.escalates_at), (Some(note), None));
	assert_eq!(way(passed), moved(PassReason::NeedsPerson));
	assert_eq!(waits_for_bob().await?, 1);
	let answer = AnswerAsk { answer: Answer::Question { text: "Red".into(), note: None }, usage: None };
	assert_eq!(bobs.answer_ask(id, &ask.id, &answer, &random()).await?.answered_by, Some(bob.clone()));

	// Nor does it wait for a lead that says nothing or cannot answer any more.
	let ask = next().await?;
	let past = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1);
	let key = format!("{id}/{}", ask.id);
	guild.edit_due(("asks", "i.late"), &key, past, |doc| doc["ask"]["escalates_at"] = past.to_string().into()).await?;
	until("the question to move", 30, async || {
		Ok((now(&ask).await? == moved(PassReason::NoAnswerInTime)).then_some(()))
	})
	.await?;
	let ask = next().await?;
	set_state(&office, 0, AgentState::Paused).await?;
	assert_eq!(now(&ask).await?, moved(PassReason::AgentStopped));
	set_state(&office, 0, AgentState::Active).await?;
	// An answer that the lead had begun before still counts.
	let begun = next().await?;
	set_state(&office, 0, AgentState::Paused).await?;
	let late = office.worker(0).answer_ask_at(id, &begun.id, begun.revision, &answer, &random()).await?;
	assert_eq!(way(late), (lead.clone(), Some(bob.clone()), None, None));
	set_state(&office, 0, AgentState::Active).await?;

	// Whoever left is asked nothing. The contact decides then, as for every other question.
	let (with_lead, with_bob) = (next().await?, ask);
	office.person.remove_member(id, "bob").await?;
	let to_contact = |from: &Party| (alice.clone(), Some(bob.clone()), Some(from.clone()), Some(PassReason::Gone));
	assert_eq!(now(&with_bob).await?, to_contact(&bob));
	assert_eq!(now(&with_lead).await?, (lead.clone(), Some(bob.clone()), None, None));
	set_state(&office, 0, AgentState::Archived).await?;
	assert_eq!(now(&with_lead).await?, to_contact(&lead));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_keeps_the_route_for_questions_after_a_claim() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, Limits::default()).await?;
	let (id, person, leader) = (&office.workspace.id, contact(&office), agent(&office, 1));
	let team = led_by(&office, &leader, Routing::Open).await?;
	through_a_lead(&office).await?;
	for policy in [OnFailure::Ask, OnFailure::End] {
		for direct in [true, false] {
			let item = create(&office, |task| {
				task.on_failure = Some(policy);
				task.department_id = Some(team.id.clone());
				if !direct {
					task.assignee = Some(team.id.clone().into());
				}
			})
			.await?;
			let run = take(&office, 0, &item).await?;
			let held = Held::from(&run);
			let caller = office.worker(0).during(&held);
			let expected = if direct { (person.clone(), None) } else { (leader.clone(), Some(person.clone())) };
			let check = async |worker: &Client| -> Outcome {
				let (to, meant_for, _, _) = way(question(&office, worker, &item, &person).await?);
				assert_eq!((to, meant_for), expected, "{policy:?}, direct={direct}");
				Ok(())
			};
			check(&caller).await?;
			if policy == OnFailure::Ask {
				let change = UpdateWorkItem { on_failure: Some(OnFailure::End), ..Default::default() };
				let now = read(&office, &item).await?;
				office.person.update_work_item(id, &item.id, now.revision, &change, &random()).await?;
			}
			let pause =
				Pause { until: WaitFor::Children { or_failed: false }, continuation: Some("next".into()), usage: None };
			office.worker(0).pause_run(&held, &pause, &random()).await?;
			check(&hold(&office, 0, &item).await?).await?;
		}
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_leads_or_works_for_that_person_asks_them_at_once() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 4, Limits { max_runs_per_period: Some(99), ..Default::default() }).await?;
	let (id, alice) = (&office.workspace.id, contact(&office));
	let bob = office.other_contact().await?;
	let [leader, coordinator] = [2, 3].map(|n| agent(&office, n));
	let research = led_by(&office, &leader, Routing::Open).await?;
	coordinated_by(&office, 3).await?;
	through_a_lead(&office).await?;
	let at_once = |to: &Party| (to.clone(), None, None, None);
	let first = |lead: &Party, person: &Party| (lead.clone(), Some(person.clone()), None, None);

	// Alice gave this to the agent itself. Nobody stands between them, but Bob is somebody else.
	let own = office.assign(0).await?;
	let asks = hold(&office, 0, &own).await?;
	assert_eq!(way(question(&office, &asks, &own, &alice).await?), at_once(&alice));
	let with_coordinator = question(&office, &asks, &own, &bob).await?;
	assert_eq!(way(with_coordinator.clone()), first(&coordinator, &bob));
	// It leads the part that it keeps for itself, and whoever asks is no lead for that.
	let part = CreateWorkItem { parent_id: Some(own.id.clone()), ..office.task(0) };
	let part = asks.create_work_item(id, &part, &random()).await?;
	let at_part = hold(&office, 0, &part).await?;
	assert_eq!(way(question(&office, &at_part, &part, &alice).await?), first(&coordinator, &alice));
	// This one she gave to the department.
	let shared = work_for(&office, &research).await?;
	let asks = hold(&office, 1, &shared).await?;
	let with_leader = question(&office, &asks, &shared, &alice).await?;
	assert_eq!(way(with_leader.clone()), first(&leader, &alice));

	// A leader and the coordinator are the ones who ask people, also about work that others lead.
	for n in [2, 3] {
		let item = create(&office, |task| {
			task.department_id = Some(research.id.clone());
			task.assignee = Some(Assignee::Agent(office.agents[n].id.clone()));
		})
		.await?;
		let leads = hold(&office, n, &item).await?;
		assert_eq!(way(question(&office, &leads, &item, &bob).await?), at_once(&bob));
	}

	// Whoever has a question keeps it when somebody else leads. A department that is archived has no lead.
	coordinated_by(&office, 0).await?;
	let another = UpdateDepartment { leader: Some(leads(&agent(&office, 3))), ..Default::default() };
	change(&office, &research, another).await?;
	let answer = AnswerAsk { answer: Answer::Question { text: "Blue".into(), note: None }, usage: None };
	for (n, ask, lead) in [(3, &with_coordinator, &coordinator), (2, &with_leader, &leader)] {
		let answered = office.worker(n).answer_ask(id, &ask.id, &answer, &random()).await?;
		assert_eq!(answered.answered_by.as_ref(), Some(lead));
	}
	assert_eq!(way(question(&office, &asks, &shared, &alice).await?), first(&agent(&office, 3), &alice));
	change(&office, &research, UpdateDepartment { state: Some(Lifecycle::Archived), ..Default::default() }).await?;
	assert_eq!(way(question(&office, &asks, &shared, &alice).await?), first(&agent(&office, 0), &alice));

	// If no agent can start in this period, the question is not refused. The person has it.
	let few = UpdateLimits { max_runs_per_period: Some(Some(1)), ..Default::default() };
	let limits = Some(UpdateWorkspaceLimits { ceilings: few, ..Default::default() });
	set(&office, UpdateWorkspace { limits, ..Default::default() }).await?;
	assert_eq!(way(question(&office, &asks, &shared, &alice).await?), at_once(&alice));
	assert_eq!(code(question(&office, &asks, &shared, &leader).await), Some(ErrorCode::LimitReached));

	// As before the setting.
	let limits = Some(UpdateWorkspaceLimits {
		ceilings: UpdateLimits { max_runs_per_period: Some(None), ..Default::default() },
		..Default::default()
	});
	let questions_to_people = Some(QuestionsToPeople::Direct);
	set(&office, UpdateWorkspace { limits, questions_to_people, ..Default::default() }).await?;
	assert_eq!(way(question(&office, &asks, &shared, &bob).await?), at_once(&bob));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn one_question_goes_through_at_most_one_lead() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 5, Limits::default()).await?;
	let id = &office.workspace.id;
	let alice = contact(&office);
	let research = led_by(&office, &agent(&office, 1), Routing::Open).await?;
	coordinated_by(&office, 2).await?;
	through_a_lead(&office).await?;
	let parent = office.assign(0).await?;
	let above = hold(&office, 0, &parent).await?;
	let task = CreateWorkItem {
		parent_id: Some(parent.id.clone()),
		department_id: Some(research.id.clone()),
		..office.task(1)
	};
	let part = above.create_work_item(id, &task, &random()).await?;
	let run = Held::from(&take(&office, 1, &part).await?);
	let to = Assignee::Agent(office.agents[0].id.clone());
	office.worker(1).hand_off_run(&run, &HandOff { to, note: "Go on".into(), usage: None }, &random()).await?;
	let worker = hold(&office, 0, &part).await?;
	let leader = async |n| {
		let leader = Some(leads(&agent(&office, n)));
		change(&office, &research, UpdateDepartment { leader, ..Default::default() }).await
	};
	for (round, n) in [1, 2, 1].into_iter().enumerate() {
		leader(1).await?;
		coordinated_by(&office, 2).await?;
		set_state(&office, 1, if n == 2 { AgentState::Paused } else { AgentState::Active }).await?;
		let first = question(&office, &worker, &part, &alice).await?;
		assert_eq!(first.to, agent(&office, n));
		if round == 2 {
			let past = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1);
			let key = format!("{id}/{}", first.id);
			guild
				.edit_due(("asks", "i.late"), &key, past, |doc| doc["ask"]["escalates_at"] = past.to_string().into())
				.await?;
			until("the person is asked", 30, async || Ok((asked(&office, &part).await?.to == alice).then_some(())))
				.await?;
		} else {
			let pass = PassAsk { reason: PassReason::NeedsPerson, note: None, usage: None };
			office.worker(n).pass_ask(id, &first.id, first.revision, &pass, &random()).await?;
		}
		leader(3).await?;
		coordinated_by(&office, 4).await?;
		let moved = asked(&office, &part).await?;
		assert_eq!((&moved.id, moved.revision), (&first.id, Revision(first.revision.0 + 1)));
		assert_eq!((moved.to, moved.escalated_from), (alice.clone(), Some(agent(&office, n))));
		let answer = AnswerAsk { answer: Answer::Question { text: "Yes".into(), note: None }, usage: None };
		office.person.answer_ask(id, &first.id, &answer, &random()).await?;
		let all = asks(&office, &part).await?;
		assert_eq!(all.len(), round + 1);
		assert!(all.iter().all(|ask| ask.state == AskState::Answered && ask.answered_by.as_ref() == Some(&alice)));
	}
	guild.clean().await
}

/// The worker did not choose the lead, so its own person need not be one whom the lead works for.
#[tokio::test(flavor = "multi_thread")]
async fn a_lead_hears_questions_about_its_work_from_the_agents_of_others() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, Limits::default()).await?;
	let (id, alice, lead) = (&office.workspace.id, contact(&office), agent(&office, 0));
	let bob = office.other_contact().await?;
	assert_ne!(bob, alice);
	let his = CreateRuntime {
		name: "Bob's".into(),
		principal: Some("svc".into()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let his = client(&guild.url, "dev-person-bob").create_runtime(&his, &random()).await?.runtime.id;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
	office.person.put_connection(id, &his, &scopes).await?;
	let wanted = PutAgent {
		name: "Bob's".into(),
		owner: NewAgentOwner::Person("bob".into()),
		access: Some(AgentAccess::Workspace),
		..unchanged(&office.agents[0])
	};
	let bobs = office.runtime.put_agent(id, &his, "bobs", &wanted).await?.id;
	coordinated_by(&office, 0).await?;
	through_a_lead(&office).await?;
	let item = create(&office, |task| task.assignee = None).await?;
	name(&office, &office.worker(0), &asked(&office, &item).await?, Party::Agent(bobs.clone())).await?;
	let worker = office.runtime.as_agent(&bobs);
	let briefing = worker.claim_work_item(id, &item.id, &claim(None), &random()).await?;
	let asks = worker.during(&Held::from(&briefing));
	assert_eq!(code(question(&office, &asks, &item, &lead).await), Some(ErrorCode::Forbidden));
	let ask = question(&office, &asks, &item, &alice).await?;
	assert_eq!(way(ask.clone()), (lead.clone(), Some(alice.clone()), None, None));
	assert_eq!(code(office.worker(1).get_work_item(id, item.id.as_str()).await), Some(ErrorCode::NotFound));
	let answer = AnswerAsk { answer: Answer::Question { text: "Yes".into(), note: None }, usage: None };
	assert!(office.person.answer_ask(id, &ask.id, &answer, &random()).await.is_err());
	// The rule is the same when its `access` changes meanwhile.
	for access in [AgentAccess::Workspace, AgentAccess::Owner] {
		let wanted = PutAgent { access: Some(access), ..unchanged(&office.agents[0]) };
		office.runtime.put_agent(id, &office.runtime_id, &office.agents[0].external_id, &wanted).await?;
		assert_eq!(office.person.get_ask(id, &ask.id).await?.to, lead);
	}
	let agent = &office.agents[0];
	let wanted = PutAgent { takes_work: Some(false), ..unchanged(agent) };
	office.runtime.put_agent(id, &office.runtime_id, &agent.external_id, &wanted).await?;
	let moved = asked(&office, &item).await?;
	assert_eq!(moved.id, ask.id);
	assert_eq!(way(moved), (alice.clone(), Some(alice.clone()), Some(lead), Some(PassReason::AgentStopped)));
	let inbox = office.person.list_inbox(&InboxQuery::default()).await?.items;
	assert_eq!(inbox.iter().filter(|entry| entry.ask_id.as_ref() == Some(&ask.id)).count(), 1);
	let done = office.person.answer_ask(id, &ask.id, &answer, &random()).await?;
	assert_eq!(done.answered_by, Some(alice));
	guild.clean().await
}
