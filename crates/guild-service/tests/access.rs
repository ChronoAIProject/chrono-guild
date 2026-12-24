//! What happens to work when an agent's `access` or owner changes.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*, common::*, error::ErrorCode, event::EventBody, lifecycle::*, operation::EventQuery, org::*, runtime::*,
		work::*,
	},
};
use support::*;

struct Shared {
	office: Office,
	bob: Client,
	carol: Client,
	bob_id: Party,
	agent: Agent,
	worker: Client,
}

impl Shared {
	/// Alice's agent, open to the whole workspace, with Bob and Carol beside her.
	async fn open(guild: &Guild) -> Outcome<Self> {
		let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let mut office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
		let person = |role, name: &str| PutMember { role, display_name: name.into() };
		let bob_id = office.person.put_member(&office.workspace.id, "bob", &person(Role::Admin, "Bob")).await?.id;
		office.person.put_member(&office.workspace.id, "carol", &person(Role::Member, "Carol")).await?;
		// The agents of a private runtime cannot get another owner.
		let product = CreateRuntime {
			name: "Product".into(),
			principal: Some("svc".into()),
			visibility: Some(RuntimeVisibility::Public),
			delivery: Delivery::Stream,
		};
		office.runtime_id = office.person.create_runtime(&product, &random()).await?.runtime.id;
		let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
		office.person.put_connection(&office.workspace.id, &office.runtime_id, &scopes).await?;
		let agent = register(&office, "alice", AgentAccess::Workspace).await?;
		let worker = office.runtime.as_agent(&agent.id);
		let [bob, carol] = ["bob", "carol"].map(|name| client(&guild.url, &format!("dev-person-{name}")));
		Ok(Self { office, bob, carol, bob_id: Party::Member(bob_id), agent, worker })
	}

	async fn change(&self, owner: &str, access: AgentAccess) -> Outcome<Agent> {
		let agent = register(&self.office, owner, access).await?;
		assert_eq!(agent.id, self.agent.id);
		assert_eq!(agent, self.office.person.get_agent(&self.office.workspace.id, &agent.id).await?);
		Ok(agent)
	}

	async fn give(&self, by: &Client, to: Assignee, start: bool) -> Result<WorkItem, Error> {
		let task = CreateWorkItem { assignee: Some(to), start, ..self.office.task(0) };
		by.create_work_item(&self.office.workspace.id, &task, &random()).await
	}

	fn itself(&self) -> Assignee {
		Assignee::Agent(self.agent.id.clone())
	}

	async fn claim(&self, item: &WorkItem) -> Result<Held, Error> {
		let id = &self.office.workspace.id;
		self.worker.claim_work_item(id, &item.id, &claim(None), &random()).await.map(|briefing| Held::from(&briefing))
	}

	async fn start(&self, by: &Client, to: Assignee) -> Outcome<(WorkItem, Held)> {
		let item = self.give(by, to, true).await?;
		let held = self.claim(&item).await?;
		Ok((item, held))
	}

	async fn goes_on(&self, run: &Held) -> bool {
		self.worker.heartbeat_run(run, &Heartbeat::default()).await.is_ok()
	}

	async fn read(&self, item: &WorkItem) -> Outcome<WorkItem> {
		Ok(self.office.person.get_work_item(&self.office.workspace.id, item.id.as_str()).await?)
	}

	async fn stopped(&self, item: &WorkItem) -> Outcome<StopReason> {
		let item = self.read(item).await?;
		let Some(WaitFor::Decision { ask_id }) = &item.waiting_for else { return Err(format!("{item:?}").into()) };
		match self.office.person.get_ask(&self.office.workspace.id, ask_id).await?.body {
			AskBody::Decision { reason, .. } => Ok(reason),
			other => Err(format!("{other:?}").into()),
		}
	}

	async fn found(&self, name: &str, members: Vec<Party>) -> Outcome<Department> {
		let wanted = CreateDepartment {
			name: name.into(),
			description: String::new(),
			instructions: String::new(),
			leader: Party::Agent(self.office.agents[0].id.clone()),
			members,
			routing: Routing::Open,
			max_concurrent_runs: None,
			limits: Limits::default(),
			extensions: Default::default(),
		};
		Ok(self.office.person.create_department(&self.office.workspace.id, &wanted, &random()).await?)
	}
}

async fn register(office: &Office, owner: &str, access: AgentAccess) -> Outcome<Agent> {
	let wanted = PutAgent {
		name: "shared".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person(owner.into()),
		access: Some(access),
		state: None,
		max_concurrent_runs: Some(9),
		capabilities: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	Ok(office.runtime.put_agent(&office.workspace.id, &office.runtime_id, "shared", &wanted).await?)
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

#[tokio::test(flavor = "multi_thread")]
async fn narrower_access_takes_away_what_it_no_longer_allows() -> Outcome {
	let guild = Guild::start(2).await?;
	let shared = Shared::open(&guild).await?;
	let (id, alice, bob) = (&shared.office.workspace.id, &shared.office.person, &shared.bob);
	let team = shared.found("Research", vec![shared.bob_id.clone(), Party::Agent(shared.agent.id.clone())]).await?;
	let team = Assignee::Department(team.id);

	let (hers, her_run) = shared.start(alice, shared.itself()).await?;
	let (his, his_run) = shared.start(bob, shared.itself()).await?;
	let (theirs, their_run) = shared.start(bob, team.clone()).await?;
	let (paused, paused_run) = shared.start(bob, shared.itself()).await?;
	let wait = Pause { until: WaitFor::Children, continuation: None, usage: None };
	let part = CreateWorkItem { parent_id: Some(paused.id.clone()), assignee: None, ..shared.office.task(0) };
	let part = shared.worker.during(&paused_run).create_work_item(id, &part, &random()).await?;
	shared.worker.pause_run(&paused_run, &wait, &random()).await?;
	// Bob gave this one on, so Alice's own work counts as his too.
	let moved = shared.give(alice, shared.itself(), true).await?;
	let to = Assign { assignee: Some(shared.itself()), note: String::new() };
	bob.assign_work_item(id, &moved.id, &to, &random()).await?;
	let moved_run = shared.claim(&moved).await?;
	let queued = shared.give(bob, shared.itself(), true).await?;
	let shelved = shared.give(bob, shared.itself(), false).await?;
	let to_agent = Party::Agent(shared.agent.id.clone());
	let ask = CreateAsk { to: to_agent.clone(), text: "Which?".into(), choices: vec![], escalate_after_seconds: None };
	let from_her = alice.create_ask(id, &hers.id, &ask, &random()).await?;
	let from_him = bob.create_ask(id, &hers.id, &ask, &random()).await?;

	// Wider or equal access ends nothing.
	assert_eq!(shared.change("alice", AgentAccess::Workspace).await?.active_runs, 4);
	let agent = shared.change("alice", AgentAccess::Owner).await?;
	assert_eq!(agent.active_runs, 1);

	assert!(shared.goes_on(&her_run).await);
	for run in [&his_run, &their_run, &moved_run] {
		let refused = shared.worker.heartbeat_run(run, &Heartbeat::default()).await;
		assert_eq!(code(refused), Some(ErrorCode::StaleFence));
		assert_eq!(alice.get_run(id, &run.run_id).await?.state, RunState::Revoked);
	}
	for item in [&his, &moved, &queued] {
		assert_eq!(shared.stopped(item).await?, StopReason::AssigneeGone);
		assert_eq!(code(shared.claim(item).await), Some(ErrorCode::NotClaimable));
	}
	// Someone else in the department can take it.
	let back = shared.read(&theirs).await?;
	assert_eq!((back.status, back.assignee, back.run_id), (Status::Queued, Some(team), None));
	until("an offer to Bob", 20, async || {
		let query = EventQuery { limit: Some(200), ..Default::default() };
		let last = alice.list_events(id, &query).await?.items.into_iter().rev().find_map(|event| match event.body {
			EventBody::WorkItemOffered(offer) if offer.work_item.id == theirs.id => Some(offer.candidates),
			_ => None,
		});
		Ok((last == Some(vec![shared.bob_id.clone()])).then_some(()))
	})
	.await?;
	// Work that rests does not come back to the agent later.
	bob.close_work_item(id, &part.id, &Close { outcome: CloseAs::Canceled, reason: String::new() }, &random()).await?;
	assert_eq!(shared.stopped(&paused).await?, StopReason::AssigneeGone);
	assert_ne!(shared.read(&shelved).await?.run_id, shared.read(&hers).await?.run_id);
	assert_eq!(shared.read(&shelved).await?.status, Status::Backlog);

	// A question is a way to start the agent too.
	assert_eq!(alice.get_ask(id, &from_her.id).await?.to, to_agent);
	let passed = alice.get_ask(id, &from_him.id).await?;
	assert_eq!((passed.escalated_from, passed.state), (Some(to_agent), AskState::Open));

	// The runtime hears why it must stop.
	let query = EventQuery { limit: Some(200), ..Default::default() };
	let told = shared.worker.list_events(id, &query).await?.items.into_iter().any(|event| match event.body {
		EventBody::WorkItemMoved(moved) => {
			moved.cause == Cause::Restart && moved.run.is_some_and(|run| run.id == his_run.run_id)
		}
		_ => false,
	});
	assert!(told);
	assert_eq!(code(shared.give(bob, shared.itself(), true).await), Some(ErrorCode::Forbidden));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn access_for_a_department_is_for_the_people_in_it() -> Outcome {
	let guild = Guild::start(2).await?;
	let shared = Shared::open(&guild).await?;
	let (id, alice) = (&shared.office.workspace.id, &shared.office.person);
	let team = shared.found("Research", vec![shared.bob_id.clone(), Party::Agent(shared.agent.id.clone())]).await?;
	let (_, his_run) = shared.start(&shared.bob, shared.itself()).await?;
	let (_, her_run) = shared.start(&shared.carol, shared.itself()).await?;
	assert_eq!(shared.change("alice", AgentAccess::Department).await?.active_runs, 1);
	assert!(shared.goes_on(&his_run).await);
	assert!(!shared.goes_on(&her_run).await);

	assert_eq!(code(shared.give(&shared.carol, shared.itself(), true).await), Some(ErrorCode::Forbidden));
	let (_, run) = shared.start(alice, shared.itself()).await?;
	assert!(shared.goes_on(&run).await);
	// The runtime may give work to its own agent, but not for someone who may not.
	let product = shared.office.runtime.as_runtime(&shared.office.runtime_id);
	for (person, refusal) in [("bob", None), ("carol", Some(ErrorCode::Forbidden))] {
		let task = CreateWorkItem {
			assignee: Some(shared.itself()),
			originator_subject: Some(person.into()),
			start: false,
			..shared.office.task(0)
		};
		let given = product.create_work_item(id, &task, &random()).await;
		assert_eq!(given.err().and_then(|error| error.code()), refusal, "for {person}");
	}
	// The people of the department can start it through the department, and others cannot.
	shared.start(&shared.bob, Assignee::Department(team.id.clone())).await?;
	let hers = shared.give(&shared.carol, Assignee::Department(team.id.clone()), true).await?;
	assert_eq!(code(shared.claim(&hers).await), Some(ErrorCode::NotFound));
	let now = alice.get_department(id, &team.id).await?.revision;
	let archive = UpdateDepartment { state: Some(Lifecycle::Archived), ..Default::default() };
	alice.update_department(id, &team.id, now, &archive, &random()).await?;
	assert_eq!(code(shared.give(&shared.bob, shared.itself(), true).await), Some(ErrorCode::Forbidden));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_owner_does_not_go_on_with_work_of_the_last_one() -> Outcome {
	let guild = Guild::start(1).await?;
	let shared = Shared::open(&guild).await?;
	let alice = &shared.office.person;
	let (_, his_run) = shared.start(&shared.bob, shared.itself()).await?;
	let (_, her_run) = shared.start(alice, shared.itself()).await?;
	shared.change("bob", AgentAccess::Workspace).await?;
	assert!(shared.goes_on(&her_run).await);
	shared.change("bob", AgentAccess::Owner).await?;
	assert!(!shared.goes_on(&her_run).await);
	assert!(shared.goes_on(&his_run).await);
	shared.change("alice", AgentAccess::Owner).await?;
	assert!(!shared.goes_on(&his_run).await);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeat_needs_the_access_that_the_request_needed() -> Outcome {
	let guild = Guild::start(1).await?;
	let shared = Shared::open(&guild).await?;
	let (office, bob) = (&shared.office, &shared.bob);
	let (id, person) = (&office.workspace.id, &office.person);
	let role = async |role| person.put_member(id, "bob", &PutMember { role, display_name: "Bob".into() }).await;

	let department: CreateDepartment = serde_json::from_value(
		serde_json::json!({ "name": "Desk", "routing": "open", "leader": Party::Agent(shared.agent.id.clone()) }),
	)?;
	let task = CreateWorkItem { assignee: Some(shared.itself()), ..office.task(0) };
	let keys = [random(), random(), random(), random()];
	let made = bob.create_department(id, &department, &keys[0]).await?;
	let item = bob.create_work_item(id, &task, &keys[1]).await?;
	let refused = bob.create_work_item(id, &task, &keys[0]).await;
	assert_eq!(code(refused), Some(ErrorCode::IdempotencyConflict));
	assert_eq!(bob.create_department(id, &department, &keys[0]).await?, made);

	role(Role::Member).await?;
	assert_eq!(code(bob.create_department(id, &department, &keys[0]).await), Some(ErrorCode::Forbidden));
	assert_eq!(bob.create_work_item(id, &task, &keys[1]).await?.id, item.id);
	person.remove_member(id, "bob").await?;
	assert_eq!(code(bob.create_work_item(id, &task, &keys[1]).await), Some(ErrorCode::NotFound));
	role(Role::Admin).await?;
	assert_eq!(bob.create_department(id, &department, &keys[0]).await?, made, "the first answer is still there");

	// The same for the agents of a runtime, and for the runtime's own calls.
	let (worker, runtime) = (&shared.worker, &office.runtime_id);
	let own = worker.create_work_item(id, &task, &keys[2]).await?;
	let sent = person.get_runtime(runtime).await?;
	let from = SeekConnection { acknowledged: guild_client::contract::common::Sequence::default() };
	let moved = office.runtime.seek_connection(id, runtime, &from, &keys[3]).await?;
	assert_eq!(office.runtime.seek_connection(id, runtime, &from, &keys[3]).await?, moved);
	let connect = async |scopes| person.put_connection(id, &sent.id, &PutConnection::new(scopes)).await;
	connect(vec![Scope::AgentsManage]).await?;
	assert_eq!(code(worker.create_work_item(id, &task, &keys[2]).await), Some(ErrorCode::Forbidden));
	connect(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]).await?;
	assert_eq!(worker.create_work_item(id, &task, &keys[2]).await?.id, own.id);
	person.remove_connection(id, runtime).await?;
	assert_eq!(code(worker.create_work_item(id, &task, &keys[2]).await), Some(ErrorCode::NotFound));
	assert_eq!(code(office.runtime.seek_connection(id, runtime, &from, &keys[3]).await), Some(ErrorCode::NotFound));
	guild.clean().await
}
