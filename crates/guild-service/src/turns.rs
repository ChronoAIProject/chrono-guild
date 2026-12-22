//! Writers of one workspace wait for each other here instead of in the database. There, only one of
//! those that start together can commit, and the others start again. This saves effort and is fair. It
//! makes no write correct: other replicas do not see it.

use std::hash::{BuildHasher, RandomState};

use tokio::sync::{Mutex, MutexGuard};

const LANES: usize = 1024;

pub struct Turns {
	hash: RandomState,
	/// Two workspaces may share a lane. Then they wait for each other, which does no harm.
	lanes: Vec<Mutex<()>>,
}

impl Default for Turns {
	fn default() -> Self {
		Self { hash: RandomState::new(), lanes: (0..LANES).map(|_| Mutex::new(())).collect() }
	}
}

impl Turns {
	/// Waits until every earlier caller for this workspace is done.
	pub async fn take(&self, workspace: &str) -> MutexGuard<'_, ()> {
		self.lanes[self.hash.hash_one(workspace) as usize % LANES].lock().await
	}
}
