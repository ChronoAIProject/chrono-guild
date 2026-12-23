//! Writers of one workspace wait for each other here instead of in the database. There, only one of
//! those that start together can commit, and the others start again. This saves effort and is fair. It
//! makes no write correct: other replicas do not see it.

use std::{
	collections::BTreeSet,
	hash::{BuildHasher, RandomState},
};

use tokio::sync::{Mutex, MutexGuard, RwLock, RwLockWriteGuard};

const LANES: usize = 1024;

pub struct Turns {
	hash: RandomState,
	/// Two workspaces may share a lane. Then they wait for each other, which does no harm.
	lanes: Vec<Mutex<()>>,
	/// For those who change the same run.
	runs: Vec<Mutex<()>>,
	/// Heartbeats of one run wait here first. So only one of them is ever ahead of whoever ends the run.
	beats: Vec<Mutex<()>>,
	/// For those who want the same thing, of which only one can have it.
	contests: Vec<RwLock<()>>,
}

impl Default for Turns {
	fn default() -> Self {
		let lanes = || (0..LANES).map(|_| Mutex::new(())).collect();
		let contests = (0..LANES).map(|_| RwLock::new(())).collect();
		Self { hash: RandomState::new(), lanes: lanes(), runs: lanes(), beats: lanes(), contests }
	}
}

impl Turns {
	/// Waits until every earlier caller for this workspace is done.
	pub async fn take(&self, workspace: &str) -> MutexGuard<'_, ()> {
		self.lanes[self.lane(workspace)].lock().await
	}

	/// The same for these runs. Whoever also takes a workspace does that first, or two could wait for each
	/// other.
	pub async fn take_runs(&self, runs: impl Iterator<Item = &str>) -> Vec<MutexGuard<'_, ()>> {
		let lanes: BTreeSet<usize> = runs.map(|run| self.lane(run)).collect();
		let mut taken = vec![];
		for lane in lanes {
			taken.push(self.runs[lane].lock().await);
		}
		taken
	}

	pub async fn take_beat(&self, run: &str) -> MutexGuard<'_, ()> {
		self.beats[self.lane(run)].lock().await
	}

	/// One of those who want the same thing goes first. Everyone else gets None once that one has its answer.
	/// Most often the answer is the same for them all, so they need not wait for each other.
	pub async fn lead(&self, wanted: &str) -> Option<RwLockWriteGuard<'_, ()>> {
		let contest = &self.contests[self.lane(wanted)];
		if let Ok(first) = contest.try_write() {
			return Some(first);
		}
		drop(contest.read().await);
		None
	}

	fn lane(&self, name: &str) -> usize {
		self.hash.hash_one(name) as usize % LANES
	}
}
