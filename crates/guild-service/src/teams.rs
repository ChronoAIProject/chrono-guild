//! Departments and projects, and who in a department may take its work.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{
	ask::StopReason, common::*, error::ErrorCode, event::*, ids::*, lifecycle::Status, org::*, runtime::*,
	values::requires_values,
};

use crate::{
	app::fits,
	boxed::boxed,
	cx::{Cx, Reply, Who, owner_may_not, takes_no_work},
	docs::*,
	fault::{Fault, not_found, refuse},
	org::{forbidden, next},
	store::Query,
	texts::Clean,
};

const DEFAULT_CONCURRENT_RUNS: u32 = 10;
const LEADER: &str = "/leader/id";

/// Whoever gives work or an ask, as far as the `access` of an agent looks at them.
pub enum Giver {
	Person(Option<Member>),
	/// An agent that the workspace owns.
	Workspace,
	Runtime(RuntimeId),
}

impl Giver {
	/// `together` says whether the person is in a department of the agent.
	fn may_start(&self, agent: &Agent, together: bool) -> bool {
		match self {
			Self::Person(None) => false,
			Self::Person(Some(member)) => match (&agent.access, &agent.owner) {
				(AgentAccess::Workspace, _) => true,
				(AgentAccess::Department, _) if together => true,
				(_, AgentOwner::Member(owner)) => *owner == member.id,
				(_, AgentOwner::Workspace) => member.role >= Role::Admin,
			},
			Self::Workspace => agent.access == AgentAccess::Workspace || agent.owner == AgentOwner::Workspace,
			Self::Runtime(id) => agent.runtime_id == *id || agent.access == AgentAccess::Workspace,
		}
	}
}

/// Whom the `access` of an agent leaves out.
#[derive(Default)]
pub struct LeftOut {
	pub giver: bool,
	pub originator: bool,
}

/// What one look over the queue has already read about departments.
#[derive(Default)]
pub struct Teams {
	/// Whether no more can run there now.
	full: BTreeMap<DepartmentId, bool>,
	members: BTreeMap<DepartmentId, Team>,
	/// Each with those below it.
	below: BTreeMap<DepartmentId, Vec<DepartmentId>>,
}

struct Team {
	people: Vec<Party>,
	agents: Vec<TeamAgent>,
	roles: Vec<DepartmentRole>,
}

struct TeamAgent {
	agent: Agent,
	works: bool,
}

impl Team {
	/// Everybody has the role `None`.
	fn has(&self, party: &str, role: Option<&str>) -> bool {
		let theirs = |other: &&DepartmentRole| role.is_some_and(|role| same_role(&other.name, role));
		role.is_none() || self.roles.iter().filter(theirs).flat_map(|role| &role.members).any(|p| party_id(p) == party)
	}
}

fn same_role(one: &str, other: &str) -> bool {
	one.to_lowercase() == other.to_lowercase()
}

/// Who can claim a work item of a department now.
pub struct Takers {
	pub candidates: Vec<Party>,
	/// Someone else could take it as soon as they finish something.
	pub busy: bool,
}

trait Named: crate::store::Doc {
	fn name(&self) -> &str;
}

impl Named for DepartmentDoc {
	fn name(&self) -> &str {
		&self.department.name
	}
}

impl Named for ProjectDoc {
	fn name(&self) -> &str {
		&self.project.name
	}
}

impl Cx<'_> {
	pub async fn department(&mut self, id: &DepartmentId) -> Result<DepartmentDoc, Fault> {
		self.tx.get(&within(&self.workspace_id(), id)).await?.ok_or_else(not_found)
	}

	pub async fn project(&mut self, id: &ProjectId) -> Result<ProjectDoc, Fault> {
		self.tx.get(&within(&self.workspace_id(), id)).await?.ok_or_else(not_found)
	}

	/// A department that new work can go to.
	pub async fn open_department(&mut self, id: &DepartmentId, field: &str) -> Result<(), Fault> {
		let doc: Option<DepartmentDoc> = self.tx.get(&within(&self.workspace_id(), id)).await?;
		let open = doc.is_some_and(|d| d.department.state == Lifecycle::Active);
		if open { Ok(()) } else { Err(Fault::field(field, "is not an active department of this workspace")) }
	}

	/// The same, and with a role that somebody there or below can have.
	pub async fn open_to_role(&mut self, id: &DepartmentId, role: Option<&str>, field: &str) -> Result<(), Fault> {
		self.open_department(id, field).await?;
		let field = field.strip_suffix("id").map_or_else(|| field.to_owned(), |at| format!("{at}role"));
		match role {
			Some(role) => self.role_is_there(id, role, &field).await,
			None => Ok(()),
		}
	}

	pub async fn role_is_there(&mut self, id: &DepartmentId, role: &str, field: &str) -> Result<(), Fault> {
		for id in self.with_those_below(id, None).await? {
			for DepartmentRole { name, .. } in self.department(&id).await?.department.roles {
				if same_role(&name, role) {
					return Ok(());
				}
			}
		}
		Err(Fault::field(
			field,
			"is not a role in this department or below it. Look in the directory for the role name",
		))
	}

	/// Whoever has the role in the department or below it.
	pub async fn who_has(&mut self, id: &DepartmentId, role: &str) -> Result<Vec<Party>, Fault> {
		let places = self.with_those_below(id, None).await?;
		self.role_members(places, role).await
	}

	/// For an agent list, read the workspace's bounded set of active departments
	/// once. The same walk and role checks then use only that directory.
	pub(crate) async fn who_has_for_page(&mut self, id: &DepartmentId, role: &str) -> Result<Vec<Party>, Fault> {
		// A lower limit after a restart must never hide an existing department.
		let batch_size = Some(self.app.limits.departments_per_workspace.max(1));
		let active = Query { batch_size, ..Query::default() }.is("active", self.workspace_id().as_str());
		let directory: Vec<DepartmentDoc> = self.tx.find(active).await?;
		if !directory.iter().any(|d| d.department.id == *id && d.department.state == Lifecycle::Active) {
			return Ok(vec![]);
		}
		let places = self.with_those_below(id, Some(&directory)).await?;
		self.role_members(places, role).await
	}

	async fn role_members(&mut self, places: Vec<DepartmentId>, role: &str) -> Result<Vec<Party>, Fault> {
		let mut found = vec![];
		for id in places {
			let roles = self.department(&id).await?.department.roles.into_iter();
			for party in roles.filter(|other| same_role(&other.name, role)).flat_map(|role| role.members) {
				if !found.contains(&party) {
					found.push(party);
				}
			}
		}
		Ok(found)
	}

	/// The department and all below it. One is below another if its leader is a member there.
	async fn with_those_below(
		&mut self,
		id: &DepartmentId,
		directory: Option<&[DepartmentDoc]>,
	) -> Result<Vec<DepartmentId>, Fault> {
		let mut found = vec![id.clone()];
		let mut level = vec![self.department(id).await?.department];
		while !level.is_empty() {
			let members = level.iter().flat_map(|department| &department.members);
			let agents: BTreeSet<&str> =
				members.filter(|party| matches!(party, Party::Agent(_))).map(party_id).collect();
			let below = |doc: &DepartmentDoc| {
				let led = doc.leader().is_some_and(|leader| agents.contains(leader.as_str()));
				led && doc.department.state == Lifecycle::Active && !found.contains(&doc.department.id)
			};
			level = if let Some(all) = directory {
				all.iter().filter(|doc| below(doc)).map(|doc| doc.department.clone()).collect()
			} else {
				let query = Query::default().one_of("member", agents.iter().copied());
				self.tx.find(query).await?.into_iter().filter(below).map(|doc| doc.department).collect()
			};
			found.extend(level.iter().map(|department| department.id.clone()));
		}
		Ok(found)
	}

	pub async fn open_project(&mut self, id: &ProjectId, field: &str) -> Result<(), Fault> {
		let doc: Option<ProjectDoc> = self.tx.get(&within(&self.workspace_id(), id)).await?;
		let open = doc.is_some_and(|d| d.project.state == Lifecycle::Active);
		if open { Ok(()) } else { Err(Fault::field(field, "is not an active project of this workspace")) }
	}

	pub fn open_workspace(&self) -> Result<(), Fault> {
		if self.workspace().workspace.state == Lifecycle::Archived {
			return Err(refuse(ErrorCode::InvalidState, "The workspace is archived.").is(Lifecycle::Archived));
		}
		Ok(())
	}

	async fn active_member(&mut self, id: &MemberId) -> Result<Option<Member>, Fault> {
		Ok(self.member(id).await?.filter(|m| m.active))
	}

	async fn giver(&mut self, by: &Actor, originator: &MemberId) -> Result<Giver, Fault> {
		Ok(match by {
			Actor::Member(id) => Giver::Person(self.active_member(id).await?),
			Actor::Agent(id) => match self.agent(id).await?.agent.owner {
				AgentOwner::Member(owner) => Giver::Person(self.active_member(&owner).await?),
				AgentOwner::Workspace => Giver::Workspace,
			},
			Actor::Runtime(id) => Giver::Runtime(id.clone()),
			Actor::Trigger(_) | Actor::System => Giver::Person(self.active_member(originator).await?),
			// A newer version of Guild stored it. It counts as someone who may start nothing.
			Actor::Unknown => Giver::Person(None),
		})
	}

	/// The active departments that a person counts as being in: those they are a member of, and those that an
	/// agent of theirs belongs to.
	async fn departments_of(&mut self, giver: &Giver) -> Result<Vec<Department>, Fault> {
		let Giver::Person(Some(Member { id, .. })) = giver else { return Ok(vec![]) };
		let theirs: Vec<AgentDoc> = self.tx.find(Query::default().is("owner", id.as_str())).await?;
		let theirs = theirs.iter().map(|doc| &doc.agent).filter(|agent| agent.state != AgentState::Archived);
		let parties = theirs.map(|agent| agent.id.as_str()).chain([id.as_str()]);
		let found: Vec<DepartmentDoc> = self.tx.find(Query::default().one_of("member", parties)).await?;
		let departments = found.into_iter().map(|doc| doc.department);
		Ok(departments.filter(|department| department.state == Lifecycle::Active).collect())
	}

	/// Whom the `access` of each agent leaves out. This decides about every piece of work and every ask.
	pub async fn left_out(
		&mut self,
		agents: &[&Agent],
		by: &Actor,
		originator: &MemberId,
	) -> Result<Vec<LeftOut>, Fault> {
		let giver = self.giver(by, originator).await?;
		let originator = self.giver(&Actor::System, originator).await?;
		let (mut givers, mut originators) = (vec![], vec![]);
		if agents.iter().any(|agent| agent.access == AgentAccess::Department) {
			givers = self.departments_of(&giver).await?;
			originators = self.departments_of(&originator).await?;
		}
		let look = |agent: &&Agent| {
			let party = Party::Agent(agent.id.clone());
			let together = |theirs: &[Department]| theirs.iter().any(|department| department.members.contains(&party));
			LeftOut {
				giver: !giver.may_start(agent, together(&givers)),
				originator: !originator.may_start(agent, together(&originators)),
			}
		};
		Ok(agents.iter().map(look).collect())
	}

	/// Whether the agent's `access` allows both the originator and whoever gives the work or asks.
	pub async fn may_start(&mut self, agent: &Agent, by: &Actor, originator: &MemberId) -> Result<bool, Fault> {
		let left_out = self.left_out(&[agent], by, originator).await?;
		Ok(left_out.iter().all(|out| !out.giver && !out.originator))
	}

	/// Whether the agent's `access` allows this person or agent to ask it something for themselves.
	pub async fn may_ask(&mut self, agent: &Agent, by: &Actor) -> Result<bool, Fault> {
		let person = match by {
			Actor::Member(id) => id.clone(),
			Actor::Agent(id) => match self.agent(id).await?.agent.owner {
				AgentOwner::Member(id) => id,
				AgentOwner::Workspace => {
					return Ok(Giver::Workspace.may_start(agent, false));
				}
			},
			Actor::Runtime(_) | Actor::Trigger(_) | Actor::System | Actor::Unknown => return Ok(false),
		};
		self.may_start(agent, by, &person).await
	}

	/// The same for work that was given already.
	pub async fn may_do(&mut self, agent: &Agent, doc: &ItemDoc) -> Result<bool, Fault> {
		let by = doc.given_by.clone().unwrap_or(Actor::System);
		self.may_start(agent, &by, &doc.item.originator).await
	}

	/// Each work item with an active run is `working`, so this needs no counter that could go wrong.
	pub async fn active_runs_in(&mut self, id: &DepartmentId) -> Result<usize, Fault> {
		let working = Query::default().is("department", id.as_str()).is("status", word(Status::Working));
		Ok(self.tx.keys_of::<ItemDoc>(working).await?.len())
	}

	async fn team<'t>(&mut self, id: &DepartmentId, teams: &'t mut Teams) -> Result<&'t Team, Fault> {
		if !teams.members.contains_key(id) {
			let department = self.department(id).await?.department;
			let known = self.people_and_agents(&department.members).await?;
			let (mut people, mut found) = (vec![], vec![]);
			for party in &department.members {
				match party {
					Party::Member(id) => {
						if known.get(id).is_some_and(|m| m.active && m.role >= Role::Member) {
							people.push(party.clone());
						}
					}
					Party::Agent(id) => found.push(self.agent(id).await?.agent),
				}
			}
			let runtimes = found.iter().map(|agent| within(&self.workspace_id(), &agent.runtime_id));
			self.tx.load::<ConnectionDoc>(runtimes.collect::<Vec<_>>()).await?;
			let idle = self.idle(&found.iter().collect::<Vec<_>>()).await?;
			let mut agents = vec![];
			for agent in found {
				let on = agent.enabled && agent.state == AgentState::Active && agent.takes_work;
				let on = on && !idle.contains(&agent.id);
				let works = on && self.has_runtime(&agent).await?;
				agents.push(TeamAgent { agent, works });
			}
			teams.members.insert(id.clone(), Team { people, agents, roles: department.roles });
		}
		Ok(&teams.members[id])
	}

	pub async fn is_full(&mut self, id: &DepartmentId, teams: &mut Teams) -> Result<bool, Fault> {
		if let Some(full) = teams.full.get(id) {
			return Ok(*full);
		}
		let most = self.department(id).await?.department.max_concurrent_runs as usize;
		let full = self.active_runs_in(id).await? >= most;
		teams.full.insert(id.clone(), full);
		Ok(full)
	}

	/// The people and agents of the department who may work on this one. For a role, these are the ones who have it,
	/// there or in a department below.
	pub async fn takers(&mut self, doc: &ItemDoc, id: &DepartmentId, teams: &mut Teams) -> Result<Takers, Fault> {
		let (mut left_out, step) = self.reviewers_and_step(&doc.item.review, doc.item.parent_id.as_ref()).await?;
		left_out.extend(self.who_did(doc.item.checks_id.as_ref()).await?);
		let excluded = boxed(|| self.offer_exclusions(doc, step.as_ref())).await?;
		let requires = requires_values(&doc.item.expected_values);
		let role = doc.role();
		let places = if role.is_none() {
			vec![id.clone()]
		} else if let Some(known) = teams.below.get(id) {
			known.clone()
		} else {
			let places = self.with_those_below(id, None).await?;
			teams.below.insert(id.clone(), places.clone());
			places
		};
		let (mut candidates, mut busy) = (vec![], false);
		for place in places {
			let team = self.team(&place, teams).await?;
			for person in team.people.iter().filter(|person| team.has(party_id(person), role)) {
				// Someone can be in several of them.
				if left_out.insert(party_id(person).to_owned()) && excluded.allows(self, person).await? {
					candidates.push(person.clone());
				}
			}
			for TeamAgent { agent, works } in &team.agents {
				let able = *works && (!requires || agent.returns_values()) && team.has(agent.id.as_str(), role);
				if !able || !left_out.insert(agent.id.to_string()) || !self.may_do(agent, doc).await? {
					continue;
				}
				let party = Party::Agent(agent.id.clone());
				if !excluded.allows(self, &party).await? {
					continue;
				}
				if agent.active_runs < agent.max_concurrent_runs {
					candidates.push(party);
				} else {
					busy = true;
				}
			}
		}
		Ok(Takers { candidates, busy })
	}

	/// Their owner may work here now, or no longer, and so may they.
	pub async fn recheck_agents_of(&mut self, id: &MemberId) -> Result<(), Fault> {
		for doc in self.tx.find::<AgentDoc>(Query::default().is("owner", id.as_str())).await? {
			self.recheck_queue_of(doc.agent.id.as_str()).await?;
			self.recheck_teams_of(doc.agent.id.as_str()).await?;
		}
		Ok(())
	}

	/// Looks again at whatever waits for one of the departments that this agent or person is in.
	pub async fn recheck_teams_of(&mut self, party: &str) -> Result<(), Fault> {
		let theirs: Vec<DepartmentDoc> = self.tx.find(Query::default().is("member", party)).await?;
		for doc in &theirs {
			self.recheck_queue_of(doc.department.id.as_str()).await?;
		}
		self.recheck_above(&theirs, &[]).await
	}

	/// Work for a role can go to the departments below, so it is looked at again when something changes there.
	async fn recheck_above(&mut self, changed: &[DepartmentDoc], fields: &[&str]) -> Result<(), Fault> {
		// A routed step stays in its department queue but leaves the role queue.
		// An edit below can still remove the named worker from the approved role.
		let check_steps =
			self.app.contracts && fields.iter().any(|f| matches!(*f, "roles" | "members" | "leader" | "state"));
		let for_a_role = Query::default().is("queued_for", self.workspace_id().as_str()).limit(1);
		if changed.is_empty() || (!check_steps && self.tx.keys_of::<ItemDoc>(for_a_role).await?.is_empty()) {
			return Ok(());
		}
		let mut seen: BTreeSet<DepartmentId> = changed.iter().map(|doc| doc.department.id.clone()).collect();
		let mut leaders: BTreeSet<AgentId> = changed.iter().filter_map(|doc| doc.leader().cloned()).collect();
		while !leaders.is_empty() {
			let above = Query::default().one_of("member", leaders.iter().map(AgentId::as_str));
			let above: Vec<DepartmentDoc> = self.tx.find(above).await?;
			leaders.clear();
			for doc in above {
				if seen.insert(doc.department.id.clone()) {
					self.recheck_queue_of(doc.department.id.as_str()).await?;
					leaders.extend(doc.leader().cloned());
				}
			}
		}
		Ok(())
	}

	/// Reads all of these together. After that, a look at each agent costs nothing more.
	pub(crate) async fn people_and_agents(&mut self, parties: &[Party]) -> Result<BTreeMap<MemberId, Member>, Fault> {
		let workspace = self.workspace_id();
		let agents = parties.iter().filter_map(|party| match party {
			Party::Agent(id) => Some(within(&workspace, id)),
			Party::Member(_) => None,
		});
		self.tx.load::<AgentDoc>(agents.collect::<Vec<_>>()).await?;
		let people = parties.iter().filter_map(|party| match party {
			Party::Member(id) => Some(id.as_str()),
			Party::Agent(_) => None,
		});
		self.members_among(&workspace, people.collect()).await
	}

	/// The people and agents that a department or project names must be there and may work here, each with the
	/// field that names it. One question to NyxID covers all of them.
	pub async fn present(&mut self, named: &[(Party, String)]) -> Result<(), Fault> {
		let parties: Vec<Party> = named.iter().map(|(party, _)| party.clone()).collect();
		let people = self.people_and_agents(&parties).await?;
		let mut agents = BTreeMap::new();
		for party in &parties {
			let Party::Agent(id) = party else { continue };
			let found: Option<AgentDoc> = self.tx.get(&within(&self.workspace_id(), id)).await?;
			if let Some(agent) = found.map(|doc| doc.agent).filter(|agent| agent.state != AgentState::Archived) {
				agents.insert(id.clone(), agent);
			}
		}
		let owners = self.owners_of(&self.workspace_id(), agents.values()).await?;
		let place = self.workspace().workspace.owner.clone();
		self.need(people.values().chain(owners.values()).map(|member| (&place, member.subject.as_str())))?;
		let works = |member: Option<&Member>| -> Result<bool, Fault> {
			let Some(member) = member else { return Ok(false) };
			Ok(self.here(&place, member.clone())?.is_some_and(|member| member.role >= Role::Member))
		};
		for (party, field) in named {
			let missing = || Fault::field(field, "is not an active agent or member of this workspace");
			match party {
				Party::Member(id) if works(people.get(id))? => {}
				Party::Member(_) => return Err(missing()),
				Party::Agent(id) => {
					let agent = agents.get(id).ok_or_else(missing)?;
					if field == LEADER && !agent.takes_work {
						return Err(takes_no_work(field));
					}
					if let AgentOwner::Member(owner) = &agent.owner
						&& !works(owners.get(owner))?
					{
						return Err(owner_may_not(field));
					}
				}
			}
		}
		Ok(())
	}

	/// The leader is always a member, and nobody is one twice. Whoever has the same place in `old` is not checked
	/// again, so that a form can send back what it did not change.
	async fn crew(
		&mut self,
		leader: Option<&Leader>,
		members: Vec<Party>,
		old: Option<&Department>,
	) -> Result<Vec<Party>, Fault> {
		let (mut seen, mut crew, mut new) = (BTreeSet::new(), vec![], vec![]);
		if let Some(id) = leader.and_then(Leader::agent) {
			let party = Party::Agent(id.clone());
			if old.is_none_or(|old| old.leader.as_ref() != leader) {
				new.push((party.clone(), LEADER.to_owned()));
			}
			seen.insert(id.to_string());
			crew.push(party);
		}
		for (i, member) in members.into_iter().enumerate() {
			if seen.insert(party_id(&member).to_owned()) {
				if old.is_none_or(|old| !old.members.contains(&member)) {
					new.push((member.clone(), format!("/members/{i}/id")));
				}
				crew.push(member);
			}
		}
		self.present(&new).await?;
		Ok(crew)
	}

	/// Names are not search fields, because those stay readable in the database. A workspace has few of them.
	async fn free_name<D: Named>(&mut self, name: &str, what: &str) -> Result<(), Fault> {
		let all: Vec<D> = self.tx.find(Query::default().is("workspace", self.workspace_id().as_str())).await?;
		if all.iter().all(|doc| doc.name() != name) {
			return Ok(());
		}
		Err(refuse(ErrorCode::AlreadyExists, format!("The workspace already has a {what} with this name.")))
	}

	async fn department_changed(&mut self, department: &Department, fields: &[&str]) -> Result<(), Fault> {
		let change = Changed {
			id: department.id.clone(),
			revision: department.revision,
			fields: fields.iter().map(|f| (*f).to_owned()).collect(),
		};
		let change = DepartmentChanged { change, state: department.state };
		let created = fields.is_empty();
		let body = if created { EventBody::DepartmentCreated(change) } else { EventBody::DepartmentUpdated(change) };
		self.emit(department.id.as_str(), BTreeSet::new(), body).await?;
		Ok(())
	}

	async fn project_changed(&mut self, project: &Project, fields: &[&str]) -> Result<(), Fault> {
		let change = Changed {
			id: project.id.clone(),
			revision: project.revision,
			fields: fields.iter().map(|f| (*f).to_owned()).collect(),
		};
		let change = ProjectChanged { change, state: project.state };
		let created = fields.is_empty();
		let body = if created { EventBody::ProjectCreated(change) } else { EventBody::ProjectUpdated(change) };
		self.emit(project.id.as_str(), BTreeSet::new(), body).await?;
		Ok(())
	}

	/// A person with the role `member`, or a runtime for itself or one of its agents.
	async fn enter_as_worker(&mut self) -> Result<Who, Fault> {
		match self.enter().await? {
			Who::Member(member) if member.role < Role::Member => {
				Err(forbidden("This needs the role `member` or higher."))
			}
			who => Ok(who),
		}
	}

	/// Its resources go to everyone who works for the project, so an agent does not choose them.
	fn may_change(&self, who: &Who, project: &Project, wanted: &UpdateProject) -> Result<(), Fault> {
		let leads = project.lead.is_some() && project.lead == who.party();
		match who {
			Who::Member(member) if member.role >= Role::Admin || leads => Ok(()),
			Who::Member(_) if project.created_by == Some(who.actor()) => Ok(()),
			Who::Agent(..) if leads => {
				let UpdateProject { name, description: _, lead, resources, state, extensions } = wanted;
				if name.is_none() && lead.is_none() && resources.is_none() && state.is_none() && extensions.is_none() {
					return Ok(());
				}
				Err(forbidden("An agent that leads a project can change only its `description`."))
			}
			_ => Err(forbidden("Only an admin, the project's lead or the person who created it can change it.")),
		}
	}
}

/// Each role has a name of its own, and only members of the department have one. Nobody has one twice.
fn roles_among(members: &[Party], mut roles: Vec<DepartmentRole>) -> Result<Vec<DepartmentRole>, Fault> {
	let mut names = BTreeSet::new();
	for (i, role) in roles.iter_mut().enumerate() {
		let name = format!("/roles/{i}/name");
		Clean::default().name(&name, &role.name)?;
		if !names.insert(role.name.to_lowercase()) {
			return Err(Fault::field(&name, "is the name of another role in this list"));
		}
		if let Some(n) = role.members.iter().position(|party| !members.contains(party)) {
			return Err(Fault::field(format!("/roles/{i}/members/{n}/id"), "is not a member of this department"));
		}
		let mut seen = BTreeSet::new();
		role.members.retain(|party| seen.insert(party_id(party).to_owned()));
	}
	Ok(roles)
}

pub fn frozen(state: Lifecycle, wanted: Option<Lifecycle>, what: &str) -> Result<(), Fault> {
	if state == Lifecycle::Archived && wanted != Some(Lifecycle::Active) {
		return Err(refuse(ErrorCode::InvalidState, format!("The {what} is archived.")).is(state));
	}
	Ok(())
}

/// Takes each field that the request names and that differs, and gives the names of those.
macro_rules! take {
	($wanted:ident into $old:expr, $($field:ident)*) => {{
		let mut fields: Vec<&str> = vec![];
		$(if let Some(change) = $wanted.$field {
			let new = change.on(&$old.$field);
			if new != $old.$field {
				$old.$field = new;
				fields.push(stringify!($field));
			}
		})*
		fields
	}};
}
pub(crate) use take;

pub async fn list_departments(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.look_around().await?;
	let query: ExternalIdQuery = cx.query()?;
	let all = match &query.external_id {
		Some(id) => Query::default().is("external", external_key(cx.workspace_id(), id)),
		None => Query::default().is("workspace", cx.workspace_id().as_str()),
	};
	cx.page(all, query.limit, query.cursor, |doc: DepartmentDoc| Some(doc.department)).await
}

pub async fn get_department(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.look_around().await?;
	let id = cx.path_id("department_id")?;
	Reply::json(200, &cx.department(&id).await?.department)
}

pub async fn create_department(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.enter_as(Role::Admin).await?;
	let wanted: CreateDepartment = cx.body()?;
	if wanted.max_concurrent_runs.is_some_and(|n| n > DEFAULT_CONCURRENT_RUNS) {
		cx.need_person()?;
	}
	Clean::default().name("/name", &wanted.name)?;
	cx.open_workspace()?;
	cx.free_name::<DepartmentDoc>(&wanted.name, "department").await?;
	cx.free_external_id::<DepartmentDoc>(cx.workspace_id(), wanted.external_id.as_deref(), "department here").await?;
	let members = cx.crew(Some(&wanted.leader), wanted.members, None).await?;
	let roles = roles_among(&members, wanted.roles)?;
	cx.room_here::<DepartmentDoc>(StopReason::DepartmentsPerWorkspace).await?;
	let department = Department {
		id: cx.id(),
		revision: Revision(1),
		external_id: wanted.external_id,
		name: wanted.name,
		description: wanted.description,
		instructions: wanted.instructions,
		leader: Some(wanted.leader),
		members,
		roles,
		routing: wanted.routing,
		max_concurrent_runs: wanted.max_concurrent_runs.unwrap_or(DEFAULT_CONCURRENT_RUNS),
		limits: wanted.limits,
		state: Lifecycle::Active,
		extensions: wanted.extensions,
		created_at: cx.time(),
		updated_at: cx.time(),
	};
	let doc = DepartmentDoc { workspace_id: cx.workspace_id(), department };
	cx.tx.put(&doc).await?;
	cx.department_changed(&doc.department, &[]).await?;
	cx.recheck_above(std::slice::from_ref(&doc), &[]).await?;
	Reply::json(201, &doc.department)
}

pub async fn update_department(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.enter_as(Role::Admin).await?;
	let mut wanted: UpdateDepartment = cx.body()?;
	let mut doc = cx.department(&cx.path_id("department_id")?).await?;
	let before = doc.clone();
	let old = &mut doc.department;
	cx.if_match(old.revision)?;
	frozen(old.state, wanted.state, "department")?;
	if wanted.max_concurrent_runs.is_some_and(|n| n > old.max_concurrent_runs)
		|| wanted
			.limits
			.as_ref()
			.is_some_and(|change| crate::work::raises(&old.limits, &change.clone().on(&old.limits)))
	{
		cx.need_person()?;
	}
	if let Some(name) = wanted.name.as_ref().filter(|name| **name != old.name) {
		Clean::default().name("/name", name)?;
		cx.free_name::<DepartmentDoc>(name, "department").await?;
	}
	if wanted.leader.is_some() || wanted.members.is_some() {
		let leader = wanted.leader.as_ref().or(old.leader.as_ref());
		let members = wanted.members.unwrap_or_else(|| old.members.clone());
		wanted.members = Some(cx.crew(leader, members, Some(&*old)).await?);
	}
	let members = wanted.members.as_ref().unwrap_or(&old.members);
	wanted.roles = Some(match wanted.roles {
		Some(roles) => roles_among(members, roles)?,
		None => {
			let mut roles = old.roles.clone();
			roles.iter_mut().for_each(|role| role.members.retain(|party| members.contains(party)));
			roles
		}
	});
	let fields = take!(wanted into old, name description instructions leader members roles routing max_concurrent_runs limits state extensions);
	fits(&old.extensions)?;
	if fields.contains(&"state") && old.state == Lifecycle::Active {
		cx.room_here::<DepartmentDoc>(StopReason::DepartmentsPerWorkspace).await?;
	}
	if !fields.is_empty() {
		old.revision = next(old.revision);
		old.updated_at = cx.time();
		let id = old.id.clone();
		cx.tx.put(&doc).await?;
		cx.changed_fields.extend(fields.iter().map(|f| (*f).to_owned()));
		cx.department_changed(&doc.department, &fields).await?;
		cx.recheck_queue_of(id.as_str()).await?;
		cx.recheck_above(&[before, doc.clone()], &fields).await?;
		if fields.contains(&"leader") || fields.contains(&"routing") {
			cx.new_leader(&doc, fields.contains(&"leader")).await?;
		}
		if fields.contains(&"limits") {
			// Its limits also hold for whatever is below its work.
			let filed = Query::default().is("department", id.as_str()).is("open", 1);
			let filed = cx.tx.fields_of::<ItemDoc>(filed, "root").await?;
			for root in filed.into_values().flatten().collect::<BTreeSet<_>>() {
				cx.recheck_line(&root).await?;
			}
		}
	}
	Reply::json(200, &doc.department)
}

pub async fn list_projects(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.look_around().await?;
	let query: PageQuery = cx.query()?;
	let all = Query::default().is("workspace", cx.workspace_id().as_str());
	cx.page(all, query.limit, query.cursor, |doc: ProjectDoc| Some(doc.project)).await
}

pub async fn get_project(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.look_around().await?;
	let id = cx.path_id("project_id")?;
	Reply::json(200, &cx.project(&id).await?.project)
}

pub async fn create_project(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter_as_worker().await?;
	let wanted: CreateProject = cx.body()?;
	Clean::default().name("/name", &wanted.name)?;
	Clean::default().resources(&wanted.resources)?;
	cx.open_workspace()?;
	cx.free_name::<ProjectDoc>(&wanted.name, "project").await?;
	if let Some(lead) = &wanted.lead {
		cx.present(&[(lead.clone(), "/lead/id".into())]).await?;
	}
	cx.room_here::<ProjectDoc>(StopReason::ProjectsPerWorkspace).await?;
	let project = Project {
		id: cx.id(),
		revision: Revision(1),
		name: wanted.name,
		description: wanted.description,
		lead: wanted.lead,
		resources: wanted.resources,
		state: Lifecycle::Active,
		created_by: Some(who.actor()),
		extensions: wanted.extensions,
		created_at: cx.time(),
		updated_at: cx.time(),
	};
	cx.target = Some(project.id.to_string());
	cx.tx.put(&ProjectDoc { workspace_id: cx.workspace_id(), project: project.clone() }).await?;
	cx.project_changed(&project, &[]).await?;
	Reply::json(201, &project)
}

pub async fn update_project(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter_as_worker().await?;
	let wanted: UpdateProject = cx.body()?;
	let mut doc = cx.project(&cx.path_id("project_id")?).await?;
	cx.may_change(&who, &doc.project, &wanted)?;
	let old = &mut doc.project;
	cx.if_match(old.revision)?;
	frozen(old.state, wanted.state, "project")?;
	if let Some(name) = wanted.name.as_ref().filter(|name| **name != old.name) {
		cx.free_name::<ProjectDoc>(name, "project").await?;
	}
	if let Some(Some(lead)) = wanted.lead.as_ref().filter(|lead| **lead != old.lead) {
		cx.present(&[(lead.clone(), "/lead/id".into())]).await?;
	}
	let clean = Clean::default().keeps([&old.name]).keeps_resources(&old.resources);
	wanted.name.iter().try_for_each(|name| clean.name("/name", name))?;
	clean.resources(wanted.resources.as_deref().unwrap_or_default())?;
	let fields = take!(wanted into old, name description lead resources state extensions);
	fits(&old.extensions)?;
	if fields.contains(&"state") && old.state == Lifecycle::Active {
		cx.room_here::<ProjectDoc>(StopReason::ProjectsPerWorkspace).await?;
	}
	if !fields.is_empty() {
		old.revision = next(old.revision);
		old.updated_at = cx.time();
		cx.tx.put(&doc).await?;
		cx.project_changed(&doc.project, &fields).await?;
		cx.changed_fields.extend(fields.into_iter().map(str::to_owned));
	}
	Reply::json(200, &doc.project)
}
