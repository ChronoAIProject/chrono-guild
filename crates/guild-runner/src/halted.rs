//! The workspaces that a platform administrator stopped. Nothing starts there, and no model is asked.

use std::{
	collections::{BTreeMap, btree_map::Entry},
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
		if self.learn(workspace, answer.revision, answer.stopped.is_some()) {
			tracing::warn!(%workspace, "a platform administrator stopped the workspace or ended that");
		}
		let halted = self.known.borrow().get(workspace).is_some_and(|(_, halted)| *halted);
		Ok((!halted).then_some(answer))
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
