//! What must survive the end of this process, as small files.

use std::{
	collections::BTreeSet,
	ffi::OsString,
	fs, io,
	io::Write,
	os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
	path::{Path, PathBuf},
	time::{Duration, Instant},
};

use guild_client::{
	Held,
	contract::{common::Usage, event::Event, ids::*, work::Briefing},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{guild::random, process::Mark, tools::Decision};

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
	/// The last sum over the whole session that the program named, also in earlier runs. Only Codex names one.
	#[serde(default)]
	pub session_used: Option<Usage>,
	/// The last number in the log.
	pub logged: u64,
	/// By all its processes.
	pub used: Usage,
}

/// What a session had used when its program ended. It is here and not in Guild, because the session is here too, and a
/// run can end without a last word to Guild. A run writes it only once its program has ended outside a turn, all that it
/// said was read, and no other process can go on with the run. So there is none of a run that ended in a crash or in the
/// middle of a turn, because its program can have used more.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Sum {
	pub session: String,
	pub used: Usage,
	/// The last run in the session, and its own part by then.
	pub run: RunId,
	pub run_used: Usage,
}

/// A program that the last runner was about to start holds its lock too, until it runs.
const LAST_RUNNER: Duration = Duration::from_secs(3);

#[derive(Clone, Debug)]
pub struct Folder(PathBuf);

impl Folder {
	/// Fails if another process uses the folder.
	pub fn open(path: &Path) -> io::Result<(Self, fs::File)> {
		private(path)?;
		for part in ["events", "runs", "decisions", "outbox", "processes", "start", "sums", "work"] {
			private(&path.join(part))?;
		}
		let (lock, begun) = (fs::File::create(path.join("lock"))?, Instant::now());
		while let Err(error) = lock.try_lock() {
			match error {
				fs::TryLockError::Error(error) => return Err(error),
				fs::TryLockError::WouldBlock if begun.elapsed() > LAST_RUNNER => {
					return Err(io::Error::other(format!("another runner uses {}", path.display())));
				}
				fs::TryLockError::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
			}
		}
		// What an earlier process did not finish writing.
		for part in ["events", "runs", "decisions", "processes", "sums"] {
			for entry in fs::read_dir(path.join(part))? {
				let file = entry?.path();
				if file.extension().is_some_and(|extension| extension == "new") {
					match remove(&file) {
						// Work goes on without a new sum.
						Err(error) if part == "sums" => {
							tracing::warn!(path = %file.display(), %error, "this file cannot be removed");
						}
						removed => removed?,
					}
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

	/// What one program is started with.
	pub fn start(&self, tag: &str) -> PathBuf {
		self.0.join("start").join(tag)
	}

	/// The same for programs of an earlier process, which have ended.
	pub fn drop_starts(&self) -> io::Result<()> {
		for entry in fs::read_dir(self.0.join("start"))? {
			drop_all(&entry?.path());
		}
		Ok(())
	}

	/// For an agent that only looks at the work.
	pub fn look(&self, ask: &AskId) -> PathBuf {
		self.0.join("work").join(ask.as_str())
	}

	/// Work items that have a folder or a sum. A sum can be left without a folder after a crash or an older runner.
	pub fn works(&self) -> io::Result<BTreeSet<WorkItemId>> {
		let id = |name: OsString| name.to_str()?.split('.').next()?.to_owned().try_into().ok();
		let sums = fs::read_dir(self.0.join("sums"))?.filter_map(|entry| Some(entry.ok()?.file_name()));
		Ok(self.names()?.into_iter().chain(sums).filter_map(id).collect())
	}

	pub fn has_sum(&self, item: &WorkItemId, agent: &AgentId) -> bool {
		self.sum_file(item, agent).exists()
	}

	/// Whether this is the folder of an agent, for its work or to look.
	pub fn is_work(&self, path: &Path) -> bool {
		let ours = |parent: &Path| parent.canonicalize().ok() == self.0.join("work").canonicalize().ok();
		path.parent().is_some_and(ours)
	}

	/// Folders of agents that only looked, and those that were set aside, when an earlier process died.
	pub fn drop_looks(&self) -> io::Result<()> {
		let goes = |name: &str| name.starts_with(ASIDE) || AskId::try_from(name.to_owned()).is_ok();
		for name in self.names()? {
			if name.to_str().is_some_and(goes) {
				drop_all(&self.0.join("work").join(name));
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

	/// Its file does not come back after a power cut.
	pub fn done_run(&self, run: &RunId) -> io::Result<()> {
		self.done_decision(run)?;
		remove(&self.run(run))?;
		fs::File::open(self.0.join("runs"))?.sync_all()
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

	pub fn put_sum(&self, item: &WorkItemId, agent: &AgentId, sum: &Sum) -> io::Result<()> {
		put(&self.sum_file(item, agent), sum)
	}

	/// None also if it cannot be read, because the program can say it.
	pub fn sum(&self, item: &WorkItemId, agent: &AgentId) -> Option<Sum> {
		serde_json::from_slice(&fs::read(self.sum_file(item, agent)).ok()?).ok()
	}

	fn sum_file(&self, item: &WorkItemId, agent: &AgentId) -> PathBuf {
		self.0.join("sums").join(format!("{item}.{agent}.json"))
	}

	/// Of every agent that worked on it.
	pub fn drop_sums(&self, item: &WorkItemId) -> io::Result<()> {
		for entry in fs::read_dir(self.0.join("sums"))? {
			let path = entry?.path();
			let name = path.file_name().and_then(|name| name.to_str());
			if name.and_then(|name| name.split('.').next()) == Some(item.as_str()) {
				remove(&path)?;
			}
		}
		Ok(())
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

/// Makes a folder that only this user can look into. An older version may have made it for everyone.
pub fn private(path: &Path) -> io::Result<()> {
	fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
	let open = fs::metadata(path)?.permissions().mode() & 0o077 != 0;
	// The folder of the settings can be a volume that belongs to somebody else.
	if open && let Err(error) = fs::set_permissions(path, fs::Permissions::from_mode(0o700)) {
		tracing::warn!(%error, path = %path.display(), "other users of this machine may look into this folder");
	}
	Ok(())
}

const ASIDE: &str = "aside-";

/// Gives a folder another name beside its old one, so that it can be deleted. To delete takes time and can fail in the
/// middle, and nobody may take the rest for what an agent did. None if there is no folder.
pub fn set_aside(path: &Path) -> io::Result<Option<PathBuf>> {
	let aside = path.with_file_name(format!("{ASIDE}{}", random()));
	match fs::rename(path, &aside) {
		Ok(()) => Ok(Some(aside)),
		Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
		Err(error) => Err(error),
	}
}

/// What an agent left in there must not stop the runner, so a failure is only named.
pub fn drop_all(path: &Path) {
	if let Err(error) = fs::remove_dir_all(path).or_else(|_| {
		unlock(path);
		fs::remove_dir_all(path)
	}) && error.kind() != io::ErrorKind::NotFound
	{
		tracing::warn!(%error, path = %path.display(), "this folder cannot be removed");
	}
}

/// Folders that may not be changed keep what is in them. Go makes its modules like that.
fn unlock(path: &Path) {
	if fs::symlink_metadata(path).is_ok_and(|about| about.is_dir()) {
		let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
		for entry in fs::read_dir(path).into_iter().flatten().flatten() {
			unlock(&entry.path());
		}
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
	fn a_folder_has_one_runner_and_the_next_one_waits_a_moment() {
		let path = std::env::temp_dir().join(format!("guild-runner-lock-{}", crate::guild::random()));
		let (_folder, lock) = Folder::open(&path).unwrap();
		let refused = Folder::open(&path).unwrap_err().to_string();
		assert!(refused.starts_with("another runner uses "), "{refused}");
		let last = std::thread::spawn(move || {
			std::thread::sleep(Duration::from_millis(300));
			drop(lock);
		});
		Folder::open(&path).unwrap();
		last.join().unwrap();
		fs::remove_dir_all(path).unwrap();
	}

	#[test]
	fn only_this_user_can_look_into_the_folder_and_old_starts_go() {
		let path = std::env::temp_dir().join(format!("guild-runner-state-{}", crate::guild::random()));
		let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
		// As an older version made them.
		fs::create_dir_all(path.join("work")).unwrap();
		for old in [&path, &path.join("work")] {
			fs::set_permissions(old, fs::Permissions::from_mode(0o755)).unwrap();
		}
		let (folder, _lock) = Folder::open(&path).unwrap();
		assert_eq!(mode(&path), 0o700);
		for part in fs::read_dir(&path).unwrap().map(|part| part.unwrap()).filter(|part| part.path().is_dir()) {
			assert_eq!(mode(&part.path()), 0o700, "{}", part.path().display());
		}

		let (first, kept) = (folder.start("first"), path.join("kept"));
		let locked = first.join("tmp/module");
		fs::create_dir_all(&locked).unwrap();
		fs::create_dir(&kept).unwrap();
		fs::write(kept.join("file"), "x").unwrap();
		fs::write(locked.join("file"), "x").unwrap();
		std::os::unix::fs::symlink(&kept, first.join("tmp/link")).unwrap();
		fs::set_permissions(&kept, fs::Permissions::from_mode(0o500)).unwrap();
		fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
		folder.drop_starts().unwrap();
		assert_eq!(fs::read_dir(path.join("start")).unwrap().count(), 0);
		assert_eq!((mode(&kept), kept.join("file").exists()), (0o500, true), "it went through the link");
		fs::set_permissions(&kept, fs::Permissions::from_mode(0o700)).unwrap();
		fs::remove_dir_all(path).unwrap();
	}

	#[test]
	fn a_sum_goes_with_the_work() {
		let path = std::env::temp_dir().join(format!("guild-runner-sums-{}", crate::guild::random()));
		let (folder, _lock) = Folder::open(&path).unwrap();
		let item = |last: char| WorkItemId::try_from(format!("wrk_01k6z0000000000000000000a{last}")).unwrap();
		let agent = AgentId::try_from("agt_01k6z0000000000000000000aa".to_owned()).unwrap();
		let used = Usage { input_tokens: 100, output_tokens: 10, spend_micros: 0 };
		let run: RunId = "run_01k6z0000000000000000000aa".to_owned().try_into().unwrap();
		let sum = |session: &str| Sum { session: session.into(), used, run: run.clone(), run_used: used };
		folder.put_sum(&item('a'), &agent, &sum("one")).unwrap();
		folder.put_sum(&item('b'), &agent, &sum("two")).unwrap();
		let kept = |last| folder.sum(&item(last), &agent);
		assert_eq!([kept('a'), kept('b')], [Some(sum("one")), Some(sum("two"))]);
		folder.drop_sums(&item('a')).unwrap();
		assert_eq!([kept('a'), kept('b')], [None, Some(sum("two"))]);
		fs::remove_dir_all(path).unwrap();
	}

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
