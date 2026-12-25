//! How many agents, members, departments and projects a workspace has room for.

mod support;

use futures_util::future::join_all;
use guild_client::{
	Client, Error,
	contract::{ask::StopReason, common::*, error::ErrorCode, ids::*, lifecycle::Status, org::*, runtime::*},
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
		let wanted = PutMember { role: Role::Member, display_name: subject.into() };
		self.person.put_member(&self.id, subject, &wanted).await
	}

	async fn department(&self, name: &str) -> Result<Department, Error> {
		let wanted = CreateDepartment {
			name: name.into(),
			description: String::new(),
			instructions: String::new(),
			leader: self.leader.clone(),
			members: vec![],
			routing: Routing::Open,
			max_concurrent_runs: None,
			limits: Limits::default(),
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

#[track_caller]
fn full<T: std::fmt::Debug>(outcome: Result<T, Error>, limit: StopReason) {
	let refusal = match outcome {
		Err(Error::Refused(refusal)) => refusal,
		other => panic!("it must be refused with {limit:?} and was {other:?}"),
	};
	assert_eq!((refusal.problem.code, refusal.problem.limit), (ErrorCode::LimitReached, Some(limit)));
	assert!(!refusal.problem.run_ended);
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
	let viewer = PutMember { role: Role::Viewer, display_name: "Other".into() };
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
