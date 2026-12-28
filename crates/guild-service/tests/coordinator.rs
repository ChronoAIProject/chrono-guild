//! What the coordinator of a workspace does, reads and hears.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::*,
		error::ErrorCode,
		event::*,
		lifecycle::Status,
		operation::{EventQuery, StreamQuery},
		org::*,
		runtime::*,
		work::*,
	},
};
use support::{next, *};

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 9).await
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn agent(office: &Office, n: usize) -> Party {
	Party::Agent(office.agents[n].id.clone())
}

fn to_agent(office: &Office, n: usize) -> Assignee {
	Assignee::Agent(office.agents[n].id.clone())
}

fn contact(office: &Office) -> Party {
	Party::Member(office.workspace.escalation_contact.clone())
}

async fn change(office: &Office, caller: &Client, wanted: UpdateWorkspace) -> Result<Workspace, Error> {
	let id = &office.workspace.id;
	let now = office.person.get_workspace(id).await?.revision;
	caller.update_workspace(id, now, &wanted, &random()).await
}

async fn appoint(office: &Office, coordinator: Option<&Agent>) -> Result<Workspace, Error> {
	let coordinator_reads_all = coordinator.is_some();
	let coordinator = Some(coordinator.map(|agent| agent.id.clone()));
	change(office, &office.person, UpdateWorkspace { coordinator, coordinator_reads_all, ..Default::default() }).await
}

async fn create(office: &Office, change: impl FnOnce(&mut CreateWorkItem)) -> Result<WorkItem, Error> {
	let mut task = CreateWorkItem { assignee: None, ..office.task(0) };
	change(&mut task);
	office.person.create_work_item(&office.workspace.id, &task, &random()).await
}

async fn department(office: &Office, leader: usize, member: usize, routing: Routing) -> Outcome<Department> {
	let wanted = CreateDepartment {
		name: format!("Department {}", random()),
		description: String::new(),
		instructions: String::new(),
		leader: Leader::Agent(office.agents[leader].id.clone()),
		members: vec![agent(office, member)],
		roles: vec![],
		routing,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	Ok(office.person.create_department(&office.workspace.id, &wanted, &random()).await?)
}

async fn read(office: &Office, item: &WorkItem) -> Outcome<WorkItem> {
	Ok(office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?)
}

/// The one open ask of a work item, if there is one.
async fn asked(office: &Office, item: &WorkItem) -> Outcome<Option<Ask>> {
	let query = AskQuery { work_item_id: Some(item.id.clone()), state: Some(AskState::Open), ..Default::default() };
	let mut open = office.person.list_asks(&office.workspace.id, &query).await?.items;
	if open.len() > 1 { Err(format!("{open:?}").into()) } else { Ok(open.pop()) }
}

async fn asked_of(office: &Office, item: &WorkItem, whom: &Party) -> Outcome<Ask> {
	until("they are asked", 60, async || Ok(asked(office, item).await?.filter(|ask| ask.to == *whom))).await
}

async fn name(office: &Office, caller: &Client, ask: &Ask, assignee: Assignee) -> Result<Ask, Error> {
	let answer = Answer::Routing { assignee, note: String::new() };
	caller.answer_ask(&office.workspace.id, &ask.id, &AnswerAsk { answer, usage: None }, &random()).await
}

async fn take(office: &Office, n: usize, item: &WorkItem) -> Result<Held, Error> {
	let id = &office.workspace.id;
	Ok(Held::from(&office.worker(n).claim_work_item(id, &item.id, &claim(None), &random()).await?))
}

async fn submit(office: &Office, n: usize, held: &Held) -> Result<WorkItem, Error> {
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	office.worker(n).submit_run(held, &submit, &random()).await
}

async fn decline(office: &Office, n: usize, item: &WorkItem) -> Result<WorkItem, Error> {
	let no = Decline { reason: "I cannot read French".into() };
	office.worker(n).decline_work_item(&office.workspace.id, &item.id, &no, &random()).await
}

async fn archive(office: &Office, n: usize) -> Outcome {
	let agent = &office.agents[n];
	let wanted = PutAgent {
		name: agent.name.clone(),
		description: agent.description.clone(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: None,
		state: Some(AgentState::Archived),
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(agent.max_concurrent_runs),
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	office.runtime.put_agent(&office.workspace.id, &office.runtime_id, &agent.external_id, &wanted).await?;
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_appoints_an_agent_and_says_that_it_reads_everything() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let wanted = |reads_all| UpdateWorkspace {
		coordinator: Some(Some(office.agents[0].id.clone())),
		coordinator_reads_all: reads_all,
		..Default::default()
	};
	let silent = change(&office, &office.person, wanted(false)).await.unwrap_err();
	assert_eq!(silent.code(), Some(ErrorCode::InvalidRequest));
	assert!(silent.to_string().contains("coordinator_reads_all"), "{silent}");
	assert_eq!(code(change(&office, &office.worker(0), wanted(true)).await), Some(ErrorCode::PersonRequired));
	archive(&office, 1).await?;
	assert_eq!(code(appoint(&office, Some(&office.agents[1])).await), Some(ErrorCode::InvalidRequest));
	assert_eq!(office.person.get_workspace(id).await?.coordinator, None);

	let now = appoint(&office, Some(&office.agents[0])).await?;
	assert_eq!(now.coordinator, Some(office.agents[0].id.clone()));
	let audit = office.person.list_audit(id, &PageQuery::default()).await?.items;
	let audit: Vec<_> = audit.iter().filter(|a| a.fields.iter().any(|field| field == "coordinator")).collect();
	assert_eq!((audit.len(), &audit[0].operation[..], &audit[0].subject[..]), (1, "updateWorkspace", "alice"));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_coordinator_finds_someone_for_work_in_no_department() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 4).await?;
	let coordinator = office.worker(0);
	let early = create(&office, |_| ()).await?;
	assert_eq!((&early.holds[..], asked(&office, &early).await?), (&[Hold::Unrouted][..], None));
	appoint(&office, Some(&office.agents[0])).await?;

	// It also gets what waited before, and can give it to a department.
	let ask = asked_of(&office, &early, &agent(&office, 0)).await?;
	assert_eq!(ask.body, AskBody::Routing { declined_reason: None, unclaimed: false });
	let research = department(&office, 1, 2, Routing::Open).await?;
	name(&office, &coordinator, &ask, Assignee::from(research.id.clone())).await?;
	assert_eq!(read(&office, &early).await?.department_id, Some(research.id.clone()));
	take(&office, 2, &early).await?;

	// From then on, the work stays with the leader.
	let law = department(&office, 1, 2, Routing::Leader).await?;
	let led = create(&office, |task| task.assignee = Some(Assignee::from(law.id.clone()))).await?;
	let ask = asked(&office, &led).await?.ok_or("nobody was asked")?;
	assert_eq!(ask.to, agent(&office, 1));
	let on = name(&office, &office.worker(1), &ask, Assignee::from(research.id.clone())).await;
	assert_eq!(code(on), Some(ErrorCode::InvalidRequest));

	// Work that is declined comes back to it, and so does what a part of the work leaves open.
	let direct = create(&office, |task| task.assignee = Some(to_agent(&office, 3))).await?;
	let back = decline(&office, 3, &direct).await?;
	assert_eq!((back.assignee, back.returns, &back.holds[..]), (None, 1, &[Hold::Unrouted][..]));
	let ask = asked(&office, &direct).await?.ok_or("nobody was asked")?;
	assert_eq!(ask.to, agent(&office, 0));
	let why = AskBody::Routing { declined_reason: Some("I cannot read French".into()), unclaimed: false };
	assert_eq!(ask.body, why);
	name(&office, &coordinator, &ask, to_agent(&office, 0)).await?;
	let held = take(&office, 0, &direct).await?;
	let part = CreateWorkItem { assignee: None, parent_id: Some(direct.id.clone()), ..office.task(0) };
	let part = coordinator.during(&held).create_work_item(&office.workspace.id, &part, &random()).await?;
	assert_eq!(asked(&office, &part).await?.ok_or("nobody was asked")?.to, agent(&office, 0));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_does_not_go_around_for_ever() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	appoint(&office, Some(&office.agents[0])).await?;
	let item = create(&office, |task| {
		task.assignee = Some(to_agent(&office, 1));
		task.limits.max_returns = Some(2);
	})
	.await?;
	decline(&office, 1, &item).await?;
	let ask = asked(&office, &item).await?.ok_or("nobody was asked")?;
	name(&office, &office.worker(0), &ask, to_agent(&office, 1)).await?;
	decline(&office, 1, &item).await?;
	let ask = asked(&office, &item).await?.ok_or("nobody was asked")?;
	assert!(matches!(ask.body, AskBody::Decision { reason: StopReason::Returns, .. }), "{ask:?}");
	assert_eq!(ask.to, contact(&office));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_present_coordinator_reads_everything() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 4).await?;
	let id = &office.workspace.id;
	let foreign = create(&office, |task| task.assignee = Some(to_agent(&office, 3))).await?;
	let reads = async |n: usize, item: &WorkItem| {
		let (one, all) = (office.worker(n).get_work_item(id, item.id.as_str()).await, WorkItemQuery::default());
		let listed = office.worker(n).list_work_items(id, &all).await?.items.iter().any(|found| found.id == item.id);
		assert_eq!(one.is_ok(), listed);
		assert!(listed || code(one) == Some(ErrorCode::NotFound));
		Ok::<bool, Error>(listed)
	};
	assert!(!reads(0, &foreign).await?);
	appoint(&office, Some(&office.agents[0])).await?;
	assert!(reads(0, &foreign).await?);
	assert!(!reads(1, &foreign).await?);
	// It can also tell which work its own follows, whoever created that.
	let creates = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	office.person.put_connection(id, &office.runtime_id, &creates).await?;
	let next_work = CreateWorkItem { follows_id: Some(foreign.id.clone()), ..office.task(2) };
	let by = async |n: usize| office.worker(n).create_work_item(id, &next_work, &random()).await;
	assert_eq!(by(0).await?.follows_id, Some(foreign.id.clone()));
	assert_eq!(code(by(1).await), Some(ErrorCode::InvalidRequest));
	// The runtime itself reads no more than before. It has to ask as the agent.
	let mut stream = office.worker(0).stream_events(id, &StreamQuery::default()).await?;
	let more = create(&office, |task| task.assignee = Some(to_agent(&office, 3))).await?;
	while next(&mut stream, 20).await?.ok_or("it ended")?.subject != more.id.as_str() {}

	let waiting = create(&office, |_| ()).await?;
	asked_of(&office, &waiting, &agent(&office, 0)).await?;
	appoint(&office, Some(&office.agents[1])).await?;
	assert!(!reads(0, &foreign).await?);
	assert!(reads(1, &foreign).await?);
	asked_of(&office, &waiting, &agent(&office, 1)).await?;
	let hidden = create(&office, |task| task.assignee = Some(to_agent(&office, 3))).await?;
	let quiet = office.assign(0).await?;
	loop {
		let event = next(&mut stream, 40).await?.ok_or("it ended")?;
		assert_ne!(event.subject, hidden.id.as_str(), "a former coordinator still hears of everything");
		if event.subject == quiet.id.as_str() {
			break;
		}
	}

	// Without one, a person answers what it left open.
	let blocker = create(&office, |task| task.assignee = Some(to_agent(&office, 3))).await?;
	let blocked = create(&office, |task| task.assignee = Some(to_agent(&office, 2))).await?;
	office.person.put_blocker(id, &blocked.id, &blocker.id).await?;
	decline(&office, 2, &blocked).await?;
	assert_eq!(asked(&office, &blocked).await?, None);
	archive(&office, 1).await?;
	assert_eq!(office.person.get_workspace(id).await?.coordinator, None);
	let ask = asked(&office, &waiting).await?.ok_or("nobody is asked")?;
	assert_eq!((&ask.to, &ask.escalated_from), (&contact(&office), &Some(agent(&office, 1))));
	assert_eq!(ask.pass_reason, Some(PassReason::Gone));
	name(&office, &office.person, &ask, to_agent(&office, 2)).await?;
	let held = take(&office, 3, &blocker).await?;
	submit(&office, 3, &held).await?;
	let ask = asked(&office, &blocked).await?.ok_or("nobody is asked")?;
	assert!(matches!(ask.body, AskBody::Decision { reason: StopReason::Declined, .. }), "{ask:?}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_coordinator_that_goes_leaves_its_asks_to_a_person() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	appoint(&office, Some(&office.agents[0])).await?;
	let item = create(&office, |_| ()).await?;
	assert_eq!(asked(&office, &item).await?.ok_or("nobody was asked")?.to, agent(&office, 0));
	assert_eq!(appoint(&office, None).await?.coordinator, None);
	let ask = asked(&office, &item).await?.ok_or("nobody is asked")?;
	assert_eq!((&ask.to, &ask.escalated_from), (&contact(&office), &Some(agent(&office, 0))));
	assert_eq!(ask.pass_reason, Some(PassReason::NotCoordinator));

	// Someone is asked, so the originator need not hear that nobody is. Of the other work they hear.
	let id = &office.workspace.id;
	let other = create(&office, |_| ()).await?;
	let time_is_over = async |item: &WorkItem| {
		let key = format!("{id}/{}", item.id);
		guild.edit("work_items", &key, |doc| doc["offered_since_ms"] = 1.into()).await?;
		let now = read(&office, item).await?;
		let priority = if now.priority == Priority::Urgent { Priority::Normal } else { Priority::Urgent };
		let change = UpdateWorkItem { priority: Some(priority), ..Default::default() };
		office.person.update_work_item(id, &item.id, now.revision, &change, &random()).await?;
		let events = office.person.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
		let told = events.items.into_iter().filter(|event| matches!(event.body, EventBody::WorkItemUnrouted(_)));
		Outcome::Ok(told.map(|event| event.subject).collect::<Vec<_>>())
	};
	// Just after a start, Guild does not trust the time yet.
	until("they hear", 20, async || Ok((!time_is_over(&other).await?.is_empty()).then_some(()))).await?;
	assert_eq!(time_is_over(&item).await?, [other.id.to_string()]);
	guild.clean().await
}

/// An agent of another runtime, which `dev-service-other` runs.
async fn agent_of(office: &Office, other: &Client) -> Outcome<Agent> {
	let (id, person) = (&office.workspace.id, &office.person);
	let wanted = CreateRuntime {
		name: "Other".into(),
		principal: Some("other".into()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let runtime = person.create_runtime(&wanted, &random()).await?.runtime;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
	person.put_connection(id, &runtime.id, &scopes).await?;
	let wanted = PutAgent {
		name: "Coordinator".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: None,
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: None,
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	Ok(other.put_agent(id, &runtime.id, "one", &wanted).await?)
}

/// Its own runtime runs no other agent, so it is told only because of what the coordinator is.
#[tokio::test(flavor = "multi_thread")]
async fn the_coordinator_hears_how_whole_goals_go_and_of_every_stop() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let other = client(&guild.url, "dev-service-other");
	let coordinator = agent_of(&office, &other).await?;
	appoint(&office, Some(&coordinator)).await?;
	let mut stream = other.stream_runtime_events(&coordinator.runtime_id).await?;

	let root = office.assign(0).await?;
	let held = take(&office, 0, &root).await?;
	let part = CreateWorkItem { parent_id: Some(root.id.clone()), ..office.task(1) };
	let part = office.worker(0).during(&held).create_work_item(id, &part, &random()).await?;
	let pause = Pause { until: WaitFor::Children { or_failed: false }, usage: None, continuation: None };
	office.worker(0).pause_run(&held, &pause, &random()).await?;
	let of_part = take(&office, 1, &part).await?;
	submit(&office, 1, &of_part).await?;
	let held = take(&office, 0, &root).await?;
	submit(&office, 0, &held).await?;
	// Here a part stops, and nobody but a person can go on.
	let stopped = office.assign(0).await?;
	let held = take(&office, 0, &stopped).await?;
	let limits = Limits { max_returns: Some(1), ..Default::default() };
	let part = CreateWorkItem { parent_id: Some(stopped.id.clone()), limits, ..office.task(1) };
	let part = office.worker(0).during(&held).create_work_item(id, &part, &random()).await?;
	assert_eq!(decline(&office, 1, &part).await?.status, Status::Waiting);
	let close = Close { outcome: CloseAs::Canceled, reason: "Enough".into() };
	person.close_work_item(id, &stopped.id, &close, &random()).await?;

	let last = (stopped.id.to_string(), Status::Canceled);
	let mut heard = vec![];
	while heard.last() != Some(&last) {
		let event = next(&mut stream, 20).await?.ok_or("it ended")?;
		if event.subject.starts_with("wrk_") {
			let EventBody::WorkItemMoved(moved) = event.body else { return Err(format!("{event:?}").into()) };
			heard.push((event.subject, moved.work_item.status));
		}
	}
	let whole = |status| (root.id.to_string(), status);
	let stop = (part.id.to_string(), Status::Waiting);
	assert_eq!(heard, [whole(Status::Waiting), whole(Status::Completed), stop, last]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_coordinator_reviews_for_a_leader_who_cannot() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 4).await?;
	let research = department(&office, 1, 2, Routing::Open).await?;
	appoint(&office, Some(&office.agents[0])).await?;
	let reviewed = async |worker: usize| {
		let item = create(&office, |task| {
			task.department_id = Some(research.id.clone());
			task.assignee = Some(to_agent(&office, worker));
			task.review = ReviewPolicy::Leader { role: None };
		})
		.await?;
		let held = take(&office, worker, &item).await?;
		submit(&office, worker, &held).await?;
		let ask = asked(&office, &item).await?.ok_or("nobody reviews")?;
		assert!(matches!(ask.body, AskBody::Review { .. }), "{ask:?}");
		Ok::<_, Box<dyn std::error::Error + Send + Sync>>((item, ask.to))
	};
	assert_eq!(reviewed(2).await?.1, agent(&office, 1));
	// The coordinator did this one. Its leader still can.
	assert_eq!(reviewed(0).await?.1, agent(&office, 1));
	let (first, reviewer) = reviewed(1).await?;
	assert_eq!(reviewer, agent(&office, 0));
	let second = reviewed(1).await?.0;

	let ask = asked(&office, &first).await?.ok_or("nobody reviews")?;
	let good = Answer::Review { verdict: Verdict::Approve, feedback: String::new() };
	let good = AnswerAsk { answer: good, usage: None };
	office.worker(0).answer_ask(&office.workspace.id, &ask.id, &good, &random()).await?;
	assert_eq!(read(&office, &first).await?.status, Status::Completed);

	// Here the leader did the work and the coordinator a part of it.
	let shared = create(&office, |task| {
		task.department_id = Some(research.id.clone());
		task.assignee = Some(to_agent(&office, 1));
		task.review = ReviewPolicy::Leader { role: None };
	})
	.await?;
	let held = take(&office, 1, &shared).await?;
	let part = CreateWorkItem { parent_id: Some(shared.id.clone()), ..office.task(0) };
	let part = office.worker(1).during(&held).create_work_item(&office.workspace.id, &part, &random()).await?;
	let of_part = take(&office, 0, &part).await?;
	submit(&office, 0, &of_part).await?;
	submit(&office, 1, &held).await?;
	assert_eq!(asked(&office, &shared).await?.ok_or("nobody reviews")?.to, contact(&office));

	appoint(&office, Some(&office.agents[3])).await?;
	assert_eq!(asked(&office, &second).await?.ok_or("nobody reviews")?.to, agent(&office, 3));
	// The leader is the coordinator now, so only a person had no part in it.
	appoint(&office, Some(&office.agents[1])).await?;
	assert_eq!(asked(&office, &second).await?.ok_or("nobody reviews")?.to, contact(&office));
	guild.clean().await
}

/// Archives the coordinator while it works, and says what happened: the events, the work, and the record.
async fn what_archiving_does(guild: &Guild, by_its_id_alone: bool) -> Outcome<(Vec<String>, String)> {
	let office = open(guild, 2).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, &office.agents[0]);
	let research = department(&office, 0, 1, Routing::Leader).await?;
	appoint(&office, Some(worker)).await?;
	let active = office.person.create_work_item(id, &office.task(0), &random()).await?;
	let held = take(&office, 0, &active).await?;
	let waits = office.assign(0).await?;
	let led = create(&office, |task| task.department_id = Some(research.id.clone())).await?;
	let ask = asked_of(&office, &led, &agent(&office, 0)).await?;
	let all = async || {
		let events = person.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
		Outcome::Ok(events.items)
	};
	let before = all().await?.len();
	let archive_it = async || {
		if by_its_id_alone {
			office.runtime.archive_agent(id, &office.runtime_id, &worker.external_id).await?;
			return Ok(());
		}
		archive(&office, 0).await
	};
	archive_it().await?;

	let mut told = vec![];
	for event in all().await?.split_off(before) {
		let event = serde_json::to_value(event)?;
		told.push(format!("{} {}", event["type"], event["data"]["fields"]));
	}
	let gone = person.get_agent(id, &worker.id, &Default::default()).await?;
	assert_eq!((gone.state, gone.active_runs), (AgentState::Archived, 0));
	assert_eq!(person.get_workspace(id).await?.coordinator, None);
	assert_eq!(person.get_run(id, &held.run_id).await?.state, RunState::Revoked);
	let mut left = vec![];
	for item in [&active, &waits, &led] {
		let now = read(&office, item).await?;
		let asked = asked(&office, item).await?.map(|ask| ask.body);
		left.push(format!("{:?} {:?} {asked:?} {}", now.status, now.holds, now.returns));
		assert_eq!(now.assignee, None);
	}
	left.push(format!("{:?}", person.get_ask(id, &ask.id).await?.to == contact(&office)));

	let newest = async || {
		let page = person.list_audit(id, &PageQuery { limit: Some(1), cursor: None }).await?;
		Outcome::Ok(page.items.into_iter().next().ok_or("there is no record")?)
	};
	let record = newest().await?;
	assert_eq!((record.fields, record.target), (vec!["state".to_owned()], worker.id.to_string()));
	assert_eq!(record.actor, Some(Actor::Runtime(office.runtime_id.clone())));
	assert_eq!(record.operation, if by_its_id_alone { "archiveAgent" } else { "putAgent" });

	// Again, it changes nothing.
	let count = all().await?.len();
	archive_it().await?;
	assert_eq!((all().await?.len(), person.get_agent(id, &worker.id, &Default::default()).await?), (count, gone));
	assert_eq!(newest().await?.fields, Vec::<String>::new());
	Ok((told, left.join("\n")))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runtime_that_forgot_the_owner_archives_an_agent_as_put_agent_does() -> Outcome {
	let guild = Guild::start(2).await?;
	let (usual, alone) = tokio::join!(what_archiving_does(&guild, false), what_archiving_does(&guild, true));
	let (usual, alone) = (usual?, alone?);
	assert_eq!(usual, alone);
	assert_eq!(alone.0[..2], [r#""agent.updated" ["state"]"#, r#""workspace.updated" ["coordinator"]"#]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runtime_archives_only_its_own_agents() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let (id, person, mine) = (&office.workspace.id, &office.person, &office.runtime_id);
	let other = client(&guild.url, "dev-service-other");
	let wanted = CreateRuntime {
		name: "Other".into(),
		principal: Some("other".into()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let theirs = person.create_runtime(&wanted, &random()).await?.runtime.id;
	let not_yet = other.archive_agent(id, &theirs, "w0").await;
	assert_eq!(code(not_yet), Some(ErrorCode::NotFound), "it is not connected");
	let connect = async |scopes| person.put_connection(id, &theirs, &PutConnection::new(scopes)).await;
	connect(vec![Scope::AgentsManage, Scope::WorkPerform]).await?;

	// The same id under another runtime is another agent, and one that moved away is no longer here.
	let there = MoveAgent { runtime_id: theirs.clone(), external_id: "w0".into() };
	person.move_agent(id, &office.agents[1].id, &there, &random()).await?;
	for external_id in ["w1", "nobody", "erased:w0"] {
		office.runtime.archive_agent(id, mine, external_id).await?;
	}
	assert_eq!(code(other.archive_agent(id, mine, "w0").await), Some(ErrorCode::NotFound));
	let states = async || {
		let agents = person.list_agents(id, &AgentQuery::default()).await?.items;
		let state = |one: &Agent| agents.iter().find(|agent| agent.id == one.id).map(|agent| agent.state);
		Outcome::Ok((agents.len(), state(&office.agents[0]), state(&office.agents[1])))
	};
	assert_eq!(states().await?, (2, Some(AgentState::Active), Some(AgentState::Active)));

	connect(vec![Scope::WorkPerform]).await?;
	assert_eq!(code(other.archive_agent(id, &theirs, "w0").await), Some(ErrorCode::Forbidden));
	connect(vec![Scope::AgentsManage]).await?;
	other.archive_agent(id, &theirs, "w0").await?;
	assert_eq!(states().await?, (2, Some(AgentState::Active), Some(AgentState::Archived)));
	guild.clean().await
}

/// The leader runs on one computer and the coordinator on another one.
#[tokio::test(flavor = "multi_thread")]
async fn an_offline_leader_or_coordinator_is_passed_over() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let chief = agent_of(&office, &client(&guild.url, "dev-service-other")).await?;
	let everyone = Party::Agent(chief.id.clone());
	appoint(&office, Some(&chief)).await?;
	let research = department(&office, 1, 2, Routing::Open).await?;
	let reviewed = async |review: ReviewPolicy| {
		let item = create(&office, |task| {
			task.department_id = Some(research.id.clone());
			(task.assignee, task.review) = (Some(to_agent(&office, 2)), review);
		})
		.await?;
		let held = take(&office, 2, &item).await?;
		submit(&office, 2, &held).await?;
		let ask = asked(&office, &item).await?.ok_or("nobody reviews")?;
		assert!(matches!(ask.body, AskBody::Review { .. }), "{ask:?}");
		Outcome::Ok((item, (ask.to, ask.escalated_from, ask.pass_reason)))
	};
	let leader = agent(&office, 1);
	let instead_of = |away: &Party| (Some(away.clone()), Some(PassReason::Disconnected));
	assert_eq!(reviewed(ReviewPolicy::Leader { role: None }).await?.1, (leader.clone(), None, None));

	guild.silent_for(id, &office.runtime_id, 200).await?;
	let (first, asked_now) = reviewed(ReviewPolicy::Leader { role: None }).await?;
	let (from, why) = instead_of(&leader);
	assert_eq!(asked_now, (everyone.clone(), from.clone(), why));
	// Whoever named this reviewer waits for it.
	let named = ReviewPolicy::Reviewer { reviewer: leader.clone() };
	assert_eq!(reviewed(named).await?.1, (leader.clone(), None, None));
	let loose = create(&office, |task| task.assignee = None).await?;
	assert_eq!(asked(&office, &loose).await?.ok_or("nobody is asked")?.to, everyone);

	// The coordinator is away too.
	guild.silent_for(id, &chief.runtime_id, 200).await?;
	let (second, asked_now) = reviewed(ReviewPolicy::Leader { role: None }).await?;
	assert_eq!(asked_now, (contact(&office), from, why));
	let loose = create(&office, |task| task.assignee = None).await?;
	let ask = asked(&office, &loose).await?.ok_or("nobody is asked")?;
	let (from, why) = instead_of(&everyone);
	assert_eq!((ask.to, ask.escalated_from, ask.pass_reason), (contact(&office), from, why));

	// Both come back, and what others were asked stays with them.
	guild.silent_for(id, &office.runtime_id, 0).await?;
	guild.silent_for(id, &chief.runtime_id, 0).await?;
	for (item, whom) in [(&first, &everyone), (&second, &contact(&office)), (&loose, &contact(&office))] {
		assert_eq!(&asked(&office, item).await?.ok_or("nobody is asked")?.to, whom);
	}
	let good = Answer::Review { verdict: Verdict::Approve, feedback: String::new() };
	let good = AnswerAsk { answer: good, usage: None };
	let ask = asked(&office, &second).await?.ok_or("nobody reviews")?;
	alice.answer_ask(id, &ask.id, &good, &random()).await?;
	assert_eq!(read(&office, &second).await?.status, Status::Completed);
	assert_eq!(reviewed(ReviewPolicy::Leader { role: None }).await?.1, (leader, None, None));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_removes_a_leader_who_is_also_the_coordinator() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, &office.agents[0]);
	let research = department(&office, 0, 1, Routing::Leader).await?;
	appoint(&office, Some(worker)).await?;
	let done = office.assign(0).await?;
	let finished = take(&office, 0, &done).await?;
	submit(&office, 0, &finished).await?;
	let delivered = read(&office, &done).await?;
	assert_eq!(delivered.status, Status::Completed);
	let active = office.assign(0).await?;
	let run = take(&office, 0, &active).await?;
	let offered = office.assign(0).await?;
	let led = create(&office, |task| task.department_id = Some(research.id.clone())).await?;
	let routed = create(&office, |_| ()).await?;
	for choice in [&led, &routed] {
		asked_of(&office, choice, &agent(&office, 0)).await?;
	}

	person.archive_agent(id, &office.runtime_id, &worker.external_id).await?;
	assert_eq!(person.get_run(id, &run.run_id).await?.state, RunState::Revoked);
	assert_eq!(person.get_workspace(id).await?.coordinator, None);
	for left in [&active, &offered, &led, &routed] {
		assert_eq!(read(&office, left).await?.assignee, None);
		asked_of(&office, left, &contact(&office)).await?;
	}
	assert_eq!(read(&office, &done).await?, delivered);
	assert_eq!(person.get_run(id, &finished.run_id).await?.result, delivered.result);
	assert_eq!(
		code(office.worker(0).claim_work_item(id, &offered.id, &claim(None), &random()).await),
		Some(ErrorCode::Forbidden)
	);
	assert_eq!(code(person.create_work_item(id, &office.task(0), &random()).await), Some(ErrorCode::InvalidRequest));
	guild.clean().await
}
