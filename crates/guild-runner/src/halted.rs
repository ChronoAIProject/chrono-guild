//! What the runner has to know about each workspace. In one that a platform administrator stopped, nothing starts
//! and no model is asked.

use std::{
	collections::{BTreeMap, btree_map::Entry},
	sync::Mutex,
	time::Duration,
};

use guild_client::{
	Client,
	contract::{
		common::Revision,
		ids::{RuntimeId, WorkspaceId},
		org::Workspace,
	},
};
use tokio::sync::watch;

use crate::{guild::Guild, settings::Failure};

#[derive(Default)]
pub struct Halted {
	/// The newest answer about each workspace, and whether it is stopped.
	known: watch::Sender<BTreeMap<WorkspaceId, (Revision, bool)>>,
	/// Whether money there is US dollars. The unit of a workspace never changes, so one answer is enough.
	in_dollars: Mutex<BTreeMap<WorkspaceId, bool>>,
}

impl Halted {
	/// Asks Guild for the workspace, and returns it unless it is stopped. An event can be old, so it is only a reason
	/// to ask.
	pub async fn ask(
		&self,
		guild: &Guild,
		runtime: &RuntimeId,
		workspace: &WorkspaceId,
	) -> Result<Option<Workspace>, Failure> {
		let read = |c: Client| async move { c.as_runtime(runtime).get_workspace(workspace).await };
		let answer = guild.settle(Duration::from_secs(60), read).await?;
		self.in_dollars.lock().expect("no holder panics").insert(workspace.clone(), answer.spend_unit == "usd");
		if self.learn(workspace, answer.revision, answer.stopped.is_some()) {
			tracing::warn!(%workspace, "a platform administrator stopped the workspace or ended that");
		}
		let halted = self.known.borrow().get(workspace).is_some_and(|(_, halted)| *halted);
		Ok((!halted).then_some(answer))
	}

	/// Whether money in this workspace is US dollars. If Guild does not say it, the answer is no.
	pub async fn in_dollars(&self, guild: &Guild, runtime: &RuntimeId, workspace: &WorkspaceId) -> bool {
		let known = || self.in_dollars.lock().expect("no holder panics").get(workspace).copied();
		if let Some(known) = known() {
			return known;
		}
		if let Err(error) = self.ask(guild, runtime, workspace).await {
			tracing::warn!(%workspace, %error, "the unit of money could not be read, so the runner reports only tokens");
		}
		known().unwrap_or(false)
	}

	/// Several tasks ask at the same time, and an older answer can arrive later. Returns whether it changed.
	fn learn(&self, workspace: &WorkspaceId, revision: Revision, halted: bool) -> bool {
		let mut changed = false;
		self.known.send_modify(|known| match known.entry(workspace.clone()) {
			Entry::Occupied(newest) if newest.get().0 >= revision => {}
			Entry::Occupied(mut older) => changed = older.insert((revision, halted)).1 != halted,
			Entry::Vacant(first) => changed = first.insert((revision, halted)).1,
		});
		changed
	}

	/// Waits until this workspace is known to be stopped, or not to be.
	pub async fn until(&self, workspace: &WorkspaceId, stopped: bool) {
		let is = |known: &BTreeMap<_, (_, bool)>| known.get(workspace).is_some_and(|(_, halted)| *halted) == stopped;
		let _ = self.known.subscribe().wait_for(is).await;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn an_older_answer_does_not_end_a_stop() {
		let (halted, workspace) = (Halted::default(), WorkspaceId::try_from(format!("wsp_{:026}", 1)).unwrap());
		let revision = |n: u64| serde_json::from_value(n.into()).unwrap();
		assert!(!halted.learn(&workspace, revision(4), false));
		assert!(halted.learn(&workspace, revision(6), true));
		assert!(!halted.learn(&workspace, revision(5), false));
		halted.until(&workspace, true).await;
		assert!(halted.learn(&workspace, revision(7), false));
		assert!(!halted.learn(&workspace, revision(6), true));
		assert_eq!(halted.known.borrow()[&workspace], (revision(7), false));
	}
}
