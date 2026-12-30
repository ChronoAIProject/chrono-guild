//! Where the runner works. Guild knows what the settings leave out.

use std::{collections::BTreeSet, time::Duration};

use guild_client::{
	Client,
	contract::{
		common::PageQuery,
		ids::{RuntimeId, WorkspaceId},
		inbox::Me,
		org::Lifecycle,
		runtime::{Agent, AgentQuery, AgentState, NewAgentOwner, PutAgent, Runtime, RuntimeVisibility},
	},
};

use crate::{
	guild::Guild,
	settings::{Failure, Settings},
};

const PATIENCE: Duration = Duration::from_secs(5);

pub struct Place {
	pub runtime: RuntimeId,
	/// In the order of the settings.
	pub agents: Vec<Registration>,
}

pub struct Registration {
	pub workspace: WorkspaceId,
	pub agent: PutAgent,
	pub startup: std::sync::Mutex<Startup>,
	pub updating: tokio::sync::Mutex<()>,
}

#[derive(Default)]
pub struct Startup {
	pub paused: Option<String>,
	wait: Duration,
}

impl Startup {
	pub fn next_wait(&mut self) -> Duration {
		self.wait = (self.wait * 2).clamp(Duration::from_secs(5), Duration::from_secs(15 * 60));
		self.wait
	}

	pub fn began(&mut self) {
		if self.paused.is_none() {
			self.wait = Duration::ZERO;
		}
	}
}

#[test]
fn the_wait_grows_until_a_turn_begins() {
	let mut startup = Startup::default();
	for seconds in [5, 10, 20, 40, 80, 160, 320, 640, 900, 900] {
		assert_eq!(startup.next_wait(), Duration::from_secs(seconds));
	}
	startup.began();
	assert_eq!(startup.next_wait(), Duration::from_secs(5));
}

impl Place {
	/// Asks only for what the settings leave out, because the agents wait for it.
	///
	/// After a `NoAnswer` it can be tried again. After any other failure a person must change something first.
	pub async fn find(guild: &Guild, settings: &Settings) -> Result<Self, Failure> {
		let runtime = match &settings.runtime {
			Some(_) if settings.agents.iter().all(|agent| agent.owner.is_some()) => None,
			Some(id) => Some(runtime(guild, id).await?),
			None => Some(only_runtime(guild).await?),
		};
		let owner = runtime.as_ref().map_or(NewAgentOwner::Workspace, usual_owner);
		let id = runtime.map(|runtime| runtime.id).or_else(|| settings.runtime.clone());
		let mut only = None;
		let mut place = Self { runtime: id.expect("it is named or found"), agents: vec![] };
		let mut seen = BTreeSet::new();
		for agent in &settings.agents {
			let workspace = match (&agent.workspace, &only) {
				(Some(named), _) => named.clone(),
				(None, Some(only)) => WorkspaceId::clone(only),
				(None, None) => only.insert(only_workspace(guild, &place.runtime).await?).clone(),
			};
			if !seen.insert((workspace.clone(), &agent.id)) {
				return Err(format!("the agent `{}` is there twice", agent.id).into());
			}
			place.agents.push(Registration {
				workspace,
				agent: agent.registration(&owner),
				startup: Default::default(),
				updating: Default::default(),
			});
		}
		Ok(place)
	}

	async fn registered(&self, guild: &Guild, workspace: &WorkspaceId) -> Result<Vec<Agent>, Failure> {
		let runtime = &self.runtime;
		let read = |c: Client, cursor| async move {
			let query = AgentQuery { limit: Some(200), cursor, ..Default::default() };
			c.as_runtime(runtime).list_agents(workspace, &query).await
		};
		let mut known = guild.every(Duration::ZERO, read).await?;
		known.retain(|agent| agent.runtime_id == self.runtime);
		Ok(known)
	}

	/// Read the state of the configured agents without registering any of them.
	pub async fn status(&self, guild: &Guild, settings: &Settings) -> Result<(), Failure> {
		for workspace in self.agents.iter().map(|at| &at.workspace).collect::<BTreeSet<_>>() {
			let known = self.registered(guild, workspace).await?;
			for (agent, at) in settings.agents.iter().zip(&self.agents) {
				if &at.workspace != workspace {
					continue;
				}
				let state = match known.iter().find(|known| known.external_id == agent.id) {
					None => "not registered",
					Some(known) if known.removed.is_some() => "removed from the workspace by a person",
					Some(known) if known.state == AgentState::Archived => "archived",
					Some(known) if !known.enabled => "switched off",
					Some(known) if known.state == AgentState::Paused => "paused",
					Some(known) if known.state == AgentState::Active => "active",
					Some(_) => "unknown",
				};
				println!("`{}` in {workspace} is {state}.", agent.id);
			}
		}
		Ok(())
	}

	/// Agents of this runtime that no settings name, and that share their name with one in the settings. The `id`
	/// there is most likely not the one that somebody registered the agent with, so Guild holds it for a new one.
	/// It is only a hint, so it asks once.
	pub async fn same_names(&self, guild: &Guild, settings: &Settings) -> Result<Vec<String>, Failure> {
		let mine: Vec<_> = settings.agents.iter().zip(&self.agents).map(|(agent, at)| (&at.workspace, agent)).collect();
		let mut said = vec![];
		for workspace in mine.iter().map(|(workspace, _)| *workspace).collect::<BTreeSet<_>>() {
			let known = self.registered(guild, workspace).await?;
			for known in known.iter().filter(|known| known.state != AgentState::Archived) {
				let here = || mine.iter().filter(|(at, _)| *at == workspace).map(|(_, agent)| agent);
				if here().any(|agent| agent.id == known.external_id) {
					continue;
				}
				said.extend(here().filter(|agent| agent.name == known.name).map(|agent| {
					format!(
						"`{}` is not the agent {} in {workspace}, which has the same name and the id `{}`. If you mean that one, write its id in the settings",
						agent.id, known.id, known.external_id
					)
				}));
			}
		}
		Ok(said)
	}
}

async fn runtime(guild: &Guild, id: &RuntimeId) -> Result<Runtime, Failure> {
	guild.settle(PATIENCE, |c: Client| async move { c.get_runtime(id).await }).await
}

/// The one that signs in as this runner does.
async fn only_runtime(guild: &Guild) -> Result<Runtime, Failure> {
	let me = me(guild).await?;
	let mut mine = vec![];
	for id in &me.runtimes {
		let runtime = runtime(guild, id).await?;
		if runtime.principal.as_ref() == Some(&me.subject) && runtime.state == Lifecycle::Active {
			mine.push(runtime);
		}
	}
	let mut names = vec![];
	// All of them can have the same name, so it also says where each one works.
	for runtime in mine.iter().filter(|_| mine.len() > 1) {
		let connected = connected(guild, &runtime.id).await?;
		let places: Vec<_> = connected.iter().map(|workspace| named(workspace, &me)).collect();
		let places = if places.is_empty() { "no workspace".into() } else { places.join(" and ") };
		names.push(format!("{} ({}) in {places}", runtime.id, runtime.name));
	}
	only(mine, names, "runtime", || {
		format!("no runtime has the principal `{}`, so a person must create one with createRuntime", me.subject)
	})
}

async fn only_workspace(guild: &Guild, runtime: &RuntimeId) -> Result<WorkspaceId, Failure> {
	let connected = connected(guild, runtime).await?;
	let names = match connected.len() {
		0 | 1 => vec![],
		_ => {
			let me = me(guild).await?;
			connected.iter().map(|workspace| named(workspace, &me)).collect()
		}
	};
	only(connected, names, "workspace", || {
		format!("{runtime} is connected to no workspace, so an admin of one must connect it with putConnection")
	})
}

async fn me(guild: &Guild) -> Result<Me, Failure> {
	guild.settle(PATIENCE, |c: Client| async move { c.get_me().await }).await
}

async fn connected(guild: &Guild, runtime: &RuntimeId) -> Result<Vec<WorkspaceId>, Failure> {
	let read = |c: Client, cursor| async move {
		c.list_runtime_connections(runtime, &PageQuery { limit: Some(200), cursor }).await
	};
	Ok(guild.every(PATIENCE, read).await?.into_iter().map(|connection| connection.workspace_id).collect())
}

/// Guild tells the name only if the runner signs in as a member.
fn named(workspace: &WorkspaceId, me: &Me) -> String {
	match me.memberships.iter().find(|membership| membership.workspace_id == *workspace) {
		Some(known) => format!("{workspace} ({})", known.workspace_name),
		None => workspace.to_string(),
	}
}

fn only<T>(mut found: Vec<T>, names: Vec<String>, what: &str, none: impl Fn() -> String) -> Result<T, Failure> {
	match found.len() {
		0 => Err(none().into()),
		1 => Ok(found.remove(0)),
		_ => Err(format!("name the {what} in the settings, because there are several: {}", names.join("; ")).into()),
	}
}

/// Guild accepts no other owner in a `private` runtime.
fn usual_owner(runtime: &Runtime) -> NewAgentOwner {
	// Guild tells a runtime who owns it.
	match (runtime.visibility, &runtime.owner_subject) {
		(RuntimeVisibility::Private, Some(owner)) => NewAgentOwner::Person(owner.clone()),
		_ => NewAgentOwner::Workspace,
	}
}
