//! Where the runner works. Guild knows what the settings leave out.

use std::{collections::BTreeSet, time::Duration};

use guild_client::{
	Client,
	contract::{
		common::PageQuery,
		ids::{RuntimeId, WorkspaceId},
		org::Lifecycle,
		runtime::{NewAgentOwner, PutAgent, Runtime, RuntimeVisibility},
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
			place.agents.push(Registration { workspace, agent: agent.registration(&owner) });
		}
		Ok(place)
	}
}

async fn runtime(guild: &Guild, id: &RuntimeId) -> Result<Runtime, Failure> {
	guild.settle(PATIENCE, |c: Client| async move { c.get_runtime(id).await }).await
}

/// The one that signs in as this runner does.
async fn only_runtime(guild: &Guild) -> Result<Runtime, Failure> {
	let me = guild.settle(PATIENCE, |c: Client| async move { c.get_me().await }).await?;
	let mut mine = vec![];
	for id in &me.runtimes {
		let runtime = runtime(guild, id).await?;
		if runtime.principal == me.subject && runtime.state == Lifecycle::Active {
			mine.push(runtime);
		}
	}
	let names = mine.iter().map(|runtime| format!("{} ({})", runtime.id, runtime.name)).collect();
	only(mine, names, "runtime", || {
		format!("no runtime has the principal `{}`, so a person must create one with createRuntime", me.subject)
	})
}

async fn only_workspace(guild: &Guild, runtime: &RuntimeId) -> Result<WorkspaceId, Failure> {
	let query = &PageQuery { limit: Some(200), cursor: None };
	let read = |c: Client| async move { c.list_runtime_connections(runtime, query).await };
	let connected: Vec<_> =
		guild.settle(PATIENCE, read).await?.items.into_iter().map(|connection| connection.workspace_id).collect();
	let names = connected.iter().map(WorkspaceId::to_string).collect();
	only(connected, names, "workspace", || {
		format!("{runtime} is connected to no workspace, so an admin of one must connect it with putConnection")
	})
}

fn only<T>(mut found: Vec<T>, names: Vec<String>, what: &str, none: impl Fn() -> String) -> Result<T, Failure> {
	match found.len() {
		0 => Err(none().into()),
		1 => Ok(found.remove(0)),
		_ => Err(format!("name the {what} in the settings, because there are several: {}", names.join(", ")).into()),
	}
}

/// Guild accepts no other owner in a `private` runtime.
fn usual_owner(runtime: &Runtime) -> NewAgentOwner {
	match runtime.visibility {
		RuntimeVisibility::Private => NewAgentOwner::Person(runtime.owner_subject.clone()),
		RuntimeVisibility::Public | RuntimeVisibility::Unknown => NewAgentOwner::Workspace,
	}
}
