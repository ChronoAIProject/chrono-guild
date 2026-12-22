//! Workspaces in which this process has just stored something.

use std::{collections::BTreeSet, sync::Mutex};

use tokio::sync::Notify;

#[derive(Default)]
pub struct Wakes {
	workspaces: Mutex<BTreeSet<String>>,
	added: Notify,
}

impl Wakes {
	pub fn add(&self, workspace: &str) {
		self.workspaces.lock().expect("no holder panics").insert(workspace.to_owned());
		self.added.notify_one();
	}

	/// Takes what is there.
	pub fn now(&self) -> BTreeSet<String> {
		std::mem::take(&mut *self.workspaces.lock().expect("no holder panics"))
	}

	/// Waits until there is one and takes them all.
	pub async fn take(&self) -> BTreeSet<String> {
		loop {
			let taken = self.now();
			if !taken.is_empty() {
				return taken;
			}
			self.added.notified().await;
		}
	}
}
