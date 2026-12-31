//! Starts a program with everything that it starts itself, and stops all of it.

use std::{
	collections::{HashMap, HashSet},
	io,
	path::{Path, PathBuf},
	process::Stdio,
};

use rustix::process::{Pid, Signal, kill_process};
use serde::{Deserialize, Serialize};
use tokio::process::{Child, Command};

/// What finds a program and everything that it starts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mark {
	/// Missing from before the program starts until its number is known.
	#[serde(flatten)]
	first: Option<First>,
	/// Where the program works. Commands that outlive it are found by this.
	folder: PathBuf,
	/// An owner's folder may also contain unrelated processes.
	#[serde(default)]
	shared: bool,
	/// A word in the environment of the program and of all that it starts, for commands that left the folder.
	pub tag: String,
}

/// Tells a process from a later one with the same number.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct First {
	pid: i32,
	started: String,
}

/// The variable with that word.
pub const TAG: &str = "GUILD_RUNNER_PROGRAM";
pub const COMMAND_TAG: &str = "RUNNER_COMMAND";

struct Seen {
	parent: i32,
	started: String,
	name: String,
}

async fn read(program: &str, words: &[&str]) -> io::Result<String> {
	let mut command = Command::new(program);
	let output = command.args(words).env("LC_ALL", "C").stdin(Stdio::null()).output().await?;
	Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn list() -> io::Result<HashMap<i32, Seen>> {
	if cfg!(target_os = "linux") {
		// The start in ticks since the machine started. What `ps` says moves with the clock.
		let one = |entry: io::Result<std::fs::DirEntry>| {
			let entry = entry.ok()?;
			let pid = entry.file_name().to_str()?.parse().ok()?;
			Some((pid, parse(&std::fs::read_to_string(entry.path().join("stat")).ok()?)?))
		};
		return Ok(std::fs::read_dir("/proc")?.filter_map(one).collect());
	}
	let text = read("ps", &["-axo", "pid=,ppid=,lstart=,comm="]).await?;
	let line = |line: &str| {
		let mut words = line.split_whitespace();
		let (pid, parent) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
		let started = words.by_ref().take(5).collect::<Vec<_>>().join(" ");
		Some((pid, Seen { parent, started, name: words.collect::<Vec<_>>().join(" ") }))
	};
	let all: HashMap<_, _> = text.lines().filter_map(line).collect();
	if all.is_empty() { Err(io::Error::other("ps did not work")) } else { Ok(all) }
}

/// Reads `/proc/<pid>/stat`. The name can hold spaces and brackets.
fn parse(stat: &str) -> Option<Seen> {
	let (front, rest) = stat.rsplit_once(')')?;
	let words: Vec<&str> = rest.split_whitespace().collect();
	let (parent, started) = (words.get(1)?.parse().ok()?, (*words.get(19)?).to_owned());
	Some(Seen { parent, started, name: front.split_once('(')?.1.to_owned() })
}

/// Processes that work in this folder.
async fn inside(folder: &Path) -> io::Result<Vec<i32>> {
	let mut found = vec![];
	if cfg!(target_os = "linux") {
		for entry in std::fs::read_dir("/proc")? {
			let entry = entry?;
			if let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse().ok())
				&& std::fs::read_link(entry.path().join("cwd")).is_ok_and(|path| path.starts_with(folder))
			{
				found.push(pid);
			}
		}
		return Ok(found);
	}
	let user = rustix::process::getuid().as_raw().to_string();
	let mut pid: Option<i32> = None;
	for line in read("lsof", &["-a", "-d", "cwd", "-u", &user, "-Fpn"]).await?.lines() {
		match line.split_at_checked(1) {
			Some(("p", number)) => pid = number.parse().ok(),
			Some(("n", path)) if Path::new(path).starts_with(folder) => found.extend(pid),
			_ => {}
		}
	}
	Ok(found)
}

/// Processes with this word. macOS hides the environment of its own programs.
async fn tagged(tag: &str) -> io::Result<Vec<i32>> {
	let words = [TAG, COMMAND_TAG].map(|name| format!("{name}={tag}"));
	if cfg!(target_os = "linux") {
		let has = |entry: io::Result<std::fs::DirEntry>| {
			let entry = entry.ok()?;
			let environment = std::fs::read(entry.path().join("environ")).ok()?;
			environment
				.split(|byte| *byte == 0)
				.any(|one| words.iter().any(|word| one == word.as_bytes()))
				.then_some(())?;
			entry.file_name().to_str()?.parse().ok()
		};
		return Ok(std::fs::read_dir("/proc")?.filter_map(has).collect());
	}
	let all = read("ps", &["-axEwwo", "pid=,command="]).await?;
	let mine = all.lines().filter(|line| line.split_whitespace().any(|part| words.iter().any(|word| part == word)));
	Ok(mine.filter_map(|line| line.split_whitespace().next()?.parse().ok()).collect())
}

impl Mark {
	pub fn new(folder: &Path, tag: String) -> io::Result<Self> {
		Ok(Self { first: None, folder: folder.canonicalize()?, shared: false, tag })
	}

	pub async fn start(
		mut command: Command,
		known: &crate::state::Folder,
		folder: &Path,
		tag: String,
		shared: bool,
	) -> Result<(Child, Self), crate::settings::Failure> {
		command.current_dir(folder).kill_on_drop(true).process_group(0);
		// On the disk before it starts. If this program dies now, the next one must know what to end.
		let mut mark = Mark::new(folder, tag)?;
		mark.shared = shared;
		known.put_process(&mark)?;
		let mut child = match command.spawn() {
			Ok(child) => child,
			Err(error) => {
				known.done_process(&mark)?;
				return Err(format!("{:?}: {error}", command.as_std().get_program()).into());
			}
		};
		// A short-lived program can already be gone. Its pipes still hold what it said.
		if let Err(error) = mark.is(&child).await
			&& !matches!(child.try_wait(), Ok(Some(_)))
		{
			mark.kill().await?;
			known.done_process(&mark)?;
			return Err(error.into());
		}
		known.put_process(&mark)?;
		Ok((child, mark))
	}

	/// The program has started.
	pub async fn is(&mut self, child: &Child) -> io::Result<()> {
		let pid = child.id().ok_or_else(|| io::Error::other("the program has ended"))? as i32;
		let all = list().await?;
		let seen = all.get(&pid).ok_or_else(|| io::Error::other("the program has ended"))?;
		self.first = Some(First { pid, started: seen.started.clone() });
		Ok(())
	}

	/// Sends a signal to the program and to everything that it started. A program gives its commands
	/// process groups and sessions of their own, so the group of the first process is not enough.
	async fn signal(&self, signal: Signal) -> io::Result<usize> {
		let orphans = async { if self.shared { Ok(vec![]) } else { inside(&self.folder).await } };
		let (inside, tagged) = tokio::try_join!(orphans, tagged(&self.tag))?;
		let all = list().await?;
		let mut family = vec![];
		if let Some(First { pid, started }) = &self.first
			&& all.get(pid).is_some_and(|seen| seen.started == *started)
		{
			family.push(*pid);
		}
		family.extend(tagged);
		// Commands whose program is gone. The shell of a person who looks into the folder has a parent.
		family.extend(inside.into_iter().filter(|pid| {
			let parent = all.get(pid).map_or(0, |seen| seen.parent);
			parent == 1 || all.get(&parent).is_some_and(|parent| parent.name.ends_with("systemd"))
		}));
		let (mut seen, mut next) = (HashSet::new(), 0);
		while let Some(parent) = family.get(next).copied() {
			if seen.insert(parent) {
				family.extend(all.iter().filter(|(_, seen)| seen.parent == parent).map(|(pid, _)| *pid));
			}
			next += 1;
		}
		for pid in &seen {
			if let Some(pid) = Pid::from_raw(*pid) {
				// It may have ended since.
				let _ = kill_process(pid, signal);
			}
		}
		Ok(seen.len())
	}

	/// The program and what it started stand still. Twice, because one of them may just have started
	/// another.
	pub async fn freeze(&self) -> io::Result<()> {
		self.signal(Signal::STOP).await?;
		self.signal(Signal::STOP).await.map(drop)
	}

	pub async fn thaw(&self) -> io::Result<()> {
		self.signal(Signal::CONT).await.map(drop)
	}

	/// Frozen first, so that nothing starts anything new.
	pub async fn kill(&self) -> io::Result<()> {
		self.freeze().await?;
		self.signal(Signal::KILL).await.map(drop)
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::*;

	async fn grows(path: &Path) -> bool {
		let size = || std::fs::read(path).map_or(0, |text| text.len());
		let before = size();
		tokio::time::sleep(Duration::from_millis(700)).await;
		size() > before
	}

	#[test]
	fn a_name_with_brackets_is_read() {
		let stat = "42 (a) b (c) S 7 1 1 0 -1 4 0 0 0 0 0 0 0 0 20 0 1 0 987 0";
		let seen = parse(stat).unwrap();
		assert_eq!((seen.parent, &*seen.started, &*seen.name), (7, "987", "a) b (c"));
	}

	#[tokio::test]
	async fn a_whole_family_stops_goes_on_and_ends() {
		let folder = std::env::temp_dir().join(format!("guild-runner-{}", crate::guild::random()));
		std::fs::create_dir(&folder).unwrap();
		let beat = folder.join("beat");
		// The grandchild has a session of its own. It ends by itself after two minutes, also if this test is killed.
		let script = r#"perl -MPOSIX -e 'fork and wait, exit; POSIX::setsid(); for(1..2000){open F,">>","beat";print F "x";close F;select undef,undef,undef,0.05}' & wait"#;
		let start = |script: &str| {
			let mut command = Command::new("sh");
			command.args(["-c", script]).current_dir(&folder).env(TAG, "a-word").env("BEAT", &beat).spawn().unwrap()
		};
		let mark = async |child: &Child| {
			let mut mark = Mark::new(&folder, "a-word".into()).unwrap();
			mark.is(child).await.unwrap();
			mark
		};
		let mut child = start(script);
		let first = mark(&child).await;
		assert!(grows(&beat).await);
		first.freeze().await.unwrap();
		assert!(!grows(&beat).await);
		first.thaw().await.unwrap();
		assert!(grows(&beat).await);
		first.kill().await.unwrap();
		child.wait().await.unwrap();
		assert!(!grows(&beat).await);
		// Now the program dies first.
		let mut child = start(script);
		let second = mark(&child).await;
		assert!(grows(&beat).await);
		child.kill().await.unwrap();
		assert!(grows(&beat).await);
		second.kill().await.unwrap();
		assert!(!grows(&beat).await);
		// The runner died before it knew the number, so the program has no parent any more.
		let mut child = start(&format!("({script}) & exit 0"));
		child.wait().await.unwrap();
		assert!(grows(&beat).await);
		Mark::new(&folder, "a-word".into()).unwrap().kill().await.unwrap();
		assert!(!grows(&beat).await);
		// Now a command leaves the folder and its family.
		let away = r#"cd /; python3 -c 'import os,time
if os.fork(): os._exit(0)
os.setsid()
for _ in range(2000): open(os.environ["BEAT"],"a").write("x"); time.sleep(0.05)'; sleep 60"#;
		let mut child = start(away);
		let third = mark(&child).await;
		tokio::time::sleep(Duration::from_secs(1)).await;
		third.freeze().await.unwrap();
		assert!(!grows(&beat).await);
		third.thaw().await.unwrap();
		assert!(grows(&beat).await);
		third.kill().await.unwrap();
		child.wait().await.unwrap();
		assert!(!grows(&beat).await);
		// Another process may get the number. On macOS a start has whole seconds, so this names another one.
		let other =
			Mark { first: Some(First { pid: std::process::id() as i32, started: "at another time".into() }), ..first };
		assert_eq!(other.signal(Signal::KILL).await.unwrap(), 0);
		std::fs::remove_dir_all(folder).unwrap();
	}
}
