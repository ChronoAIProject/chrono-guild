//! An agent that only gives work. `off.rs` has what it shares with an agent that is paused.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*, common::*, error::ErrorCode, event::EventBody, lifecycle::Status, operation::StreamQuery, org::*,
		runtime::*, trigger::*, work::*,
	},
};
use support::*;

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 9).await
}

/// Registers this agent of the office again.
async fn register(office: &Office, n: usize, takes_work: Option<bool>) -> Outcome<Agent> {
	let wanted = PutAgent {
		name: format!("worker {n}"),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: None,
		state: None,
		takes_work,
		scopes: None,
		max_concurrent_runs: Some(9),
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	let name = &office.agents[n].external_id;
	Ok(office.runtime.put_agent(&office.workspace.id, &office.runtime_id, name, &wanted).await?)
}

/// The field that names an agent which only gives work.
#[track_caller]
fn wrong<T: std::fmt::Debug>(outcome: Result<T, Error>) -> String {
	let Err(Error::Refused(refusal)) = outcome else { panic!("{outcome:?}") };
	assert_eq!(refusal.problem.code, ErrorCode::InvalidRequest);
	let [error] = &refusal.problem.errors[..] else { panic!("{:?}", refusal.problem) };
	assert_eq!(error.message, "is an agent that only gives work and takes none");
	error.field.clone()
}

fn party(office: &Office, n: usize) -> Party {
	Party::Agent(office.agents[n].id.clone())
}

fn department(office: &Office, leader: Leader, routing: Routing) -> CreateDepartment {
	CreateDepartment {
		name: random(),
		description: String::new(),
		instructions: String::new(),
		leader,
		members: (0..office.agents.len()).map(|n| party(office, n)).collect(),
		roles: vec![],
		routing,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	}
}

async fn hold(office: &Office, n: usize, item: &WorkItem) -> Outcome<(Held, Client)> {
	let worker = office.worker(n);
	let held = Held::from(&worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?);
	let during = worker.during(&held);
	Ok((held, during))
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_can_choose_it() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	assert!(office.agents[1].takes_work);
	let giver = register(&office, 1, Some(false)).await?;
	assert!(!giver.takes_work && giver.enabled && giver.state == AgentState::Active);
	let assignee = Assignee::Agent(giver.id.clone());
	let reviewer = ReviewPolicy::Reviewer { reviewer: party(&office, 1) };

	assert_eq!(wrong(alice.create_work_item(id, &office.task(1), &random()).await), "/assignee/id");
	let reviewed = CreateWorkItem { review: reviewer.clone(), ..office.task(0) };
	assert_eq!(wrong(alice.create_work_item(id, &reviewed, &random()).await), "/review/reviewer/id");
	let item = office.assign(0).await?;
	let assign = Assign { assignee: Some(assignee.clone()), note: String::new() };
	assert_eq!(wrong(alice.assign_work_item(id, &item.id, &assign, &random()).await), "/assignee/id");
	let review = UpdateWorkItem { review: Some(reviewer), ..Default::default() };
	let refused = alice.update_work_item(id, &item.id, item.revision, &review, &random()).await;
	assert_eq!(wrong(refused), "/review/reviewer/id");
	let question = CreateAsk {
		to: party(&office, 1),
		text: "Which?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	assert_eq!(wrong(alice.create_ask(id, &item.id, &question, &random()).await), "/to/id");

	let (held, holder) = hold(&office, 0, &item).await?;
	let part = CreateWorkItem { parent_id: Some(item.id.clone()), ..office.task(1) };
	assert_eq!(wrong(holder.create_work_item(id, &part, &random()).await), "/assignee/id");
	assert_eq!(wrong(holder.create_ask(id, &item.id, &question, &random()).await), "/to/id");
	let hand_off = HandOff { to: assignee.clone(), note: "Go on".into(), usage: None };
	assert_eq!(wrong(holder.hand_off_run(&held, &hand_off, &random()).await), "/to/id");

	let led_by = |n| leads(&party(&office, n));
	let refused = alice.create_department(id, &department(&office, led_by(1), Routing::Leader), &random()).await;
	assert_eq!(wrong(refused), "/leader/id");
	let led = alice.create_department(id, &department(&office, led_by(2), Routing::Leader), &random()).await?;
	let lead = UpdateDepartment { leader: Some(led_by(1)), ..Default::default() };
	assert_eq!(wrong(alice.update_department(id, &led.id, led.revision, &lead, &random()).await), "/leader/id");
	let coordinate = UpdateWorkspace {
		coordinator: Some(Some(giver.id.clone())),
		coordinator_reads_all: true,
		..Default::default()
	};
	let now = alice.get_workspace(id).await?.revision;
	assert_eq!(wrong(alice.update_workspace(id, now, &coordinate, &random()).await), "/coordinator");
	let routed = CreateWorkItem { assignee: Some(Assignee::from(led.id.clone())), ..office.task(0) };
	let routed = alice.create_work_item(id, &routed, &random()).await?;
	let open = AskQuery { work_item_id: Some(routed.id.clone()), ..Default::default() };
	let choice = alice.list_asks(id, &open).await?.items.remove(0);
	assert_eq!(choice.to, party(&office, 2));
	let to_giver = Answer::Routing { assignee: assignee.clone(), note: String::new() };
	let to_giver = AnswerAsk { answer: to_giver, usage: None };
	let refused = office.worker(2).answer_ask(id, &choice.id, &to_giver, &random()).await;
	assert_eq!(wrong(refused), "/answer/assignee/id");
	let template = WorkTemplate {
		title: "News".into(),
		goal: "Read them".into(),
		acceptance_criteria: vec![],
		expected_values: vec![],
		priority: Default::default(),
		labels: vec![],
		department_id: None,
		project_id: None,
		assignee: Some(assignee),
		blocker_failed: None,
		on_failure: None,
		review: Default::default(),
		resources: vec![],
		limits: Default::default(),
	};
	let trigger = CreateTrigger { name: "News".into(), source: TriggerSource::Webhook, template };
	assert_eq!(wrong(alice.create_trigger(id, &trigger, &random()).await), "/template/assignee/id");

	// Whoever picks somebody from a list sees it before.
	let new = AgentQuery { may_start_for: Some(StartFor::New), ..Default::default() };
	for agent in alice.list_agents(id, &new).await?.items {
		let gives_only = agent.id == giver.id;
		let obstacles = if gives_only { vec![StartObstacle::TakesNoWork] } else { vec![] };
		assert_eq!(agent.may_start, Some(MayStart { allowed: !gives_only, obstacles }));
		assert_eq!(agent.takes_work, !gives_only);
	}
	let team = alice.get_team(id, &new).await?;
	assert_eq!(team.agents.iter().filter(|agent| !agent.takes_work).count(), 1);
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn its_work_goes_to_others_and_its_run_goes_on() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let originator = Party::Member(alice.get_me().await?.memberships[0].member_id.clone());
	let led = department(&office, leads(&party(&office, 2)), Routing::Leader);
	let led = alice.create_department(id, &led, &random()).await?;
	let running = office.assign(1).await?;
	let (held, _) = hold(&office, 1, &running).await?;
	let failing = office.assign(1).await?;
	let (failed, _) = hold(&office, 1, &failing).await?;
	let queued = office.assign(1).await?;
	let in_team = CreateWorkItem { department_id: Some(led.id.clone()), ..office.task(1) };
	let in_team = alice.create_work_item(id, &in_team, &random()).await?;
	let reviewed = ReviewPolicy::Reviewer { reviewer: party(&office, 1) };
	let reviewed =
		alice.create_work_item(id, &CreateWorkItem { review: reviewed, ..office.task(0) }, &random()).await?;
	let later = CreateWorkItem { start: false, ..office.task(1) };
	let later = alice.create_work_item(id, &later, &random()).await?;

	register(&office, 1, Some(false)).await?;
	let asked = async |item: &WorkItem| {
		let open = AskQuery { work_item_id: Some(item.id.clone()), ..Default::default() };
		let asks = alice.list_asks(id, &open).await?.items;
		let now = alice.get_work_item(id, item.id.as_str()).await?;
		Outcome::Ok((now.status, asks.into_iter().map(|ask| ask.to).collect::<Vec<_>>()))
	};
	// Without a leader whoever wanted the work decides what happens with it.
	assert_eq!(asked(&queued).await?, (Status::Waiting, vec![originator.clone()]));
	assert_eq!(asked(&in_team).await?, (Status::Queued, vec![party(&office, 2)]));
	assert_eq!(asked(&later).await?, (Status::Backlog, vec![]));
	alice.start_work_item(id, &later.id, &random()).await?;
	assert_eq!(asked(&later).await?, (Status::Waiting, vec![originator.clone()]));

	// A run that had begun goes on. What comes back does not go to the agent again.
	assert_eq!(asked(&running).await?, (Status::Working, vec![]));
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	assert_eq!(office.worker(1).submit_run(&held, &submit, &random()).await?.status, Status::Completed);
	let (held, _) = hold(&office, 0, &reviewed).await?;
	office.worker(0).submit_run(&held, &submit, &random()).await?;
	assert_eq!(asked(&reviewed).await?, (Status::InReview, vec![originator.clone()]));
	let give_back = Release { reason: "No time".into(), counts: true, continuation: None, usage: None };
	office.worker(1).release_run(&failed, &give_back, &random()).await?;
	assert_eq!(asked(&failing).await?, (Status::Waiting, vec![originator]));

	// In an open department the others get the work, and it takes work again once it says so.
	let open =
		alice.create_department(id, &department(&office, leads(&party(&office, 2)), Routing::Open), &random()).await?;
	let shared = CreateWorkItem { assignee: Some(Assignee::from(open.id)), ..office.task(0) };
	let shared = alice.create_work_item(id, &shared, &random()).await?;
	let claimed = async |n: usize| office.worker(n).claim_work_item(id, &shared.id, &claim(None), &random()).await;
	assert_eq!(claimed(1).await.err().and_then(|error| error.code()), Some(ErrorCode::NotFound));
	assert!(register(&office, 1, None).await?.takes_work);
	claimed(1).await?;
	check_records(&guild).await?;
	guild.clean().await
}

/// It still leads what it led before. Nobody waits for a decision that it no longer takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_decides_where_it_leads() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, alice, contact) = (&office.workspace.id, &office.person, office.other_contact().await?);
	let led = department(&office, leads(&party(&office, 1)), Routing::Leader);
	let led = alice.create_department(id, &led, &random()).await?;
	let task = CreateWorkItem { assignee: Some(Assignee::from(led.id.clone())), ..office.task(0) };
	let asked = async || {
		let item = alice.create_work_item(id, &task, &random()).await?;
		let open = AskQuery { work_item_id: Some(item.id), ..Default::default() };
		Outcome::Ok(alice.list_asks(id, &open).await?.items.remove(0))
	};
	assert_eq!(asked().await?.to, party(&office, 1));
	register(&office, 1, Some(false)).await?;
	let choice = asked().await?;
	assert_eq!((choice.to, choice.escalated_from), (contact, Some(party(&office, 1))));
	assert_eq!(choice.pass_reason, Some(PassReason::AgentStopped));
	assert_eq!(alice.get_department(id, &led.id).await?.leader, led.leader);
	register(&office, 1, None).await?;
	assert_eq!(asked().await?.to, party(&office, 1));
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn it_does_everything_else() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let (id, giver) = (&office.workspace.id, office.worker(1));
	register(&office, 1, Some(false)).await?;
	let connect = async |more: &[Scope]| {
		let scopes = [&[Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate], more].concat();
		office.person.put_connection(id, &office.runtime_id, &PutConnection::new(scopes)).await
	};
	connect(&[]).await?;
	let mut stream = giver.stream_events(id, &StreamQuery::default()).await?;
	let item = giver.create_work_item(id, &office.task(0), &random()).await?;
	assert_eq!(item.created_by, Actor::Agent(office.agents[1].id.clone()));
	let (held, _) = hold(&office, 0, &item).await?;
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	office.worker(0).submit_run(&held, &submit, &random()).await?;
	// It hears how its work ends, and can read the result.
	loop {
		match next(&mut stream, 20).await?.ok_or("the stream ended")?.body {
			EventBody::WorkItemMoved(change) if change.work_item.status == Status::Completed => break,
			_ => continue,
		}
	}
	assert_eq!(giver.get_work_item(id, item.id.as_str()).await?.status, Status::Completed);
	connect(&[Scope::WorkspaceRead]).await?;
	let coordinator = Some(Some(office.agents[2].id.clone()));
	let appoint = UpdateWorkspace { coordinator, coordinator_reads_all: true, ..Default::default() };
	let now = office.person.get_workspace(id).await?.revision;
	office.person.update_workspace(id, now, &appoint, &random()).await?;
	let asked = giver
		.ask_coordinator(id, &AskCoordinator { text: "How is it?".into(), extensions: Default::default() }, &random())
		.await?;
	assert_eq!(asked.from, Actor::Agent(office.agents[1].id.clone()));
	check_records(&guild).await?;
	guild.clean().await
}

/// An older version stored it without the field.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_from_before_the_update_takes_work() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	let key = format!("{id}/{}", office.agents[0].id);
	let forget = |doc: &mut serde_json::Value| drop(doc["agent"].as_object_mut().unwrap().remove("takes_work"));
	guild.edit("agents", &key, forget).await?;
	assert!(office.person.get_agent(id, &office.agents[0].id, &Default::default()).await?.takes_work);
	let item = office.assign(0).await?;
	hold(&office, 0, &item).await?;
	// Registering it once more changes nothing.
	assert_eq!(register(&office, 0, None).await?.revision, office.agents[0].revision);
	guild.clean().await
}
