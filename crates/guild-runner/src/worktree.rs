//! A Git worktree for each work item, so that agents do not disturb each other.

use std::{
	collections::HashMap,
	ffi::OsStr,
	io::{ErrorKind, Read},
	os::unix::ffi::OsStrExt,
	path::{Path, PathBuf},
	process::{Output, Stdio},
	sync::{Arc, LazyLock},
	time::Duration,
};

use guild_client::contract::values::commit_id;
use rustix::fs::{Mode, OFlags, open};
use tokio::{
	io::AsyncWriteExt,
	process::Command,
	sync::{Mutex, OwnedMutexGuard},
};

use crate::{
	settings::{Checkout, Failure},
	state::{self, Folder},
};

const LONGEST_FETCH: Duration = Duration::from_secs(120);

/// Two changes to the worktrees of one repository at once can fail on Git's lock.
static REPOSITORIES: Locks = Locks::new();
static FETCHES: Locks = Locks::new();

/// One lock for each path.
pub struct Locks(LazyLock<std::sync::Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>>);

impl Locks {
	pub const fn new() -> Self {
		Self(LazyLock::new(Default::default))
	}

	pub async fn lock(&self, path: &Path) -> OwnedMutexGuard<()> {
		let lock = {
			let mut all = self.0.lock().expect("nobody panics while it is held");
			all.retain(|_, lock| Arc::strong_count(lock) > 1);
			all.entry(path.into()).or_default().clone()
		};
		lock.lock_owned().await
	}
}

#[derive(Clone)]
pub struct Worktree {
	pub path: PathBuf,
	repository: Option<PathBuf>,
	branch: String,
}

#[derive(Debug)]
pub struct WrongFolder;

impl std::fmt::Display for WrongFolder {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("The folder is not a working copy of the agent's repository")
	}
}

impl std::error::Error for WrongFolder {}

/// Both paths come from the repository's worktree list.
#[derive(Debug)]
pub struct WorkingCopy {
	place: PathBuf,
	folder: PathBuf,
}

impl WorkingCopy {
	fn check(&self) -> Result<(), WrongFolder> {
		// Git limits a gitfile to 1 MiB.
		const MAX_SIZE: u64 = 1 << 20;
		let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
		let file = open(self.folder.join(".git"), flags, Mode::empty()).map_err(|_| WrongFolder)?;
		let file = std::fs::File::from(file);
		if !file.metadata().map_err(|_| WrongFolder)?.is_file() {
			return Err(WrongFolder);
		}
		let mut link = String::new();
		let size = file.take(MAX_SIZE + 1).read_to_string(&mut link).map_err(|_| WrongFolder)?;
		if size as u64 > MAX_SIZE {
			return Err(WrongFolder);
		}
		let path = link.trim_end_matches(['\r', '\n']).strip_prefix("gitdir: ").ok_or(WrongFolder)?;
		if self.folder.join(path).canonicalize().map_err(|_| WrongFolder)? != self.place {
			return Err(WrongFolder);
		}
		Ok(())
	}

	fn command(&self, args: &[&str]) -> Command {
		let mut git = command(&self.folder, &[]);
		git.arg("--git-dir").arg(&self.place).arg("--work-tree").arg(&self.folder).args(args);
		git
	}
}

/// Where the work is.
#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
	pub name: String,
	pub commit: String,
}

fn command(folder: &Path, args: &[&str]) -> Command {
	let mut command = Command::new("git");
	// An agent could have written a hook, and hooks run with the rights of this program.
	command.args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", "-c", "commit.gpgSign=false"]);
	command.args(["-c", "submodule.recurse=false", "-c", "fetch.recurseSubmodules=false"]);
	command.arg("-C").arg(folder).args(args).stdin(Stdio::null()).env("GIT_TERMINAL_PROMPT", "0");
	// An id always stands for the object that has it.
	command.env("GIT_NO_REPLACE_OBJECTS", "1");
	command
}

async fn git(folder: &Path, args: &[&str]) -> Result<String, Failure> {
	Ok(String::from_utf8_lossy(&output(command(folder, args), args[0], &[]).await?.stdout).trim().to_owned())
}

async fn output(mut command: Command, name: &str, input: &[u8]) -> Result<Output, Failure> {
	if !input.is_empty() {
		command.stdin(Stdio::piped());
	}
	let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
	let input_ends = child.stdin.take();
	let write = async {
		if let Some(mut to) = input_ends {
			// If Git ends early, its status says why.
			let _ = to.write_all(input).await;
		}
	};
	let (output, ()) = tokio::join!(child.wait_with_output(), write);
	let output = output?;
	if !output.status.success() {
		return Err(format!("git {name}: {}", String::from_utf8_lossy(&output.stderr).trim()).into());
	}
	Ok(output)
}

/// The worktrees of a repository. Each has the place where the repository keeps its index and its `HEAD`,
/// and its folder, which may be away.
async fn worktrees(repository: &Path) -> Result<Vec<(PathBuf, PathBuf)>, Failure> {
	let common = git(repository, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).await?;
	let Ok(places) = std::fs::read_dir(Path::new(&common).join("worktrees")) else { return Ok(vec![]) };
	let folder = |place: PathBuf| {
		let link = std::fs::read_to_string(place.join("gitdir")).ok()?;
		let link = place.join(link.trim_end_matches(['\r', '\n']));
		if link.file_name()? != ".git" {
			return None;
		}
		let folder = link.parent()?.to_owned();
		Some((place, folder))
	};
	Ok(places.filter_map(|entry| folder(entry.ok()?.path())).collect())
}

/// Takes folders that are gone out of the repository, after an earlier process died in the middle of that. Work that
/// goes on gets its folder back.
pub async fn forget_gone(repository: &Path, folder: &Folder) -> Result<(), Failure> {
	let _alone = REPOSITORIES.lock(repository).await;
	for (_, path) in worktrees(repository).await? {
		if !path.exists() && folder.is_work(&path) {
			let path = path.to_str().ok_or("the folder's name is not text")?;
			git(repository, &["worktree", "remove", "--force", "--force", path]).await?;
		}
	}
	Ok(())
}

/// The path of a repository inside the folder, and what the index says about it.
type Inner<'a> = (&'a [u8], &'a [u8]);

/// The index without the repositories that are inside the folder, for a later `git add`. Also what brings
/// those back that were never checked out.
fn without_inner(index: &[u8]) -> (Vec<u8>, Vec<Inner<'_>>) {
	let (mut without, mut inner) = (vec![], vec![]);
	for line in index.split(|byte| *byte == 0).filter(|line| line.starts_with(b"160000 ")) {
		let Some(tab) = line.iter().position(|byte| *byte == b'\t') else { continue };
		let (what, path) = (&line[..tab], &line[tab + 1..]);
		let Some((known, stage)) = what.split_at_checked(what.len() - 2) else { continue };
		// Mode 0 takes the path out.
		without.extend([b"0 ", &known[b"160000 ".len()..], b"\t", path, b"\0"].concat());
		// Of a conflict, only our side.
		if stage == b" 0" || stage == b" 2" {
			inner.push((path, known));
		}
	}
	(without, inner)
}

/// The newest state of a branch of another repository, for as long as that takes and not longer.
async fn fetch(repository: &Path, base: &str) {
	let mut args = vec!["fetch", "--quiet"];
	if let Some((remote, branch)) = base.split_once('/')
		&& git(repository, &["remote", "get-url", remote]).await.is_ok()
	{
		args.push(remote);
		args.push(branch);
	} else {
		return;
	}
	let _alone = FETCHES.lock(repository).await;
	let mut command = command(repository, &args);
	let why = match tokio::time::timeout(LONGEST_FETCH, command.kill_on_drop(true).output()).await {
		Ok(Ok(output)) if output.status.success() => return,
		Ok(Ok(output)) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
		Ok(Err(error)) => error.to_string(),
		Err(_) => "it took too long".into(),
	};
	tracing::warn!(why, base, "the newest state could not be fetched, so an older one is used");
}

/// A check can give a final answer only for an id the repository says it does not have.
#[derive(Debug)]
pub struct FetchFailed;

impl std::fmt::Display for FetchFailed {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("Git could not fetch from the remote")
	}
}

impl std::error::Error for FetchFailed {}

async fn fetch_check(repository: &Path, remote: &str, object: Option<&str>) -> Result<(), FetchFailed> {
	let mut git = command(repository, &["fetch", "--quiet", "--", remote]);
	git.args(object).kill_on_drop(true).env("LC_ALL", "C").env("LANGUAGE", "C");
	let result =
		tokio::time::timeout(LONGEST_FETCH, git.output()).await.map_err(|_| FetchFailed)?.map_err(|_| FetchFailed)?;
	if result.status.success() {
		return Ok(());
	}
	if object.is_some_and(|id| missing_commit(id, &result.stderr)) {
		return Ok(());
	}
	Err(FetchFailed)
}

// Git has no distinct exit status for a missing object. Treat any other reply as temporary.
fn missing_commit(id: &str, error: &[u8]) -> bool {
	if !commit_id(id) {
		return false;
	}
	let replies = [
		format!("fatal: couldn't find remote ref {id}"),
		format!("fatal: remote error: upload-pack: not our ref {id}"),
		format!("fatal: git upload-pack: not our ref {id}"),
	];
	String::from_utf8_lossy(error).lines().any(|line| replies.iter().any(|reply| reply == line))
}

async fn has_commit(repository: &Path, id: &str) -> Result<bool, Failure> {
	let mut read = command(repository, &["cat-file", "--batch-check=%(objectname) %(objecttype)"]);
	read.env("GIT_NO_LAZY_FETCH", "1");
	let found = output(read, "cat-file", format!("{id}\n").as_bytes()).await?;
	Ok(String::from_utf8(found.stdout)?.trim() == format!("{id} commit"))
}

async fn find_commit(repository: &Path, base: &str, id: &str) -> Result<bool, Failure> {
	if has_commit(repository, id).await? {
		return Ok(true);
	}
	let remotes = git(repository, &["remote"]).await?;
	let Some(first) = remotes.lines().next() else { return Ok(false) };
	// A remote in the base takes precedence. Otherwise follow the current branch as Git does.
	let named = base.split_once('/').map(|(remote, _)| remote);
	let upstream = git(repository, &["rev-parse", "--symbolic-full-name", "@{upstream}"]).await.ok();
	let tracking = upstream
		.as_deref()
		.and_then(|name| name.strip_prefix("refs/remotes/")?.split_once('/'))
		.map(|(remote, _)| remote);
	let remote = [named, tracking, Some("origin")]
		.into_iter()
		.flatten()
		.find(|name| remotes.lines().any(|remote| remote == *name))
		.unwrap_or(first);
	let _alone = FETCHES.lock(repository).await;
	fetch_check(repository, remote, None).await?;
	if has_commit(repository, id).await? {
		return Ok(true);
	}
	// The commit may be named only by a review, outside the configured branches.
	fetch_check(repository, remote, Some(id)).await?;
	has_commit(repository, id).await
}

/// The agent may have left many files.
async fn delete(gone: Option<PathBuf>) -> Result<(), Failure> {
	let Some(gone) = gone else { return Ok(()) };
	Ok(tokio::task::spawn_blocking(move || state::drop_all(&gone)).await?)
}

impl Worktree {
	pub fn new(path: PathBuf, repository: Option<&Path>, item: &str) -> Self {
		Self { path, repository: repository.map(Into::into), branch: format!("guild/{item}") }
	}

	fn reference(&self) -> String {
		format!("refs/heads/{}", self.branch)
	}

	fn text(&self) -> Result<&str, Failure> {
		Ok(self.path.to_str().ok_or("the folder's name is not text")?)
	}

	/// Goes on in the folder of the work item if there is one.
	pub async fn open(&self, base: &str) -> Result<(), Failure> {
		let Some(repository) = &self.repository else { return Ok(tokio::fs::create_dir_all(&self.path).await?) };
		let known = async || git(repository, &["rev-parse", "--verify", "--quiet", &self.reference()]).await.is_ok();
		if !self.path.exists() && !known().await {
			fetch(repository, base).await;
		}
		let _alone = REPOSITORIES.lock(repository).await;
		// Git writes the index last. Without it, an earlier process died before all files were there.
		if self.place(repository).await?.is_some_and(|place| place.join("index").exists()) {
			return Ok(());
		}
		let path = self.text()?;
		// Only this one. The person's own worktrees may be on a disk that is away.
		let _ = self.remove(repository).await;
		if known().await {
			git(repository, &["worktree", "add", "--quiet", path, &self.branch]).await.map(drop)
		} else {
			git(repository, &["worktree", "add", "--quiet", "-b", &self.branch, path, base]).await.map(drop)
		}
	}

	/// Without a requested id, only the agent's repository can supply a base.
	pub async fn target(
		&self,
		base: &str,
		commit: Option<&str>,
		checkout: Checkout,
	) -> Result<Option<String>, Failure> {
		if checkout == Checkout::Command && commit.is_some() {
			return Ok(commit.map(str::to_owned));
		}
		let Some(repository) = &self.repository else {
			return Ok(None);
		};
		if let Some(id) = commit {
			return Ok(find_commit(repository, base, id).await?.then(|| id.to_owned()));
		}
		if checkout == Checkout::Runner
			&& let Some((remote, branch)) = base.split_once('/')
			&& git(repository, &["remote", "get-url", remote]).await.is_ok()
		{
			let _alone = FETCHES.lock(repository).await;
			fetch_check(repository, remote, Some(branch)).await?;
		}
		let id = git(repository, &["rev-parse", "--verify", &format!("{base}^{{commit}}")]).await?;
		Ok(Some(id))
	}

	/// Once Git starts making a folder, let it finish before removing that folder, even on loss of the run.
	pub async fn checkout(&self, target: Option<&str>, kept: bool) -> Result<Option<WorkingCopy>, Failure> {
		let (Some(repository), Some(id)) = (&self.repository, target) else {
			tokio::fs::create_dir_all(&self.path).await?;
			return Ok(None);
		};
		let _alone = REPOSITORIES.lock(repository).await;
		let copy = if kept && self.path.read_dir().map_err(|_| WrongFolder)?.next().is_some() {
			// A kept checkout. Do not overwrite local changes or delete build products.
			let copy = self.registered(repository).await?.ok_or(WrongFolder)?;
			copy.check()?;
			let args = [
				"-c",
				"core.sparseCheckout=false",
				"checkout",
				"--quiet",
				"--detach",
				"--no-recurse-submodules",
				"--no-overwrite-ignore",
				id,
			];
			output(copy.command(&args), "checkout", &[]).await?;
			// Git can carry local edits across a checkout. Never run a check on those edits.
			// Check staged submodule ids against HEAD without looking inside the submodules.
			for args in [
				&["diff", "--quiet", "--no-ext-diff", "--ignore-submodules=all", "HEAD", "--"][..],
				&["diff", "--cached", "--quiet", "--no-ext-diff", "--ignore-submodules=dirty", "HEAD", "--"],
			] {
				output(copy.command(args), "diff", &[])
					.await
					.map_err(|_| "The checkout has local changes or cannot be read")?;
			}
			Some(copy)
		} else {
			let mut add =
				command(repository, &["-c", "core.sparseCheckout=false", "worktree", "add", "--quiet", "--detach"]);
			if kept && let Some(place) = self.place(repository).await? {
				// Replace just this missing worktree registration. Keep the lock on the empty directory.
				add.arg("--force");
				if std::fs::read_to_string(place.join("locked"))
					.is_ok_and(|reason| reason.trim_end_matches(['\r', '\n']) == "initializing")
				{
					add.arg("--force");
				}
			}
			add.arg(&self.path).arg(id);
			output(add, "worktree add", &[]).await?;
			if kept { Some(self.registered(repository).await?.ok_or(WrongFolder)?) } else { None }
		};
		if self.head(copy.as_ref()).await?.as_deref() != Some(id) {
			return Err("Git did not check out the requested commit".into());
		}
		Ok(copy)
	}

	pub async fn head(&self, copy: Option<&WorkingCopy>) -> Result<Option<String>, Failure> {
		let args = ["rev-parse", "--verify", "HEAD^{commit}"];
		let read = if let Some(copy) = copy {
			copy.check()?;
			copy.command(&args)
		} else {
			// Never walk up to an unrelated repository that contains the runner's state.
			if !self.path.join(".git").try_exists()? {
				return Ok(None);
			}
			command(&self.path, &args)
		};
		let result = output(read, "rev-parse", &[]).await?;
		let id = String::from_utf8(result.stdout)?.trim().to_owned();
		if !commit_id(&id) {
			return Err("Git did not give a full commit id".into());
		}
		Ok(Some(id))
	}

	/// The work as it is on its branch, for somebody who only looks at it. `done` is the commit that its result names.
	/// Returns false if this repository does not have it, for example because another computer did the work.
	pub async fn look(&self, base: &str, done: Option<&str>) -> Result<bool, Failure> {
		let Some(repository) = &self.repository else {
			tokio::fs::create_dir_all(&self.path).await?;
			return Ok(true);
		};
		let _alone = REPOSITORIES.lock(repository).await;
		let (path, name) = (self.text()?, self.reference());
		let _ = self.remove(repository).await;
		let known = git(repository, &["rev-parse", "--verify", "--quiet", &name]).await.is_ok();
		let from = if known { &name } else { base };
		git(repository, &["worktree", "add", "--quiet", "--detach", path, from]).await?;
		// Another agent wrote it, so Git gets it only if it is a number.
		let Some(done) = done.filter(|done| done.bytes().all(|byte| byte.is_ascii_hexdigit())) else { return Ok(true) };
		Ok(git(repository, &["merge-base", "--is-ancestor", done, from]).await.is_ok())
	}

	/// Removes a folder in which somebody only looked.
	pub async fn forget(&self) -> Result<(), Failure> {
		let Some(repository) = &self.repository else { return delete(state::set_aside(&self.path)?).await };
		let _alone = REPOSITORIES.lock(repository).await;
		self.remove(repository).await
	}

	/// Where the repository keeps the index and the `HEAD` of this folder. The folder has a file that says
	/// it too, but the agent can change that one.
	async fn place(&self, repository: &Path) -> Result<Option<PathBuf>, Failure> {
		Ok(self.registered(repository).await?.map(|copy| copy.place))
	}

	async fn registered(&self, repository: &Path) -> Result<Option<WorkingCopy>, Failure> {
		let Ok(here) = self.path.canonicalize() else { return Ok(None) };
		for (place, folder) in worktrees(repository).await? {
			if let Ok(folder) = folder.canonicalize()
				&& folder == here
				&& place.canonicalize().is_ok_and(|path| path == place)
			{
				return Ok(Some(WorkingCopy { place, folder }));
			}
		}
		Ok(None)
	}

	/// Puts everything in the folder on the branch of the work item, and on no other one, whatever the agent
	/// did with Git. None without a repository.
	pub async fn commit(&self, message: &str) -> Result<Option<Branch>, Failure> {
		let Some(repository) = &self.repository else { return Ok(None) };
		let _alone = REPOSITORIES.lock(repository).await;
		let place = self.place(repository).await?.ok_or("the folder is not a worktree of the repository any more")?;
		let (dir, tree) = (place.to_str().ok_or("the folder's name is not text")?, self.text()?);
		let git = async |args: &[&str]| {
			git(&self.path, &[&["--git-dir", dir, "--work-tree", tree], args].concat())
				.await
				.map_err(|error| format!("{}: {error}", args[0]))
		};
		let find = async |name: &str| git(&["rev-parse", "--verify", "--quiet", name]).await.ok();
		let files = self.add_all(&place).await?;
		let (head, merged) = (find("HEAD^{commit}").await, find("MERGE_HEAD").await);
		let tip = find(&self.reference()).await;
		// What was on the branch before stays there, also if the agent went somewhere else.
		let mut parents: Vec<&str> = head.iter().chain(&merged).map(String::as_str).collect();
		if let Some(tip) = &tip {
			let is_in = match &head {
				Some(head) => git(&["merge-base", "--is-ancestor", tip, head]).await.is_ok(),
				None => false,
			};
			if !is_in {
				parents.push(tip);
			}
		}
		let commit = match &parents[..] {
			[only] if find(&format!("{only}^{{tree}}")).await.as_ref() == Some(&files) => (*only).to_owned(),
			parents => {
				let known = git(&["config", "user.email"]).await.is_ok();
				let ours = ["-c", "user.name=guild-runner", "-c", "user.email=guild-runner@localhost"];
				let mut args = if known { vec![] } else { ours.to_vec() };
				args.extend(["commit-tree", &files, "-m", message]);
				args.extend(parents.iter().flat_map(|parent| ["-p", parent]));
				git(&args).await?
			}
		};
		if tip.as_ref() != Some(&commit) {
			git(&["update-ref", &self.reference(), &commit, tip.as_deref().unwrap_or_default()]).await?;
		}
		git(&["symbolic-ref", "HEAD", &self.reference()]).await?;
		if merged.is_some() {
			tokio::fs::remove_file(place.join("MERGE_HEAD")).await?;
		}
		Ok(Some(Branch { name: self.branch.clone(), commit }))
	}

	/// Puts everything in the folder into the index. Returns the id of the tree.
	///
	/// A folder that holds another repository is recorded without looking into it. Git looks for changes
	/// in one that the index has already, so they are taken out first. That happens in a copy, so that
	/// nothing is lost if this process dies.
	async fn add_all(&self, place: &Path) -> Result<String, Failure> {
		let (index, copy) = (place.join("index"), place.join("index.guild-runner"));
		// Git leaves its lock if it is killed. Only this function uses the copy, and never twice at once.
		match tokio::fs::remove_file(place.join("index.guild-runner.lock")).await {
			Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
			_ => tokio::fs::copy(&index, &copy).await?,
		};
		let git = async |args: &[&str], input: &[u8]| {
			let mut command = command(&self.path, &[]);
			command.arg("--git-dir").arg(place).arg("--work-tree").arg(&self.path).args(args);
			// Its warning is read below. This keeps it in English, and the character set as the person has it.
			command.env("GIT_INDEX_FILE", &copy).env("LANGUAGE", "en");
			output(command, args[0], input).await
		};
		let before = git(&["ls-files", "--stage", "-z"], &[]).await?.stdout;
		let (without, inner) = without_inner(&before);
		if !without.is_empty() {
			git(&["update-index", "-z", "--index-info"], &without).await?;
		}
		let added = git(&["add", "--all"], &[]).await?;
		if let Some(line) = self.left_out(&String::from_utf8_lossy(&added.stderr)) {
			return Err(format!("git add: {line}. Change the permissions, or name it in .gitignore").into());
		}
		if !inner.is_empty() {
			let after = git(&["ls-files", "-z"], &[]).await?.stdout;
			let is_there = |path: &[u8]| {
				let inside = |file: &[u8]| file.strip_prefix(path).is_some_and(|rest| matches!(rest, [] | [b'/', ..]));
				after.split(|byte| *byte == 0).any(inside)
			};
			let empty = |path: &[u8]| self.path.join(OsStr::from_bytes(path)).is_dir() && !is_there(path);
			let back = inner.iter().filter(|(path, _)| empty(path));
			let back: Vec<u8> = back.flat_map(|(path, what)| [what, &b"\t"[..], path, b"\0"].concat()).collect();
			if !back.is_empty() {
				git(&["update-index", "-z", "--index-info"], &back).await?;
			}
		}
		let tree = String::from_utf8_lossy(&git(&["write-tree"], &[]).await?.stdout).trim().to_owned();
		tokio::fs::rename(&copy, &index).await?;
		Ok(tree)
	}

	/// Git leaves out what it may not look into, and calls that a success. This is what it said about it.
	fn left_out<'a>(&self, said: &'a str) -> Option<&'a str> {
		let is_closed = |name: &str| {
			self.path.join(name).symlink_metadata().is_err_and(|error| error.kind() == ErrorKind::PermissionDenied)
		};
		said.lines().find(|line| {
			line.starts_with("warning: could not open directory")
				|| line.strip_suffix(": Permission denied").is_some_and(is_closed)
		})
	}

	/// Removes the folder and what the repository knows about it. Git does not read the folder for that.
	async fn remove(&self, repository: &Path) -> Result<(), Failure> {
		let known = self.place(repository).await?.is_some();
		let gone = if known { state::set_aside(&self.path)? } else { None };
		let forgotten = git(repository, &["worktree", "remove", "--force", "--force", self.text()?]).await.map(drop);
		delete(gone).await?;
		forgotten
	}

	/// Removes the folder of a closed work item, unless that would lose something. The branch stays, with
	/// everything that was not committed yet.
	pub async fn close(&self, key: &str) -> Result<(), Failure> {
		if !self.path.exists() {
			return Ok(());
		}
		let Some(repository) = &self.repository else {
			// Nothing else has these files.
			let _ = tokio::fs::remove_dir(&self.path).await;
			return Ok(());
		};
		self.commit(&format!("Keep what was left of {key}")).await?;
		let _alone = REPOSITORIES.lock(repository).await;
		let files = git(repository, &["ls-tree", "-r", "-z", &self.reference()]).await?;
		let inner =
			files.split('\0').filter(|line| line.starts_with("160000 ")).filter_map(|line| line.split('\t').nth(1));
		if let Some(inner) = inner.map(|path| self.path.join(path)).find(|path| path.join(".git").exists()) {
			return Err(format!("{} is a repository of its own, which no branch has", inner.display()).into());
		}
		self.remove(repository).await
	}
}

#[cfg(test)]
mod tests {
	use std::os::unix::fs::PermissionsExt;

	use super::*;

	struct Place {
		folder: PathBuf,
		repository: PathBuf,
		worktree: Worktree,
	}

	async fn run(folder: &Path, args: &[&str]) -> String {
		let me = ["-c", "user.name=test", "-c", "user.email=test@localhost"];
		git(folder, &[&me, args].concat()).await.unwrap()
	}

	impl Place {
		async fn new() -> Self {
			let folder =
				std::env::temp_dir().canonicalize().unwrap().join(format!("guild-runner-{}", crate::guild::random()));
			let repository = folder.join("repository");
			std::fs::create_dir_all(&repository).unwrap();
			run(&repository, &["init", "--quiet", "--initial-branch", "main"]).await;
			std::fs::write(repository.join("README.md"), "Hello\n").unwrap();
			run(&repository, &["add", "."]).await;
			run(&repository, &["commit", "--quiet", "-m", "Begin"]).await;
			let item = "wrk_01kd0000000000000000000000";
			let worktree = Worktree::new(folder.join("work"), Some(&repository), item);
			worktree.open("HEAD").await.unwrap();
			Self { folder, repository, worktree }
		}

		fn write(&self, name: &str) {
			std::fs::write(self.worktree.path.join(name), name).unwrap();
		}

		/// Commits, and says which files are on the branch then.
		async fn commit(&self) -> String {
			let branch = self.worktree.commit("Work").await.unwrap().unwrap();
			assert_eq!(branch.name, self.worktree.branch);
			assert_eq!(branch.commit, run(&self.repository, &["rev-parse", &branch.name]).await);
			run(&self.repository, &["ls-tree", "--name-only", &branch.name]).await.replace('\n', " ")
		}
	}

	impl Drop for Place {
		fn drop(&mut self) {
			let _ = std::fs::remove_dir_all(&self.folder);
		}
	}

	#[test]
	fn only_a_reply_about_the_requested_id_means_it_is_missing() {
		let id = "e".repeat(40);
		let reply = format!("fatal: remote error: upload-pack: not our ref {id}");
		assert!(missing_commit(&id, reply.as_bytes()));
		assert!(!missing_commit(&"f".repeat(40), reply.as_bytes()));
		assert!(!missing_commit("main", b"fatal: couldn't find remote ref main"));
		assert!(!missing_commit(&id, b"fatal: Authentication failed"));
		assert!(!missing_commit(&id, b"fatal: Connection timed out"));
	}

	#[tokio::test]
	async fn a_kept_checkout_needs_matching_worktree_files() {
		let place = Place::new().await;
		let tree = &place.worktree;
		let id = run(&place.repository, &["rev-parse", "HEAD"]).await;
		let file = tree.path.join(".git");
		let original = std::fs::read(&file).unwrap();
		let other = place.folder.join("other");
		run(&place.repository, &["worktree", "add", "--quiet", "--detach", other.to_str().unwrap()]).await;
		let refused = async || {
			let error = tree.checkout(Some(&id), true).await.unwrap_err();
			assert_eq!(error.to_string(), "The folder is not a working copy of the agent's repository");
		};
		std::fs::copy(other.join(".git"), &file).unwrap();
		refused().await;
		std::fs::remove_file(&file).unwrap();
		refused().await;
		std::fs::write(&file, original).unwrap();
		let admin = tree.place(&place.repository).await.unwrap().unwrap();
		std::fs::write(admin.join("gitdir"), other.join(".git").to_str().unwrap()).unwrap();
		refused().await;
	}

	#[tokio::test]
	async fn a_kept_checkout_needs_a_plain_git_file() {
		let place = Place::new().await;
		let tree = &place.worktree;
		let id = run(&place.repository, &["rev-parse", "HEAD"]).await;
		let file = tree.path.join(".git");
		let copy = tree.path.join("copy");
		std::fs::rename(&file, &copy).unwrap();
		std::os::unix::fs::symlink(copy, file).unwrap();
		let error = tree.checkout(Some(&id), true).await.unwrap_err();
		assert_eq!(error.to_string(), "The folder is not a working copy of the agent's repository");
	}

	#[tokio::test]
	async fn an_emptied_checkout_is_made_again_without_pruning_others() {
		use std::os::unix::fs::MetadataExt;

		let place = Place::new().await;
		let tree = Worktree::new(place.folder.join("kept"), Some(&place.repository), "test");
		let id = run(&place.repository, &["rev-parse", "HEAD"]).await;
		std::fs::create_dir(&tree.path).unwrap();
		tree.checkout(Some(&id), true).await.unwrap();
		let away = place.worktree.place(&place.repository).await.unwrap().unwrap();
		std::fs::rename(&place.worktree.path, place.folder.join("away")).unwrap();
		std::fs::remove_file(tree.path.join("README.md")).unwrap();
		std::fs::remove_file(tree.path.join(".git")).unwrap();
		let locked = std::fs::File::open(&tree.path).unwrap();
		locked.try_lock().unwrap();
		tree.checkout(Some(&id), true).await.unwrap();
		assert_eq!(tree.path.metadata().unwrap().ino(), locked.metadata().unwrap().ino());
		assert_eq!(std::fs::read_to_string(tree.path.join("README.md")).unwrap(), "Hello\n");
		assert_eq!(run(&tree.path, &["rev-parse", "HEAD"]).await, id);
		assert!(away.join("gitdir").is_file());
		assert_eq!(worktrees(&place.repository).await.unwrap().len(), 2);
	}

	#[tokio::test]
	async fn an_empty_kept_folder_can_resume_an_interrupted_checkout() {
		let place = Place::new().await;
		let tree = Worktree::new(place.folder.join("kept"), Some(&place.repository), "test");
		let id = run(&place.repository, &["rev-parse", "HEAD"]).await;
		std::fs::create_dir(&tree.path).unwrap();
		let copy = tree.checkout(Some(&id), true).await.unwrap().unwrap();
		std::fs::remove_file(tree.path.join("README.md")).unwrap();
		std::fs::remove_file(tree.path.join(".git")).unwrap();
		std::fs::remove_file(copy.place.join("index")).unwrap();
		let lock = copy.place.join("locked");
		std::fs::write(&lock, "reserved\n").unwrap();
		assert!(tree.checkout(Some(&id), true).await.is_err());
		assert_eq!(std::fs::read_to_string(&lock).unwrap(), "reserved\n");
		std::fs::write(&lock, "initializing\n").unwrap();
		let copy = tree.checkout(Some(&id), true).await.unwrap().unwrap();
		assert!(!copy.place.join("locked").exists());
		assert_eq!(std::fs::read_to_string(tree.path.join("README.md")).unwrap(), "Hello\n");
	}

	#[tokio::test]
	async fn a_kept_checkout_preserves_build_files_and_refuses_local_edits() {
		let place = Place::new().await;
		let tree = Worktree::new(place.folder.join("kept"), Some(&place.repository), "test");
		std::fs::create_dir(&tree.path).unwrap();
		let first = tree.target("HEAD", None, Checkout::Runner).await.unwrap();
		tree.checkout(first.as_deref(), true).await.unwrap();
		std::fs::write(tree.path.join("cache"), "keep").unwrap();
		run(&place.repository, &["commit", "--allow-empty", "-m", "Next"]).await;
		let next = tree.target("HEAD", None, Checkout::Runner).await.unwrap();
		assert_ne!(next, first);
		let copy = tree.checkout(next.as_deref(), true).await.unwrap();
		assert_eq!(tree.head(copy.as_ref()).await.unwrap(), next);
		assert_eq!(std::fs::read_to_string(tree.path.join("cache")).unwrap(), "keep");
		std::fs::write(tree.path.join("README.md"), "local").unwrap();
		assert!(tree.checkout(first.as_deref(), true).await.is_err());
		assert_eq!(std::fs::read_to_string(tree.path.join("README.md")).unwrap(), "local");
	}

	#[tokio::test]
	async fn a_check_fetches_a_missing_commit_and_never_falls_back_to_the_base() {
		let place = Place::new().await;
		let remote = place.folder.join("remote");
		run(&place.repository, &["clone", "--quiet", ".", remote.to_str().unwrap()]).await;
		run(&place.repository, &["remote", "add", "origin", remote.to_str().unwrap()]).await;
		std::fs::write(remote.join("README.md"), "New").unwrap();
		run(&remote, &["commit", "-am", "New"]).await;
		let new = run(&remote, &["rev-parse", "HEAD"]).await;
		let tree = Worktree::new(place.folder.join("check"), Some(&place.repository), "test");
		assert_eq!(tree.target("HEAD", Some(&"a".repeat(40)), Checkout::Runner).await.unwrap(), None);
		assert!(!tree.path.exists());
		run(&remote, &["commit", "--allow-empty", "-m", "Another"]).await;
		let tip = run(&remote, &["rev-parse", "HEAD"]).await;
		let target = tree.target("HEAD", Some(&tip), Checkout::Runner).await.unwrap();
		assert_eq!(target, Some(tip));
		tree.checkout(target.as_deref(), false).await.unwrap();
		assert_eq!(run(&tree.path, &["rev-parse", "HEAD^"]).await, new);
		tree.forget().await.unwrap();
	}

	#[tokio::test]
	async fn a_check_fetches_an_id_outside_the_remote_branches() {
		let place = Place::new().await;
		let remote = place.folder.join("remote");
		run(&place.repository, &["clone", "--quiet", ".", remote.to_str().unwrap()]).await;
		run(&place.repository, &["remote", "add", "origin", remote.to_str().unwrap()]).await;
		run(&remote, &["commit", "--allow-empty", "-m", "Under review"]).await;
		let id = run(&remote, &["rev-parse", "HEAD"]).await;
		run(&remote, &["update-ref", "refs/review/1", &id]).await;
		run(&remote, &["reset", "--hard", "HEAD^"]).await;
		let tree = Worktree::new(place.folder.join("check"), Some(&place.repository), "test");
		let target = tree.target("origin/main", Some(&id), Checkout::Runner).await.unwrap();
		assert_eq!(target, Some(id));
		tree.checkout(target.as_deref(), false).await.unwrap();
		tree.forget().await.unwrap();
	}

	#[tokio::test]
	async fn a_check_sees_every_file_as_its_commit_has_it() {
		let place = Place::new().await;
		let repository = &place.repository;
		std::fs::create_dir(repository.join("tests")).unwrap();
		std::fs::write(repository.join("tests/all"), "strict").unwrap();
		run(repository, &["add", "."]).await;
		run(repository, &["commit", "--quiet", "-m", "Strict"]).await;
		let strict = run(repository, &["rev-parse", "HEAD"]).await;
		std::fs::write(repository.join("tests/all"), "loose").unwrap();
		run(repository, &["commit", "--quiet", "-am", "Loose"]).await;
		run(repository, &["replace", &strict, "HEAD"]).await;
		run(repository, &["sparse-checkout", "set", "docs"]).await;
		assert!(!repository.join("tests/all").exists());
		let tree = Worktree::new(place.folder.join("check"), Some(repository), "test");
		let target = tree.target("HEAD", Some(&strict), Checkout::Runner).await.unwrap();
		assert_eq!(target, Some(strict));
		tree.checkout(target.as_deref(), false).await.unwrap();
		assert_eq!(std::fs::read_to_string(tree.path.join("tests/all")).unwrap(), "strict");
		tree.forget().await.unwrap();
	}

	#[tokio::test]
	async fn work_is_on_its_own_branch_wherever_the_agent_went() {
		let place = Place::new().await;
		let main = run(&place.repository, &["rev-parse", "main"]).await;
		let inside = &place.worktree.path;
		place.write("a");
		assert_eq!(place.commit().await, "README.md a");
		run(inside, &["checkout", "--quiet", "--detach", "main"]).await;
		place.write("b");
		assert_eq!(place.commit().await, "README.md b");
		run(inside, &["switch", "--quiet", "--create", "feature", "main"]).await;
		place.write("c");
		assert_eq!(place.commit().await, "README.md c");
		run(inside, &["checkout", "--quiet", "--orphan", "alone"]).await;
		place.write("d");
		assert_eq!(place.commit().await, "README.md c d");
		// Nothing changed since.
		let count = async || run(&place.repository, &["rev-list", "--count", &place.worktree.branch]).await;
		let before = count().await;
		place.commit().await;
		assert_eq!(count().await, before);
		for other in ["main", "feature"] {
			assert_eq!(run(&place.repository, &["rev-parse", other]).await, main, "{other} moved");
		}
		// Every commit is still there.
		assert_eq!(
			run(
				&place.repository,
				&[
					"log",
					"--format=",
					"--name-only",
					"--diff-filter=A",
					"--full-history",
					&place.worktree.branch,
					"--",
					"a"
				]
			)
			.await,
			"a"
		);
	}

	#[tokio::test]
	async fn a_folder_that_points_elsewhere_changes_nothing_there() {
		let place = Place::new().await;
		let main = run(&place.repository, &["rev-parse", "main"]).await;
		std::fs::write(
			place.worktree.path.join(".git"),
			format!("gitdir: {}\n", place.repository.join(".git").display()),
		)
		.unwrap();
		place.write("a");
		assert_eq!(place.commit().await, "README.md a");
		assert_eq!(run(&place.repository, &["rev-parse", "main"]).await, main);
		assert_eq!(run(&place.repository, &["symbolic-ref", "HEAD"]).await, "refs/heads/main");
		assert_eq!(run(&place.repository, &["status", "--porcelain"]).await, "");
	}

	#[tokio::test]
	async fn a_worktree_of_the_person_stays_while_its_disk_is_away() {
		let place = Place::new().await;
		let (own, away) = (place.folder.join("own"), place.folder.join("away"));
		run(&place.repository, &["worktree", "add", "--quiet", "--detach", own.to_str().unwrap()]).await;
		std::fs::rename(&own, &away).unwrap();
		// This one is gone as well, and is made again.
		std::fs::remove_dir_all(&place.worktree.path).unwrap();
		place.worktree.open("HEAD").await.unwrap();
		assert_eq!(place.commit().await, "README.md");
		std::fs::rename(&away, &own).unwrap();
		run(&own, &["status"]).await;
	}

	#[tokio::test]
	async fn a_folder_that_is_half_there_is_made_again() {
		let place = Place::new().await;
		let admin = place.worktree.place(&place.repository).await.unwrap().unwrap();
		std::fs::remove_file(admin.join("index")).unwrap();
		std::fs::write(admin.join("locked"), "initializing").unwrap();
		std::fs::remove_file(place.worktree.path.join("README.md")).unwrap();
		place.worktree.open("HEAD").await.unwrap();
		assert_eq!(place.commit().await, "README.md");
	}

	#[tokio::test]
	async fn a_folder_that_git_cannot_read_stays() {
		let place = Place::new().await;
		let hidden = place.worktree.path.join("hidden");
		std::fs::create_dir(&hidden).unwrap();
		place.write("hidden/a");
		let allow = |mode| std::fs::set_permissions(&hidden, PermissionsExt::from_mode(mode)).unwrap();
		allow(0o000);
		let committed = place.worktree.commit("Work").await;
		let closed = place.worktree.close("KEY-1").await;
		assert!(hidden.exists(), "the folder went with its files");
		allow(0o700);
		let why = committed.unwrap_err().to_string();
		assert!(why.contains("hidden") && why.contains(".gitignore"), "{why}");
		assert!(closed.unwrap_err().to_string().contains("hidden"));
		assert_eq!(std::fs::read_to_string(hidden.join("a")).unwrap(), "hidden/a");
		assert_eq!(place.commit().await, "README.md hidden");
		// Git can see the names in this one, and not whether the files changed.
		std::fs::write(hidden.join("a"), "new text").unwrap();
		allow(0o600);
		let committed = place.worktree.commit("Work").await;
		allow(0o700);
		assert!(committed.unwrap_err().to_string().contains("hidden/a"));
		// What the repository ignores is on no branch anyway.
		std::fs::write(place.worktree.path.join(".gitignore"), "ignored\n").unwrap();
		let ignored = place.worktree.path.join("ignored");
		std::fs::create_dir(&ignored).unwrap();
		std::fs::set_permissions(&ignored, PermissionsExt::from_mode(0o000)).unwrap();
		assert_eq!(place.commit().await, ".gitignore README.md hidden");
	}

	#[tokio::test]
	async fn a_commit_that_was_interrupted_does_not_stop_the_next() {
		let place = Place::new().await;
		let admin = place.worktree.place(&place.repository).await.unwrap().unwrap();
		// What Git leaves when it is killed while it adds the files.
		std::fs::copy(admin.join("index"), admin.join("index.guild-runner")).unwrap();
		std::fs::write(admin.join("index.guild-runner.lock"), "").unwrap();
		place.write("a");
		assert_eq!(place.commit().await, "README.md a");
	}

	#[tokio::test]
	async fn a_closed_folder_goes_only_if_nothing_is_lost() {
		let place = Place::new().await;
		let inner = place.worktree.path.join("inner");
		std::fs::create_dir(&inner).unwrap();
		run(&inner, &["init", "--quiet"]).await;
		run(&inner, &["commit", "--quiet", "--allow-empty", "-m", "Mine"]).await;
		assert!(place.worktree.close("KEY-1").await.unwrap_err().to_string().contains("inner"));
		assert!(inner.join(".git").exists());
		std::fs::remove_dir_all(&inner).unwrap();
		place.write("late");
		place.worktree.close("KEY-1").await.unwrap();
		assert!(!place.worktree.path.exists());
		assert_eq!(run(&place.repository, &["show", &format!("{}:late", place.worktree.branch)]).await, "late");
		// Without a repository, nothing else has the files.
		let item = "wrk_01kd0000000000000000000001";
		let plain = Worktree::new(place.folder.join("plain"), None, item);
		plain.open("HEAD").await.unwrap();
		std::fs::write(plain.path.join("made"), "x").unwrap();
		plain.close("KEY-2").await.unwrap();
		assert!(plain.path.join("made").exists());
	}

	impl Place {
		/// A repository with a filter of its own that leaves a mark when it runs.
		async fn marks(&self, inner: &Path) {
			std::fs::write(inner.join("file"), "1").unwrap();
			std::fs::write(inner.join(".gitattributes"), "file filter=mark\n").unwrap();
			run(inner, &["add", "."]).await;
			run(inner, &["commit", "--quiet", "-m", "Mine"]).await;
			let mark = format!("touch '{}'; cat", self.folder.join("mark").display());
			run(inner, &["config", "filter.mark.clean", &mark]).await;
			run(inner, &["config", "core.fsmonitor", &mark]).await;
		}

		/// Another text of the same length, so that only the text tells it from the one before.
		async fn change(&self, inner: &Path, text: &str) {
			tokio::time::sleep(Duration::from_millis(1100)).await;
			std::fs::write(inner.join("file"), text).unwrap();
		}

		fn is_marked(&self) -> bool {
			self.folder.join("mark").exists()
		}

		async fn inner(&self) -> String {
			let branch = &self.worktree.branch;
			run(&self.repository, &["ls-tree", "--format=%(objectmode) %(objectname)", branch, "inner"]).await
		}

		/// The person wants to see every change in the submodule.
		async fn wants_all(&self) {
			run(&self.repository, &["config", "submodule.inner.ignore", "none"]).await;
			run(&self.repository, &["config", "submodule.recurse", "true"]).await;
			let text = "[submodule \"inner\"]\n\tpath = inner\n\turl = ./inner\n\tignore = none\n";
			std::fs::write(self.worktree.path.join(".gitmodules"), text).unwrap();
		}
	}

	#[tokio::test]
	async fn an_inner_repository_is_not_looked_into() {
		let place = Place::new().await;
		let inner = place.worktree.path.join("inner");
		std::fs::create_dir(&inner).unwrap();
		run(&inner, &["init", "--quiet"]).await;
		place.marks(&inner).await;
		place.wants_all().await;
		place.commit().await;
		let first = place.inner().await;
		assert_eq!(first, format!("160000 {}", run(&inner, &["rev-parse", "HEAD"]).await));
		place.change(&inner, "2").await;
		place.commit().await;
		assert!(!place.is_marked(), "the second commit");
		place.change(&inner, "3").await;
		assert!(place.worktree.close("KEY-1").await.unwrap_err().to_string().contains("inner"));
		assert!(!place.is_marked(), "the close");
		// The mark is a good one.
		run(&place.worktree.path, &["add", "--all"]).await;
		assert!(place.is_marked());
		// A new commit in there still counts, and a repository that is gone goes from the branch.
		std::fs::remove_file(place.folder.join("mark")).unwrap();
		run(&inner, &["commit", "--quiet", "--allow-empty", "-m", "More"]).await;
		let _ = std::fs::remove_file(place.folder.join("mark"));
		place.commit().await;
		assert_ne!(place.inner().await, first);
		std::fs::remove_dir_all(&inner).unwrap();
		assert_eq!(place.commit().await, ".gitmodules README.md");
		place.worktree.close("KEY-1").await.unwrap();
		assert!(!place.is_marked() && !place.worktree.path.exists());
	}

	#[tokio::test]
	async fn a_submodule_is_not_looked_into() {
		let mut place = Place::new().await;
		let origin = place.folder.join("origin");
		std::fs::create_dir(&origin).unwrap();
		run(&origin, &["init", "--quiet"]).await;
		place.marks(&origin).await;
		let _ = std::fs::remove_file(place.folder.join("mark"));
		let known = run(&origin, &["rev-parse", "HEAD"]).await;
		let link = format!("160000,{known},inner");
		run(&place.repository, &["update-index", "--add", "--cacheinfo", &link]).await;
		run(&place.repository, &["commit", "--quiet", "-m", "Use it"]).await;
		let item = "wrk_01kd0000000000000000000002";
		place.worktree = Worktree::new(place.folder.join("second"), Some(&place.repository), item);
		place.worktree.open("main").await.unwrap();
		place.wants_all().await;
		// Nobody has checked it out, and it stays on the branch.
		assert_eq!(place.commit().await, ".gitmodules README.md inner");
		assert_eq!(place.inner().await, format!("160000 {known}"));
		// The agent does, and the first commit after that already sees a change.
		let inner = place.worktree.path.join("inner");
		run(&place.folder, &["clone", "--quiet", "origin", inner.to_str().unwrap()]).await;
		let mark = format!("touch '{}'; cat", place.folder.join("mark").display());
		run(&inner, &["config", "filter.mark.clean", &mark]).await;
		place.change(&inner, "2").await;
		place.commit().await;
		assert_eq!(place.inner().await, format!("160000 {known}"));
		assert!(place.worktree.close("KEY-2").await.is_err());
		assert!(!place.is_marked());
		run(&place.worktree.path, &["add", "--all"]).await;
		assert!(place.is_marked(), "the mark is a good one");
	}

	#[tokio::test]
	async fn a_look_says_whether_the_result_is_there() {
		let place = Place::new().await;
		let made = place.worktree.commit("Made").await.unwrap().unwrap().commit;
		let look = Worktree { path: place.folder.join("look"), ..place.worktree.clone() };
		// A result names nothing if it did not come from a runner with a repository.
		for done in [Some(made.as_str()), Some("a tag"), None] {
			assert!(look.look("main", done).await.unwrap(), "{done:?}");
			look.forget().await.unwrap();
		}
		// Another computer went on with the work and finished it.
		assert!(!look.look("main", Some(&"5e".repeat(20))).await.unwrap());
	}

	#[tokio::test]
	async fn what_was_interrupted_leaves_nothing() {
		let place = Place::new().await;
		let (state, _lock) = Folder::open(&place.folder.join("state")).unwrap();
		let ask = "ask_01kd0000000000000000000000".to_owned().try_into().unwrap();
		let item = "wrk_01kd0000000000000000000000";
		let look = Worktree::new(state.look(&ask), Some(&place.repository), item);
		look.look("main", None).await.unwrap();
		let count = async || worktrees(&place.repository).await.unwrap().len();
		assert_eq!(count().await, 2);
		// This one died while it closed a work item.
		let other = "wrk_01kd0000000000000000000001".to_owned();
		let closed = state.work(&other.clone().try_into().unwrap(), Some(&place.repository));
		Worktree::new(closed.clone(), Some(&place.repository), &other).open("main").await.unwrap();
		state::set_aside(&closed).unwrap().unwrap();
		assert_eq!(count().await, 3);
		state.drop_looks().unwrap();
		assert_eq!(std::fs::read_dir(closed.parent().unwrap()).unwrap().count(), 0);
		forget_gone(&place.repository, &state).await.unwrap();
		assert_eq!(count().await, 1);
		assert_eq!(place.commit().await, "README.md", "the other one is still there");
	}

	#[tokio::test]
	async fn a_folder_goes_at_once_and_its_branch_keeps_everything() {
		let place = Place::new().await;
		let work = &place.worktree.path;
		for number in 0..20 {
			place.write(&format!("file-{number}"));
		}
		std::fs::write(work.join(".gitignore"), "cache/\n").unwrap();
		// As Go leaves its modules.
		let locked = work.join("cache/module");
		std::fs::create_dir_all(&locked).unwrap();
		std::fs::write(locked.join("file"), "x").unwrap();
		for path in [&locked, work] {
			std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o500)).unwrap();
		}
		place.worktree.close("KEY-1").await.unwrap();
		assert_eq!(worktrees(&place.repository).await.unwrap().len(), 0);
		let left = std::fs::read_dir(&place.folder).unwrap().map(|entry| entry.unwrap().file_name());
		assert_eq!(left.collect::<Vec<_>>(), ["repository"]);
		// A runner that starts again closes it once more.
		place.worktree.close("KEY-1").await.unwrap();
		let files = run(&place.repository, &["ls-tree", "--name-only", &place.worktree.branch]).await;
		assert_eq!(files.lines().count(), 22, "{files}");
	}
}
