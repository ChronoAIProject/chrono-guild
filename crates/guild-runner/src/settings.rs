//! The settings file. It alone decides what an agent may do on this machine.

use std::{
	fs,
	path::{Path, PathBuf},
};

use guild_client::contract::{
	ids::{RuntimeId, WorkspaceId},
	runtime::{AgentAccess, NewAgentOwner, PutAgent},
	values::EXPECTED_VALUES,
};
use serde::{Deserialize, Serialize};

pub type Failure = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
	/// The address of Guild.
	pub url: String,
	/// Without one, the runner looks for the only runtime that signs in as it does.
	pub runtime: Option<RuntimeId>,
	/// Prints an access token for the runtime's `principal`. It runs again before the token ends.
	#[serde(default)]
	pub token_command: Vec<String>,
	/// Where a person signs in, in place of `token_command`.
	pub nyxid: Option<Nyxid>,
	/// For everything that must survive a restart, and for the worktrees.
	pub folder: PathBuf,
	/// Until Guild gives the work to someone else when this machine is gone.
	#[serde(default = "lease")]
	pub lease_seconds: u32,
	#[serde(default)]
	pub programs: Programs,
	pub agents: Vec<Agent>,
	/// Of this file.
	#[serde(skip)]
	pub path: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "Written")]
pub struct Nyxid {
	/// The address of NyxID, which its tokens name as their issuer.
	pub issuer: String,
	/// More names of the same NyxID in its tokens. A sign-in on the disk counts whatever they are.
	#[serde(skip)]
	pub aliases: Vec<String>,
	/// The id of the runner's client there.
	pub client: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
	issuer: Issuer,
	client: String,
}

#[derive(Deserialize)]
#[serde(untagged, expecting = "`issuer` is the address of NyxID, or a list of its names that begins with it")]
enum Issuer {
	One(String),
	Several(Vec<String>),
}

impl TryFrom<Written> for Nyxid {
	type Error = &'static str;

	fn try_from(Written { issuer, client }: Written) -> Result<Self, Self::Error> {
		let mut names = match issuer {
			Issuer::One(name) => vec![name],
			Issuer::Several(names) => names,
		};
		if names.is_empty() {
			return Err("`issuer` needs the address of NyxID");
		}
		if names.iter().any(String::is_empty) {
			return Err("a name in `issuer` must not be empty");
		}
		Ok(Self { issuer: names.remove(0), aliases: names, client })
	}
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Programs {
	pub claude: PathBuf,
	pub codex: PathBuf,
}

impl Default for Programs {
	fn default() -> Self {
		Self { claude: "claude".into(), codex: "codex".into() }
	}
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Program {
	Claude,
	Codex,
}

/// What the program may do without asking. Nobody is there to ask.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Access {
	/// Look at files.
	Read,
	/// Change files in its folder. Codex can also run commands in its sandbox. Claude Code runs only
	/// those that need no permission or that `arguments` allow.
	#[default]
	Edit,
	/// Everything that the user of this machine may do.
	Full,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
	/// Without one, the runner takes the only workspace that the runtime is connected to.
	pub workspace: Option<WorkspaceId>,
	/// Your lasting id for the agent. Guild knows it by this id. Rule W15.
	pub id: String,
	pub name: String,
	#[serde(default)]
	pub description: String,
	/// The NyxID subject of the owner. Without one, the agent belongs to the owner of a `private` runtime, and
	/// otherwise to the workspace.
	pub owner: Option<String>,
	/// Who may give it work.
	pub offered_by: Option<AgentAccess>,
	pub program: Program,
	pub model: Option<String>,
	/// Whether the workspace sees the name of the model, on the agent and on its work.
	#[serde(default)]
	pub show_model: bool,
	#[serde(default)]
	pub access: Access,
	/// Whether the program also gets what the user of this machine set up for themselves. Otherwise the agent is
	/// the same on every machine.
	#[serde(default)]
	pub personal_settings: bool,
	/// Told to the program in addition to the work.
	#[serde(default)]
	pub instructions: String,
	/// Files and folders that its commands cannot read. Only Codex can hide something, with its sandbox.
	#[serde(default)]
	pub hidden: Vec<PathBuf>,
	/// The agent's own skills, with a folder for each one and a `SKILL.md` in it.
	pub skills: Option<PathBuf>,
	/// Each work item gets a worktree of its own. Without a repository it gets an empty folder.
	pub repository: Option<PathBuf>,
	/// Where a new branch starts.
	#[serde(default = "head")]
	pub base: String,
	#[serde(default = "one")]
	pub at_once: u32,
	/// More arguments for the program while it works. They can allow it more than to look, so it does not get them for
	/// a question.
	#[serde(default)]
	pub arguments: Vec<String>,
	/// Arguments that the program always gets, because it finds no model without them.
	#[serde(default)]
	pub sign_in_arguments: Vec<String>,
}

fn lease() -> u32 {
	120
}

fn head() -> String {
	"HEAD".into()
}

fn one() -> u32 {
	1
}

impl Settings {
	pub fn read(path: &Path) -> Result<Self, Failure> {
		let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
		let mut settings: Self = toml::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
		let beside = path.parent().unwrap_or(Path::new("."));
		settings.path = std::path::absolute(path)?;
		settings.folder = std::path::absolute(beside.join(&settings.folder))?;
		for agent in &mut settings.agents {
			for path in [&mut agent.repository, &mut agent.skills].into_iter().flatten().chain(&mut agent.hidden) {
				*path = std::path::absolute(beside.join(&*path))?;
			}
		}
		settings.check()?;
		Ok(settings)
	}

	fn check(&self) -> Result<(), Failure> {
		if !(30..=900).contains(&self.lease_seconds) {
			return Err("lease_seconds must be from 30 to 900".into());
		}
		if self.token_command.is_empty() == self.nyxid.is_none() {
			return Err("the settings need either `token_command` or `[nyxid]`".into());
		}
		if self.agents.is_empty() {
			return Err("there is no agent".into());
		}
		for agent in &self.agents {
			if agent.at_once == 0 {
				return Err(format!("the agent `{}` has at_once = 0", agent.id).into());
			}
			if agent.show_model && agent.model.as_ref().is_none_or(|model| !(1..=100).contains(&model.chars().count()))
			{
				return Err(
					format!("the agent `{}` has show_model, so `model` needs 1 to 100 characters", agent.id).into()
				);
			}
			if let Some(repository) = &agent.repository
				&& !repository.join(".git").exists()
			{
				return Err(format!("{} is not a Git repository", repository.display()).into());
			}
			if !agent.hidden.is_empty() && (agent.program != Program::Codex || agent.access == Access::Full) {
				let why = "has `hidden`, which needs the sandbox of Codex and `access` = \"read\" or \"edit\"";
				return Err(format!("the agent `{}` {why}", agent.id).into());
			}
			if let Some(path) = agent.hidden.iter().find(|path| !path.exists()) {
				return Err(format!("the agent `{}` hides {}, which does not exist", agent.id, path.display()).into());
			}
			if let Some(skills) = agent.skills.as_ref().filter(|skills| !skills.is_dir()) {
				return Err(
					format!("the agent `{}` has skills in {}, which is no folder", agent.id, skills.display()).into()
				);
			}
		}
		Ok(())
	}
}

impl Agent {
	/// The model, if others may know it.
	pub fn shown_model(&self) -> Option<String> {
		self.model.clone().filter(|_| self.show_model)
	}

	pub fn registration(&self, usual_owner: &NewAgentOwner) -> PutAgent {
		PutAgent {
			name: self.name.clone(),
			description: self.description.clone(),
			model: self.shown_model(),
			owner: self.owner.clone().map_or_else(|| usual_owner.clone(), NewAgentOwner::Person),
			access: self.offered_by,
			state: None,
			takes_work: None,
			scopes: None,
			max_concurrent_runs: Some(self.at_once),
			capabilities: vec![],
			supports: vec![EXPECTED_VALUES.into()],
			skills: vec![],
			resources: vec![],
			extensions: Default::default(),
		}
	}
}
