//! How many agents, members, departments, projects and queued work items a workspace has room for.

mod support;

use futures_util::future::join_all;
use guild_client::{
	Client, Error, Held,
	contract::{ask::StopReason, common::*, ids::*, lifecycle::Status, org::*, runtime::*, work::*},
};
use mongodb::bson::{Document, doc};
use support::*;

const ALL: [&str; 4] = ["agents", "members", "departments", "projects"];

fn limits(most: u32) -> Vec<(&'static str, String)> {
	let names = [
		"GUILD_MAX_AGENTS_PER_WORKSPACE",
		"GUILD_MAX_MEMBERS_PER_WORKSPACE",
		"GUILD_MAX_DEPARTMENTS_PER_WORKSPACE",
		"GUILD_MAX_PROJECTS_PER_WORKSPACE",
	];
	names.map(|name| (name, most.to_string())).into()
}

/// The caller goes to one replica, or to both in turn.
struct Place {
	person: Client,
	runtime: Client,
	id: WorkspaceId,
	runtime_id: RuntimeId,
	leader: Leader,
}

impl Place {
	fn at(url: &str, office: &Office) -> Self {
		Self {
			person: client(url, "dev-person-alice"),
			runtime: client(url, "dev-service-svc"),
			id: office.workspace.id.clone(),
			runtime_id: office.runtime_id.clone(),
			leader: Leader::Agent(office.agents[0].id.clone()),
		}
	}

	async fn agent(&self, name: &str, state: AgentState) -> Result<Agent, Error> {
		let wanted = PutAgent {
			name: name.into(),
			description: String::new(),
			model: None,
			owner: NewAgentOwner::Person("alice".into()),
			access: None,
			state: Some(state),
			takes_work: None,
			scopes: None,
			max_concurrent_runs: None,
			capabilities: vec![],
			supports: vec![],
			skills: vec![],
			resources: vec![],
			extensions: Default::default(),
		};
		self.runtime.put_agent(&self.id, &self.runtime_id, name, &wanted).await
	}

	async fn member(&self, subject: &str) -> Result<Member, Error> {
		let wanted = PutMember::new(subject, Role::Member);
		self.person.put_member(&self.id, subject, &wanted).await
	}

	async fn department(&self, name: &str) -> Result<Department, Error> {
		let wanted = CreateDepartment {
			name: name.into(),
			description: String::new(),
			instructions: String::new(),
			leader: self.leader.clone(),
			members: vec![],
			roles: vec![],
			routing: Routing::Open,
			max_concurrent_runs: None,
			limits: Limits::default(),
			external_id: None,
			extensions: Default::default(),
		};
		self.person.create_department(&self.id, &wanted, &random()).await
	}

	async fn project(&self, name: &str) -> Result<Project, Error> {
		let wanted = CreateProject {
			name: name.into(),
			description: String::new(),
			lead: None,
			resources: vec![],
			extensions: Default::default(),
		};
		self.person.create_project(&self.id, &wanted, &random()).await
	}

	async fn set_department(&self, old: &Department, state: Lifecycle) -> Result<Department, Error> {
		let wanted = UpdateDepartment { state: Some(state), ..Default::default() };
		self.person.update_department(&self.id, &old.id, old.revision, &wanted, &random()).await
	}

	async fn set_project(&self, old: &Project, state: Lifecycle) -> Result<Project, Error> {
		let wanted = UpdateProject { state: Some(state), ..Default::default() };
		self.person.update_project(&self.id, &old.id, old.revision, &wanted, &random()).await
	}
}

/// Of these, all that there was room for were stored, and the rest was refused because of the limit.
#[track_caller]
fn only<T: std::fmt::Debug>(outcomes: Vec<Result<T, Error>>, room: usize, limit: StopReason) -> Vec<T> {
	let mut made = vec![];
	for outcome in outcomes {
		match outcome {
			Ok(one) => made.push(one),
			refused => full(refused, limit),
		}
	}
	assert_eq!(made.len(), room, "{limit:?}");
	made
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_has_room_for_so_many_and_no_race_finds_more() -> Outcome {
	use StopReason::*;
	let guild = Guild::with(2, limits(3)).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let places: Vec<_> = (0..8).map(|n| Place::at(&guild.replicas[n % 2].url, &office)).collect();
	let place = &places[0];
	let names: Vec<_> = (0..8).map(|n| format!("n{n}")).collect();
	let each = || places.iter().zip(&names);

	// One agent and one member are there already.
	let agents = join_all(each().map(|(place, name)| place.agent(name, AgentState::Active))).await;
	let agents = only(agents, 2, AgentsPerWorkspace);
	let members = only(join_all(each().map(|(place, name)| place.member(name))).await, 2, MembersPerWorkspace);
	let departments = join_all(each().map(|(place, name)| place.department(name))).await;
	let departments = only(departments, 3, DepartmentsPerWorkspace);
	let projects = only(join_all(each().map(|(place, name)| place.project(name))).await, 3, ProjectsPerWorkspace);

	// Whatever is there can change at the limit. A paused agent still counts.
	let name = &agents[0].external_id;
	place.agent(name, AgentState::Paused).await?;
	full(place.agent("new", AgentState::Active).await, AgentsPerWorkspace);
	full(place.agent("new", AgentState::Paused).await, AgentsPerWorkspace);
	place.agent(name, AgentState::Active).await?;
	let viewer = PutMember::new("Other", Role::Viewer);
	place.person.put_member(&place.id, &members[0].subject, &viewer).await?;
	place.person.put_member(&place.id, &members[0].subject, &viewer).await?;
	let other = UpdateDepartment { description: Some("Other".into()), ..Default::default() };
	let (id, old) = (&place.id, &departments[1]);
	place.person.update_department(id, &old.id, old.revision, &other, &random()).await?;

	// Archiving one makes room for one. The archived one needs room to come back.
	place.agent("gone", AgentState::Archived).await?;
	place.agent(name, AgentState::Archived).await?;
	place.agent("new", AgentState::Active).await?;
	full(place.agent(name, AgentState::Active).await, AgentsPerWorkspace);
	place.agent("new", AgentState::Archived).await?;
	assert_eq!(place.agent(name, AgentState::Active).await?.id, agents[0].id);

	place.person.remove_member(id, &members[0].subject).await?;
	place.member("new").await?;
	full(place.member(&members[0].subject).await, MembersPerWorkspace);

	let gone = place.set_department(&departments[0], Lifecycle::Archived).await?;
	let new = place.department("new").await?;
	full(place.set_department(&gone, Lifecycle::Active).await, DepartmentsPerWorkspace);
	place.set_department(&new, Lifecycle::Archived).await?;
	place.set_department(&gone, Lifecycle::Active).await?;

	let gone = place.set_project(&projects[0], Lifecycle::Archived).await?;
	let new = place.project("new").await?;
	full(place.set_project(&gone, Lifecycle::Active).await, ProjectsPerWorkspace);
	place.set_project(&new, Lifecycle::Archived).await?;
	place.set_project(&gone, Lifecycle::Active).await?;

	// Another workspace has its own room.
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, 3, 1).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invitation_stays_good_until_there_is_room() -> Outcome {
	let guild = Guild::with(1, limits(2)).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let place = Place::at(&guild.url, &office);
	let wanted = CreateInvitation { role: Role::Member };
	let link = place.person.create_invitation(&place.id, &wanted, &random()).await?;
	place.member("cat").await?;
	let bob = client(&guild.url, "dev-person-bob");
	let token = InvitationToken { token: link.token.clone() };
	let accept = async || bob.accept_invitation(&place.id, &link.invitation.id, &token, &random()).await;
	full(accept().await, StopReason::MembersPerWorkspace);
	place.person.remove_member(&place.id, "cat").await?;
	assert_eq!(accept().await?.subject, "bob");
	guild.clean().await
}

/// The workspace is from before the limits, so its documents do not say yet whether they count.
#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_over_the_limit_goes_on_and_adds_nothing() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 4, 1).await?;
	let place = Place::at(&guild.url, &office);
	for name in ["a", "b", "c", "d"] {
		place.member(name).await?;
		place.department(name).await?;
		place.project(name).await?;
	}
	let data = guild.data().await?;
	guild.replicas[0].kill().await;
	for name in ALL {
		let fields = doc! { "$unset": { "i.active": "", "i.v": "" } };
		data.collection::<Document>(name).update_many(doc! {}, fields).await?;
	}
	guild.settings = limits(2);
	guild.add().await?;
	until("every document says whether it counts", 60, async || {
		let mut old = 0;
		for name in ALL {
			let without = doc! { "i.active": { "$exists": false } };
			old += data.collection::<Document>(name).count_documents(without).await?;
		}
		Ok((old == 0).then_some(()))
	})
	.await?;

	let place = Place::at(&guild.replicas[1].url, &office);
	full(place.agent("new", AgentState::Active).await, StopReason::AgentsPerWorkspace);
	full(place.member("new").await, StopReason::MembersPerWorkspace);
	full(place.department("new").await, StopReason::DepartmentsPerWorkspace);
	full(place.project("new").await, StopReason::ProjectsPerWorkspace);
	// One more or less does not help before it is under the limit.
	place.person.remove_member(&place.id, "a").await?;
	full(place.member("a").await, StopReason::MembersPerWorkspace);

	// Everyone goes on.
	place.agent("w3", AgentState::Active).await?;
	let item = place.person.create_work_item(&place.id, &office.task(3), &random()).await?;
	let worker = place.runtime.as_agent(&office.agents[3].id);
	let run = worker.claim_work_item(&place.id, &item.id, &claim(None), &random()).await?;
	assert_eq!(run.work_item.status, Status::Working);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_queue_takes_no_new_work_and_the_rest_goes_on() -> Outcome {
	let guild = Guild::with(2, vec![("GUILD_MAX_QUEUED_WORK_ITEMS", "3".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 2, 9).await?;
	let (id, alice, limit) = (&office.workspace.id, &office.person, StopReason::QueuedWorkItems);
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	alice.put_connection(id, &office.runtime_id, &scopes).await?;
	let create = async |wanted: CreateWorkItem| alice.create_work_item(id, &wanted, &random()).await;
	let start = async |item: &WorkItemId| alice.start_work_item(id, item, &random()).await;

	let key = random();
	let first = alice.create_work_item(id, &office.task(0), &key).await?.id;
	let people = [0, 1].map(|n: usize| client(&guild.replicas[n].url, "dev-person-alice"));
	let (task, keys) = (office.task(0), [(); 8].map(|()| random()));
	let at_once = keys.iter().zip(people.iter().cycle()).map(|(key, person)| person.create_work_item(id, &task, key));
	let others = only(join_all(at_once).await, 2, limit);
	assert_eq!(alice.create_work_item(id, &office.task(0), &key).await?.id, first, "a repeat gets the first answer");

	// What waits in the backlog does not count, and needs room to start.
	let later = create(CreateWorkItem { start: false, ..office.task(0) }).await?.id;
	full(start(&later).await, limit);

	// An agent takes one, so there is room for one. The agent goes on when its own new work is refused.
	let worker = office.worker(0);
	let run = worker.claim_work_item(id, &first, &claim(None), &random()).await?;
	let last = create(office.task(0)).await?.id;
	full(worker.create_work_item(id, &office.task(1), &random()).await, limit);

	// Parts, hand-offs, returns and new attempts always have room.
	let run = Held::from(&run);
	let part = CreateWorkItem { parent_id: Some(first.clone()), ..office.task(1) };
	let part = worker.during(&run).create_work_item(id, &part, &random()).await?.id;
	let later_part = CreateWorkItem { parent_id: Some(first.clone()), start: false, ..office.task(1) };
	let later_part = create(later_part).await?.id;
	assert_eq!(start(&later_part).await?.status, Status::Queued);
	let hand_off = HandOff { to: Assignee::Agent(office.agents[1].id.clone()), note: "Go on".into(), usage: None };
	assert_eq!(worker.hand_off_run(&run, &hand_off, &random()).await?.status, Status::Queued);
	let run = Held::from(&office.worker(1).claim_work_item(id, &part, &claim(None), &random()).await?);
	let release = Release { reason: String::new(), counts: false, continuation: None, usage: None };
	assert_eq!(office.worker(1).release_run(&run, &release, &random()).await?.status, Status::Queued);
	let run = Held::from(&worker.claim_work_item(id, &others[0].id, &claim(None), &random()).await?);
	let failure = Failure { code: "broken".into(), message: "It does not work".into() };
	let fail = Fail { failure, retryable: false, usage: None };
	assert_eq!(worker.fail_run(&run, &fail, &random()).await?.status, Status::Failed);
	assert_eq!(start(&others[0].id).await?.status, Status::Queued);

	// Six are queued now. Without a tree of three there is still no room. With one more less there is.
	full(create(office.task(0)).await, limit);
	let cancel = Close { outcome: CloseAs::Canceled, reason: String::new() };
	alice.close_work_item(id, &first, &cancel, &random()).await?;
	full(create(office.task(0)).await, limit);
	alice.shelve_work_item(id, &last, &random()).await?;
	assert_eq!(start(&later).await?.status, Status::Queued);
	full(start(&last).await, limit);
	guild.clean().await
}
