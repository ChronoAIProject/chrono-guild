//! What must survive the end of this process, as small files.

use std::{
	collections::BTreeSet,
	ffi::OsString,
	fs, io,
	io::Write,
	os::unix::fs::OpenOptionsExt,
	path::{Path, PathBuf},
};

use guild_client::{
	Held,
	contract::{common::Usage, event::Event, ids::*, work::Briefing},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{process::Mark, tools::Decision};

/// A run that this machine holds.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
	pub agent: AgentId,
	pub held: Held,
	pub work_item: WorkItemId,
	/// What the claim brought, so that a program can be told its work again. Runs of older versions have none.
	#[serde(default)]
	pub briefing: Option<Briefing>,
	/// Of the program, so that it can go on.
	pub session: Option<String>,
	/// The last number in the log.
	pub logged: u64,
	/// By processes that have ended.
	pub used: Usage,
}

#[derive(Clone, Debug)]
pub struct Folder(PathBuf);

impl Folder {
	/// Fails if another process uses the folder.
	pub fn open(path: &Path) -> io::Result<(Self, fs::File)> {
		for part in ["events", "runs", "decisions", "outbox", "processes", "work"] {
			fs::create_dir_all(path.join(part))?;
		}
		let lock = fs::File::create(path.join("lock"))?;
		lock.try_lock().map_err(|_| io::Error::other(format!("another runner uses {}", path.display())))?;
		// What an earlier process did not finish writing.
		for part in ["events", "runs", "decisions", "processes"] {
			for entry in fs::read_dir(path.join(part))? {
				let file = entry?.path();
				if file.extension().is_some_and(|extension| extension == "new") {
					remove(&file)?;
				}
			}
		}
		Ok((Self(path.into()), lock))
	}

	pub fn outbox(&self) -> PathBuf {
		self.0.join("outbox")
	}

	/// Of one work item in one repository. Agents with other repositories have folders of their own.
	pub fn work(&self, item: &WorkItemId, repository: Option<&Path>) -> PathBuf {
		let name = repository.map(|path| path.as_os_str().as_encoded_bytes()).unwrap_or_default();
		// FNV-1a. It must be the same after an update of this program.
		let hash = name
			.iter()
			.fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3));
		self.0.join("work").join(format!("{item}.{hash:016x}"))
	}

	/// What Codex keeps for one agent.
	pub fn codex(&self, agent: &AgentId) -> PathBuf {
		self.0.join("codex").join(agent.as_str())
	}

	/// For an agent that only looks at the work.
	pub fn look(&self, ask: &AskId) -> PathBuf {
		self.0.join("work").join(ask.as_str())
	}

	/// Work items that have a folder.
	pub fn works(&self) -> io::Result<BTreeSet<WorkItemId>> {
		let id = |name: OsString| name.to_str()?.split('.').next()?.to_owned().try_into().ok();
		Ok(self.names()?.into_iter().filter_map(id).collect())
	}

	/// Whether this is the folder of an agent that only looks.
	pub fn is_look(&self, path: &Path) -> bool {
		let ours = |parent: &Path| parent.canonicalize().ok() == self.0.join("work").canonicalize().ok();
		let name = path.file_name().and_then(|name| name.to_str());
		path.parent().is_some_and(ours) && name.is_some_and(|name| AskId::try_from(name.to_owned()).is_ok())
	}

	/// Folders of agents that only looked, when an earlier process died.
	pub fn drop_looks(&self) -> io::Result<()> {
		for name in self.names()? {
			if name.to_str().is_some_and(|name| AskId::try_from(name.to_owned()).is_ok()) {
				fs::remove_dir_all(self.0.join("work").join(name))?;
			}
		}
		Ok(())
	}

	fn names(&self) -> io::Result<Vec<OsString>> {
		fs::read_dir(self.0.join("work"))?.map(|entry| Ok(entry?.file_name())).collect()
	}

	/// A program that this process started, until everything of it has ended.
	pub fn put_process(&self, mark: &Mark) -> io::Result<()> {
		put(&self.process(mark), mark)
	}

	pub fn done_process(&self, mark: &Mark) -> io::Result<()> {
		remove(&self.process(mark))
	}

	pub fn processes(&self) -> io::Result<Vec<Mark>> {
		self.all("processes")
	}

	pub fn put_event(&self, event: &Event) -> io::Result<()> {
		put(&self.event(&event.id), event)
	}

	pub fn done_event(&self, event: &EventId) -> io::Result<()> {
		remove(&self.event(event))
	}

	/// Events that an earlier process stored and did not finish, in their order.
	pub fn events(&self) -> io::Result<Vec<Event>> {
		let mut events: Vec<Event> = self.all("events")?;
		events.sort_by_key(|event| event.sequence.get());
		Ok(events)
	}

	pub fn put_run(&self, run: &Run) -> io::Result<()> {
		put(&self.run(&run.held.run_id), run)
	}

	pub fn done_run(&self, run: &RunId) -> io::Result<()> {
		self.done_decision(run)?;
		remove(&self.run(run))
	}

	/// How the agent of a run wants to end it, until Guild has heard it.
	pub fn put_decision(&self, run: &RunId, decision: &Decision) -> io::Result<()> {
		put(&self.decision_of(run), decision)
	}

	/// None also if it cannot be read, because the agent can decide again.
	pub fn decision(&self, run: &RunId) -> Option<Decision> {
		let text = fs::read(self.decision_of(run)).ok()?;
		serde_json::from_slice(&text)
			.inspect_err(|error| tracing::warn!(%run, %error, "what the agent decided cannot be read"))
			.ok()
	}

	pub fn done_decision(&self, run: &RunId) -> io::Result<()> {
		remove(&self.decision_of(run))
	}

	pub fn runs(&self) -> io::Result<Vec<Run>> {
		self.all("runs")
	}

	fn process(&self, mark: &Mark) -> PathBuf {
		self.0.join("processes").join(format!("{}.json", mark.tag))
	}

	fn event(&self, id: &EventId) -> PathBuf {
		self.0.join("events").join(format!("{id}.json"))
	}

	fn decision_of(&self, run: &RunId) -> PathBuf {
		self.0.join("decisions").join(format!("{run}.json"))
	}

	fn run(&self, id: &RunId) -> PathBuf {
		self.0.join("runs").join(format!("{id}.json"))
	}

	fn all<T: DeserializeOwned>(&self, part: &str) -> io::Result<Vec<T>> {
		let mut found = vec![];
		for entry in fs::read_dir(self.0.join(part))? {
			let path = entry?.path();
			if path.extension().is_some_and(|extension| extension == "json") {
				match serde_json::from_slice(&fs::read(&path)?) {
					Ok(value) => found.push(value),
					Err(error) => tracing::warn!(path = %path.display(), %error, "this file cannot be read"),
				}
			}
		}
		Ok(found)
	}
}

/// The file is there in full or not at all, also after a power cut. Only this user can read it.
pub fn put(path: &Path, value: &impl Serialize) -> io::Result<()> {
	let new = path.with_extension("new");
	let mut file = fs::File::options().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
	file.write_all(&serde_json::to_vec(value)?)?;
	file.sync_all()?;
	fs::rename(&new, path)?;
	fs::File::open(path.parent().expect("it is in a folder"))?.sync_all()
}

pub fn remove(path: &Path) -> io::Result<()> {
	match fs::remove_file(path) {
		Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
		_ => Ok(()),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_decision_stays_until_the_run_is_done() {
		let path = std::env::temp_dir().join(format!("guild-runner-state-{}", std::process::id()));
		let (folder, _lock) = Folder::open(&path).unwrap();
		let run: RunId = serde_json::from_value("run_01k6z0000000000000000000aa".into()).unwrap();
		let values = serde_json::json!({ "made": 1 }).as_object().cloned();
		let decision = Decision::Finish { summary: "Done".into(), values };
		assert_eq!(folder.decision(&run), None);
		folder.put_decision(&run, &decision).unwrap();
		assert_eq!(folder.decision(&run), Some(decision.clone()));
		fs::write(folder.decision_of(&run), "{ half").unwrap();
		assert_eq!(folder.decision(&run), None);
		folder.put_decision(&run, &decision).unwrap();
		folder.done_run(&run).unwrap();
		assert_eq!(folder.decision(&run), None);
		fs::remove_dir_all(path).unwrap();
	}
}
