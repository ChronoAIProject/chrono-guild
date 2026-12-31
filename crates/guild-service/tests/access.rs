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
		let person = |role, name: &str| PutMember::new(name, role);
		let bob_id = office.person.put_member(&office.workspace.id, "bob", &person(Role::Admin, "Bob")).await?.id;
		office.person.put_member(&office.workspace.id, "carol", &person(Role::Member, "Carol")).await?;
		// The agents of a private runtime cannot get another owner.
		let product = CreateRuntime {
			name: "Product".into(),
			principal: Some("svc".into()),
			visibility: Some(RuntimeVisibility::Public),
			delivery: Delivery::Stream,
			external_id: None,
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
		assert_eq!(
			agent,
			self.office.person.get_agent(&self.office.workspace.id, &agent.id, &Default::default()).await?
		);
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
			leader: Leader::Agent(self.office.agents[0].id.clone()),
			members,
			roles: vec![],
			routing: Routing::Open,
			max_concurrent_runs: None,
			limits: Limits::default(),
			external_id: None,
			extensions: Default::default(),
		};
		Ok(self.office.person.create_department(&self.office.workspace.id, &wanted, &random()).await?)
	}
}

async fn register(office: &Office, owner: &str, access: AgentAccess) -> Outcome<Agent> {
	put(office, "shared", NewAgentOwner::Person(owner.into()), access, AgentState::Active).await
}

async fn put(
	office: &Office,
	name: &str,
	owner: NewAgentOwner,
	access: AgentAccess,
	state: AgentState,
) -> Outcome<Agent> {
	let wanted = PutAgent {
		name: name.into(),
		description: String::new(),
		model: None,
		owner,
		access: Some(access),
		state: Some(state),
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(9),
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	Ok(office.runtime.put_agent(&office.workspace.id, &office.runtime_id, name, &wanted).await?)
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_fails_paused_work_when_its_holder_is_lost() -> Outcome {
	for loss in ["access", "archive", "disconnect", "shelved", "scope"] {
		let guild = Guild::start(1).await?;
		let shared = Shared::open(&guild).await?;
		let office = &shared.office;
		let (id, runtime) = (&office.workspace.id, &office.runtime_id);
		let team = shared.found("Research", vec![Party::Agent(shared.agent.id.clone())]).await?;
		let task = CreateWorkItem {
			department_id: Some(team.id),
			assignee: Some(shared.itself()),
			on_failure: Some(OnFailure::End),
			..office.task(0)
		};
		let item = shared.bob.create_work_item(id, &task, &random()).await?;
		let run = shared.claim(&item).await?;
		let until = WaitFor::Authorization { reason: "Grant access".into(), url: None };
		let pause = Pause { until, continuation: Some("next step".into()), usage: None };
		assert_eq!(shared.worker.pause_run(&run, &pause, &random()).await?.status, Status::Waiting);
		match loss {
			"access" => {
				shared.change("alice", AgentAccess::Owner).await?;
			}
			"disconnect" => office.person.remove_connection(id, runtime).await?,
			"scope" => {
				let scopes = PutConnection::new(vec![Scope::AgentsManage]);
				office.person.put_connection(id, runtime, &scopes).await?;
				let resume = Resume { run_id: None, note: String::new() };
				shared.bob.resume_work_item(id, &item.id, &resume, &random()).await?;
			}
			_ => {
				if loss == "shelved" {
					let resume = Resume { run_id: None, note: String::new() };
					shared.bob.resume_work_item(id, &item.id, &resume, &random()).await?;
					shared.bob.shelve_work_item(id, &item.id, &random()).await?;
				}
				office.runtime.archive_agent(id, runtime, "shared").await?;
			}
		}
		let closed = shared.read(&item).await?;
		assert_eq!(closed.status, Status::Failed, "{loss}");
		assert!(closed.waiting_for.is_none());
		let query = AskQuery { work_item_id: Some(item.id), ..Default::default() };
		assert!(office.person.list_asks(id, &query).await?.items.is_empty());
		guild.clean().await?;
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_fails_a_revision_if_the_submitter_lost_access_during_review() -> Outcome {
	let guild = Guild::start(2).await?;
	for loss in ["access", "disconnect", "scope"] {
		let shared = Shared::open(&guild).await?;
		let office = &shared.office;
		let (id, runtime) = (&office.workspace.id, &office.runtime_id);
		let team = shared.found("Research", vec![Party::Agent(shared.agent.id.clone())]).await?;
		let task = CreateWorkItem {
			assignee: Some(team.id.into()),
			review: ReviewPolicy::Reviewer { reviewer: shared.bob_id.clone() },
			limits: Limits { max_revisions: Some(1), ..Default::default() },
			on_failure: Some(OnFailure::End),
			..office.task(0)
		};
		let item = shared.bob.create_work_item(id, &task, &random()).await?;
		let held = shared.claim(&item).await?;
		let result = Submission { summary: "Done".into(), output: None };
		let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
		shared.worker.submit_run(&held, &submit, &random()).await?;
		match loss {
			"access" => {
				shared.change("alice", AgentAccess::Owner).await?;
			}
			"disconnect" => office.person.remove_connection(id, runtime).await?,
			_ => {
				office.person.put_connection(id, runtime, &PutConnection::new(vec![Scope::AgentsManage])).await?;
			}
		}
		let query = AskQuery { work_item_id: Some(item.id.clone()), ..Default::default() };
		let review = shared.bob.list_asks(id, &query).await?.items.remove(0);
		let answer = Answer::Review { verdict: Verdict::RequestChanges, feedback: "Add the date".into() };
		shared.bob.answer_ask(id, &review.id, &AnswerAsk { answer, usage: None }, &random()).await?;
		assert_eq!(shared.read(&item).await?.status, Status::Failed, "{loss}");
		assert_eq!(shared.bob.list_asks(id, &query).await?.items.len(), 1);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn narrower_access_takes_away_what_it_no_longer_allows() -> Outcome {
	let guild = Guild::start(2).await?;
	let shared = Shared::open(&guild).await?;
	let (id, alice, bob) = (&shared.office.workspace.id, &shared.office.person, &shared.bob);
	let team = shared.found("Research", vec![shared.bob_id.clone(), Party::Agent(shared.agent.id.clone())]).await?;
	let team = Assignee::from(team.id);

	let (hers, her_run) = shared.start(alice, shared.itself()).await?;
	let (his, his_run) = shared.start(bob, shared.itself()).await?;
	let (theirs, their_run) = shared.start(bob, team.clone()).await?;
	let (paused, paused_run) = shared.start(bob, shared.itself()).await?;
	let wait = Pause { until: WaitFor::Children { or_failed: false }, continuation: None, usage: None };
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
	let ask = CreateAsk {
		to: to_agent.clone(),
		text: "Which?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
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
	assert_eq!(passed.pass_reason, Some(PassReason::NoAccess));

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
	shared.start(&shared.bob, Assignee::from(team.id.clone())).await?;
	let hers = shared.give(&shared.carol, Assignee::from(team.id.clone()), true).await?;
	assert_eq!(code(shared.claim(&hers).await), Some(ErrorCode::NotFound));
	let now = alice.get_department(id, &team.id).await?.revision;
	let archive = UpdateDepartment { state: Some(Lifecycle::Archived), ..Default::default() };
	alice.update_department(id, &team.id, now, &archive, &random()).await?;
	assert_eq!(code(shared.give(&shared.bob, shared.itself(), true).await), Some(ErrorCode::Forbidden));
	guild.clean().await
}

/// Only agents are in the department. Carol is there because one of them is hers.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_is_in_a_department_through_their_agent() -> Outcome {
	let guild = Guild::start(2).await?;
	let shared = Shared::open(&guild).await?;
	let (office, carol, itself) = (&shared.office, &shared.carol, || shared.itself());
	let (id, alice) = (&office.workspace.id, &office.person);
	let hers =
		async |state| put(office, "helper", NewAgentOwner::Person("carol".into()), AgentAccess::Owner, state).await;
	let helper = hers(AgentState::Active).await?;
	let [one, other] = [&shared.agent.id, &helper.id].map(|id| Party::Agent(id.clone()));
	let team = shared.found("Research", vec![one.clone(), other.clone()]).await?;
	let through = || Assignee::from(team.id.clone());
	let refused = async |to| code(shared.give(carol, to, true).await) == Some(ErrorCode::Forbidden);

	// What she started before goes on when the agent opens itself to its department alone.
	let (_, before) = shared.start(carol, itself()).await?;
	shared.change("alice", AgentAccess::Department).await?;
	assert!(shared.goes_on(&before).await);
	let (_, given) = shared.start(carol, itself()).await?;
	let (_, offered) = shared.start(carol, through()).await?;
	assert_eq!(code(shared.give(&shared.bob, itself(), true).await), Some(ErrorCode::Forbidden), "Bob is not in it");
	// As the originator, for the runtime that gives the work to its own agent.
	let for_her = CreateWorkItem {
		assignee: Some(itself()),
		originator_subject: Some("carol".into()),
		start: false,
		..office.task(0)
	};
	let product = office.runtime.as_runtime(&office.runtime_id);
	product.create_work_item(id, &for_her, &random()).await?;
	// Her own agent may ask, and she may ask the agent as the coordinator.
	let hers_to_do = CreateWorkItem { assignee: Some(Assignee::Agent(helper.id.clone())), ..office.task(0) };
	let item = carol.create_work_item(id, &hers_to_do, &random()).await?;
	let helping = office.runtime.as_agent(&helper.id);
	let held = Held::from(&helping.claim_work_item(id, &item.id, &claim(None), &random()).await?);
	let question = |text: &str| CreateAsk {
		to: one.clone(),
		text: text.into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = helping.during(&held).create_ask(id, &item.id, &question("Where is it?"), &random()).await?;
	assert_eq!(ask.to, one);
	let now = alice.get_workspace(id).await?.revision;
	let coordinator = Some(Some(shared.agent.id.clone()));
	let appoint = UpdateWorkspace { coordinator, coordinator_reads_all: true, ..Default::default() };
	alice.update_workspace(id, now, &appoint, &random()).await?;
	let ask = carol
		.ask_coordinator(
			id,
			&AskCoordinator { text: "How is it going?".into(), extensions: Default::default() },
			&random(),
		)
		.await?;
	assert_eq!(ask.to, one, "the coordinator hears her");

	// A pause changes nothing. The archive does, until the agent is back.
	hers(AgentState::Paused).await?;
	shared.give(carol, itself(), false).await?;
	hers(AgentState::Archived).await?;
	assert!(refused(itself()).await);
	let waits = shared.give(carol, through(), true).await?;
	assert_eq!(code(shared.claim(&waits).await), Some(ErrorCode::NotClaimable));
	hers(AgentState::Active).await?;
	shared.claim(&waits).await?;
	// It leaves the department, and then it changes hands.
	let now = alice.get_department(id, &team.id).await?.revision;
	let members = |members| UpdateDepartment { members: Some(members), ..Default::default() };
	let now = alice.update_department(id, &team.id, now, &members(vec![one.clone()]), &random()).await?.revision;
	assert!(refused(itself()).await);
	let both = members(vec![one.clone(), other]);
	alice.update_department(id, &team.id, now, &both, &random()).await?;
	shared.give(carol, itself(), false).await?;
	put(office, "helper", NewAgentOwner::Person("bob".into()), AgentAccess::Owner, AgentState::Active).await?;
	assert!(refused(itself()).await);
	shared.give(&shared.bob, itself(), false).await?;
	for run in [&before, &given, &offered] {
		assert!(shared.goes_on(run).await, "what she started before goes on");
	}
	guild.clean().await
}

/// Guild says beforehand which agents may be started, and decides the same way.
#[tokio::test(flavor = "multi_thread")]
async fn who_may_be_started_is_told_as_it_is_decided() -> Outcome {
	let guild = Guild::start(2).await?;
	let shared = Shared::open(&guild).await?;
	let (office, alice) = (&shared.office, &shared.office.person);
	let id = &office.workspace.id;
	let dave = PutMember::new("Dave", Role::Member);
	let dave_id = Party::Member(alice.put_member(id, "dave", &dave).await?.id);
	let eve = PutMember::new("Eve", Role::Viewer);
	alice.put_member(id, "eve", &eve).await?;
	let mut inside = vec![dave_id];
	for (n, owner) in ["alice", "bob", "carol", ""].into_iter().enumerate() {
		let whose = || if owner.is_empty() { NewAgentOwner::Workspace } else { NewAgentOwner::Person(owner.into()) };
		for access in [AgentAccess::Owner, AgentAccess::Department, AgentAccess::Workspace] {
			for state in [AgentState::Active, AgentState::Paused, AgentState::Archived] {
				let name = format!("{owner} {access:?} {state:?}");
				put(office, &name, whose(), access, AgentState::Active).await?;
				let agent = put(office, &name, whose(), access, state).await?;
				// Carol and the workspace have theirs outside.
				if n < 2 && state != AgentState::Archived {
					inside.push(Party::Agent(agent.id));
				}
			}
		}
	}
	shared.found("Research", inside).await?;
	let agents = alice.list_agents(id, &all()).await?.items;
	assert!(agents.iter().all(|agent| agent.may_start.is_none()), "nobody asked");
	let named = |name: &str| agents.iter().find(|agent| agent.name == name).unwrap();
	let acting = |name: &str| office.runtime.as_agent(&named(name).id);
	let person = |name: &str| client(&guild.url, &format!("dev-person-{name}"));
	let product = || office.runtime.as_runtime(&office.runtime_id);
	let mut seen = std::collections::BTreeSet::new();

	let callers = [
		("alice", alice.clone(), None),
		("bob", person("bob"), None),
		("carol", person("carol"), None),
		("dave", person("dave"), None),
		("eve", person("eve"), None),
		("an agent of carol", acting("carol Owner Active"), None),
		("an agent of the workspace for carol", acting(" Owner Active"), Some("carol")),
		("an agent of the workspace for bob", acting(" Owner Active"), Some("bob")),
		("the runtime for alice", product(), Some("alice")),
		("the runtime for dave", product(), Some("dave")),
	];
	for (who, caller, originator) in callers {
		let originator_subject = originator.map(str::to_owned);
		let one = AgentQuery {
			may_start_for: Some(StartFor::New),
			originator_subject: originator_subject.clone(),
			..Default::default()
		};
		let told = caller.list_agents(id, &AgentQuery { limit: all().limit, ..one.clone() }).await?.items;
		assert_eq!(told.len(), agents.len());
		let decisions = told.iter().map(async |agent| {
			let task = CreateWorkItem {
				assignee: Some(Assignee::Agent(agent.id.clone())),
				originator_subject: originator_subject.clone(),
				start: false,
				..office.task(0)
			};
			let alone = caller.get_agent(id, &agent.id, &one).await?;
			Outcome::Ok((agent, alone, caller.create_work_item(id, &task, &random()).await))
		});
		for (agent, alone, decided) in few_at_a_time(decisions).await? {
			assert_eq!(alone, *agent, "asked about it alone, {who} hears something else");
			agrees(who, agent, decided.map(drop), &mut seen);
		}
	}

	// Work that exists has its own originator and reviewer.
	let reviewer = Party::Agent(named("bob Workspace Active").id.clone());
	let review = ReviewPolicy::Reviewer { reviewer };
	let task = CreateWorkItem { assignee: None, start: false, review, ..office.task(0) };
	let item = person("carol").create_work_item(id, &task, &random()).await?;
	for (who, caller) in [("alice", alice.clone()), ("bob", person("bob")), ("carol", person("carol"))] {
		let told = AgentQuery { may_start_for: Some(StartFor::WorkItem(item.id.clone())), ..all() };
		let list = caller.list_agents(id, &told).await?.items;
		let team = caller.get_team(id, &told).await?.agents;
		for agent in &team {
			let same = list.iter().find(|one| one.id == agent.id).unwrap();
			assert_eq!(agent.may_start, same.may_start, "the team and the list differ about {}", agent.name);
		}
		assert_eq!(team.len(), list.iter().filter(|agent| agent.state != AgentState::Archived).count());
		let one = AgentQuery { limit: None, ..told };
		for agent in &list {
			assert_eq!(caller.get_agent(id, &agent.id, &one).await?, *agent);
		}
		for agent in list {
			let assign = Assign { assignee: Some(Assignee::Agent(agent.id.clone())), note: String::new() };
			let decided = caller.assign_work_item(id, &item.id, &assign, &random()).await;
			agrees(who, &agent, decided.map(drop), &mut seen);
		}
	}
	// Each reason was met, and so was an agent that may start.
	assert_eq!(seen.len(), 6, "{seen:?}");

	let (one, unknown) = (AgentQuery { limit: None, ..all() }, "agt_01j00000000000000000000000".to_owned().try_into()?);
	let new = AgentQuery { may_start_for: Some(StartFor::New), ..one.clone() };
	for query in [&one, &new] {
		assert_eq!(code(alice.get_agent(id, &unknown, query).await), Some(ErrorCode::NotFound));
	}
	for paged in [AgentQuery { limit: Some(1), ..new.clone() }, AgentQuery { cursor: Some("x".into()), ..new }] {
		assert_eq!(code(alice.get_agent(id, &agents[0].id, &paged).await), Some(ErrorCode::InvalidRequest));
	}
	let odd = AgentQuery { originator_subject: Some("carol".into()), ..one };
	assert_eq!(code(alice.get_agent(id, &agents[0].id, &odd).await), Some(ErrorCode::InvalidRequest));
	let odd = AgentQuery { limit: all().limit, ..odd };
	assert_eq!(code(alice.list_agents(id, &odd).await), Some(ErrorCode::InvalidRequest));
	let odd = AgentQuery { may_start_for: Some(StartFor::New), ..odd };
	assert_eq!(code(alice.list_agents(id, &odd).await), Some(ErrorCode::InvalidRequest));
	let nowhere = StartFor::WorkItem("wrk_01j00000000000000000000000".to_owned().try_into()?);
	let odd = AgentQuery { may_start_for: Some(nowhere), ..all() };
	assert_eq!(code(alice.list_agents(id, &odd).await), Some(ErrorCode::InvalidRequest));

	let told = AgentQuery { may_start_for: Some(StartFor::New), ..all() };
	let says = |agent: &Agent, what| agent.may_start.as_ref().unwrap().obstacles.contains(&what);
	// Without the connection, the agents of this runtime cannot begin.
	alice.remove_connection(id, &office.runtime_id).await?;
	let away = alice.list_agents(id, &told).await?.items;
	let alone = |agent: &Agent| says(agent, StartObstacle::Disconnected) == (agent.runtime_id == office.runtime_id);
	assert!(away.iter().all(alone), "{away:?}");
	let now = alice.get_workspace(id).await?.revision;
	let archive = UpdateWorkspace { state: Some(Lifecycle::Archived), ..Default::default() };
	alice.update_workspace(id, now, &archive, &random()).await?;
	let over = alice.list_agents(id, &told).await?.items;
	assert!(over.iter().all(|agent| says(agent, StartObstacle::Workspace)), "{over:?}");
	let last = Assignee::Agent(office.agents[0].id.clone());
	assert_eq!(code(shared.give(alice, last, false).await), Some(ErrorCode::InvalidState));
	guild.clean().await
}

type HeardOf = (Vec<StartObstacle>, Option<Timestamp>);

/// What the list says about the only agent.
async fn listed(office: &Office) -> Outcome<HeardOf> {
	let told = AgentQuery { may_start_for: Some(StartFor::New), ..all() };
	let agent = office.person.list_agents(&office.workspace.id, &told).await?.items.swap_remove(0);
	Ok((agent.may_start.ok_or("it does not say")?.obstacles, agent.last_seen_at))
}

/// The same, after a look at whether the team says it too.
async fn heard_of(office: &Office) -> Outcome<HeardOf> {
	let told = AgentQuery { may_start_for: Some(StartFor::New), ..all() };
	let agent = office.person.get_team(&office.workspace.id, &told).await?.agents.swap_remove(0);
	let may = agent.may_start.ok_or("it does not say")?;
	assert!(may.allowed && agent.connected, "{may:?}");
	let listed = listed(office).await?;
	assert_eq!((&may.obstacles, agent.last_seen_at), (&listed.0, listed.1));
	Ok(listed)
}

fn before(seconds: i64) -> jiff::Timestamp {
	jiff::Timestamp::now() - jiff::SignedDuration::from_secs(seconds)
}

const OFFLINE: [StartObstacle; 1] = [StartObstacle::Offline];

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_is_offline_when_nobody_opens_the_stream_of_its_runtime() -> Outcome {
	let guild = Guild::start(2).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	let key = format!("{}/{}", office.workspace.id, office.runtime_id);
	let set = async |field: &str, seconds| {
		guild.edit("connections", &key, |doc| doc["connection"][field] = before(seconds).to_string().into()).await
	};
	assert_eq!(heard_of(&office).await?, (vec![], None), "it has just been connected");
	set("created_at", 150).await?;
	assert_eq!(heard_of(&office).await?.0, []);
	set("created_at", 200).await?;
	assert_eq!(heard_of(&office).await?, (OFFLINE.to_vec(), None));
	let item = office.assign(0).await?;
	assert_eq!(item.status, Status::Queued, "the work waits");

	let stream = office.runtime.stream_runtime_events(&office.runtime_id).await?;
	let back = async || Ok(Some(listed(&office).await?).filter(|(obstacles, _)| obstacles.is_empty()));
	until("the runtime is back", 10, back).await?;
	let (_, seen) = heard_of(&office).await?;
	assert!(seen.is_some_and(|at| at.0 > before(20)), "{seen:?}");

	// Connected again while its stream is open, it is not offline because of what was before.
	set("last_seen_at", 400).await?;
	assert_eq!(heard_of(&office).await?.0, OFFLINE);
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	office.person.put_connection(&office.workspace.id, &office.runtime_id, &scopes).await?;
	until("the open stream is noticed", 10, back).await?;
	drop(stream);

	// A stream that has just closed may only be on its way to another replica.
	set("last_seen_at", 150).await?;
	assert_eq!(heard_of(&office).await?.0, []);
	set("last_seen_at", 200).await?;
	assert_eq!(heard_of(&office).await?.0, OFFLINE);
	// Nobody could be heard during an outage, and after it they need time to come back.
	let outage = async |ended: i64| {
		let latest = serde_json::json!({ "id": "test", "from_ms": 1, "to_ms": before(ended).as_millisecond() });
		guild.edit("outages", "all", |doc| doc["outages"]["latest"] = latest).await
	};
	outage(150).await?;
	assert_eq!(heard_of(&office).await?.0, []);
	outage(200).await?;
	assert_eq!(heard_of(&office).await?.0, OFFLINE);

	// A key that nothing comes with changes nothing. An older version, which could run until a replica started, noted
	// no such calls.
	let agent = format!("{}/{}", office.workspace.id, office.agents[0].id);
	let started =
		async |seconds| guild.edit("key_uses", "everyone", |doc| doc["at"] = before(seconds).to_string().into()).await;
	let keys = async |ids: &[&str]| guild.edit("agents", &agent, |doc| doc["agent"]["key_ids"] = ids.into()).await;
	keys(&["key"]).await?;
	started(150).await?;
	assert_eq!(heard_of(&office).await?.0, []);
	started(200).await?;
	assert_eq!(heard_of(&office).await?.0, OFFLINE);
	keys(&[]).await?;
	started(0).await?;
	assert_eq!(heard_of(&office).await?.0, OFFLINE);

	office.person.remove_connection(&office.workspace.id, &office.runtime_id).await?;
	assert_eq!(listed(&office).await?, (vec![StartObstacle::Archived, StartObstacle::Disconnected], None));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_is_offline_when_pushes_to_its_runtime_keep_failing() -> Outcome {
	let guild = Guild::start(2).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 9).await?;
	let (id, runtime) = (&office.workspace.id, &office.runtime_id);
	let key = format!("{id}/{runtime}");
	let quiet = async || {
		let connection = office.person.list_connections(id, &PageQuery::default()).await?.items.swap_remove(0);
		let newest = office.person.get_team(id, &all()).await?.as_of;
		Ok((connection.acknowledged == newest).then_some(connection.delivery_state))
	};
	assert_eq!(until("all is delivered", 15, quiet).await?, DeliveryState::Healthy);
	// Nothing was sent to it since yesterday.
	let yesterday = before(86_400);
	guild.edit("connections", &key, |doc| doc["connection"]["last_seen_at"] = yesterday.to_string().into()).await?;
	assert_eq!(heard_of(&office).await?, (vec![], Some(Timestamp(yesterday))));

	receiver.accepts.store(false, std::sync::atomic::Ordering::Relaxed);
	office.assign(0).await?;
	let state = async || {
		Outcome::Ok(
			office.person.list_connections(id, &PageQuery::default()).await?.items.swap_remove(0).delivery_state,
		)
	};
	let fails = async |wanted| until("it fails", 30, async || Ok((state().await? == wanted).then_some(()))).await;
	fails(DeliveryState::Retrying).await?;
	assert_eq!(heard_of(&office).await?.0, []);
	let since = async |ms: i64| guild.edit("connections", &key, |doc| doc["failing_since_ms"] = ms.into()).await;
	since(before(150).as_millisecond()).await?;
	assert_eq!(heard_of(&office).await?.0, []);
	since(before(200).as_millisecond()).await?;
	assert_eq!(heard_of(&office).await?.0, OFFLINE);
	since(1).await?;
	fails(DeliveryState::Suspended).await?;
	assert_eq!(heard_of(&office).await?.0, OFFLINE);

	receiver.accepts.store(true, std::sync::atomic::Ordering::Relaxed);
	office.person.resume_connection(id, runtime, &random()).await?;
	assert_eq!(until("all is delivered", 15, quiet).await?, DeliveryState::Healthy);
	let (obstacles, seen) = heard_of(&office).await?;
	assert!(obstacles.is_empty() && seen.is_some_and(|at| at.0 > before(60)), "{obstacles:?} {seen:?}");
	guild.clean().await
}

fn all() -> AgentQuery {
	AgentQuery { limit: Some(200), ..Default::default() }
}

fn agrees(who: &str, agent: &Agent, decided: Result<(), Error>, seen: &mut std::collections::BTreeSet<String>) {
	let told = agent.may_start.as_ref().unwrap();
	// Which refusal comes first is open if there are several.
	let refusals: Vec<_> = told
		.obstacles
		.iter()
		.filter(|obstacle| obstacle.refuses())
		.map(|obstacle| match obstacle {
			StartObstacle::Archived => ErrorCode::InvalidRequest,
			StartObstacle::Reviewer => ErrorCode::NotIndependent,
			_ => ErrorCode::Forbidden,
		})
		.collect();
	let agree = match decided.as_ref().err().and_then(Error::code) {
		Some(code) => refusals.contains(&code),
		None => decided.is_ok() && refusals.is_empty(),
	};
	assert!(agree, "{who} and {}: {told:?}, and then {decided:?}", agent.name);
	assert_eq!(told.allowed, decided.is_ok());
	seen.extend(told.obstacles.iter().map(|obstacle| format!("{obstacle:?}")));
	if told.obstacles.is_empty() {
		seen.insert("nothing".into());
	}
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
	let role = async |role| person.put_member(id, "bob", &PutMember::new("Bob", role)).await;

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
