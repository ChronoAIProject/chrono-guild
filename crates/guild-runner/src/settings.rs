//! The settings file. It alone decides what an agent may do on this machine.

use std::{
	collections::BTreeMap,
	fs,
	path::{Path, PathBuf},
};

use guild_client::contract::{
	contracts::CHECK_REPORTS,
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
	Commands,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
	pub run: Vec<String>,
	pub folder: Option<PathBuf>,
	#[serde(default)]
	pub checkout: Checkout,
	#[serde(default = "hour")]
	pub timeout_seconds: u64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Checkout {
	#[default]
	Runner,
	Command,
}

fn hour() -> u64 {
	3600
}

pub fn command_name(name: &str) -> bool {
	(1..=56).contains(&name.len()) && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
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
	#[serde(default)]
	pub commands: BTreeMap<String, Command>,
	pub model: Option<String>,
	/// Whether the workspace sees the name of the model, on the agent and on its work.
	#[serde(default)]
	pub show_model: bool,
	#[serde(default)]
	pub access: Access,
	/// Whether the program also gets what the user of this machine set up for themselves. Otherwise the agent is
	/// the same on every machine.
	pub personal_settings: Option<bool>,
	/// Told to the program in addition to the work.
	pub instructions: Option<String>,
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
	pub arguments: Option<Vec<String>>,
	/// Arguments that the program always gets, because it finds no model without them.
	pub sign_in_arguments: Option<Vec<String>>,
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
			let folders = agent.commands.values_mut().map(|command| &mut command.folder);
			for path in [&mut agent.repository, &mut agent.skills].into_iter().chain(folders).flatten() {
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
			if agent.program == Program::Commands {
				for (name, set) in [
					("model", agent.model.is_some()),
					("arguments", agent.arguments.is_some()),
					("sign_in_arguments", agent.sign_in_arguments.is_some()),
					("skills", agent.skills.is_some()),
					("personal_settings", agent.personal_settings.is_some()),
					("instructions", agent.instructions.is_some()),
				] {
					if set {
						return Err(format!("the commands agent `{}` does not take `{name}`", agent.id).into());
					}
				}
				if agent.commands.is_empty() {
					return Err(format!("the agent `{}` needs at least one command", agent.id).into());
				}
				if agent.commands.len() > 50 {
					return Err(format!("the agent `{}` can have at most 50 commands", agent.id).into());
				}
				for (name, command) in &agent.commands {
					if let Some(path) = &command.folder {
						if command.checkout == Checkout::Runner && agent.repository.is_none() {
							return Err(format!(
								"Set `repository` for agent `{}` to use `folder` with runner checkout for `{name}`.",
								agent.id
							)
							.into());
						}
						if !path.is_dir() {
							return Err(format!("the folder of `{name}` is not a directory").into());
						}
					}
					if !command_name(name) {
						return Err("a command name needs 1 to 56 letters A-Z or a-z, digits, _, . or -".into());
					}
					if command.run.first().is_none_or(String::is_empty)
						|| command.run.iter().any(|arg| arg.contains('\0'))
					{
						return Err(format!("`{name}` needs a program in `run` and no NUL in its arguments").into());
					}
					if !(1..=86400).contains(&command.timeout_seconds) {
						return Err(format!("`{name}` needs `timeout_seconds` from 1 to 86400").into());
					}
				}
			} else if !agent.commands.is_empty() {
				return Err(format!("the agent `{}` needs program = \"commands\" to list commands", agent.id).into());
			}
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
		let mut supports = vec![EXPECTED_VALUES.into()];
		if self.program == Program::Commands {
			supports.extend(["commands".into(), CHECK_REPORTS.into()]);
		}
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
			capabilities: self.commands.keys().map(|name| format!("command:{name}")).collect(),
			supports,
			skills: vec![],
			resources: vec![],
			extensions: Default::default(),
		}
	}
}
