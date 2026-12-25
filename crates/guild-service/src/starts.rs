//! Which agents the caller may start for some work, told before anybody gives it to them.

use std::collections::BTreeSet;

use guild_contract::{
	ids::*,
	org::{Lifecycle, Role},
	runtime::*,
};

use crate::{
	cx::{Cx, Who},
	docs::ConnectionDoc,
	fault::Fault,
};

/// What decides about work that is not given yet.
pub struct WorkToGive {
	/// Whether the caller may give work at all.
	may_give: bool,
	originator: MemberId,
	reviewers: BTreeSet<String>,
}

impl Cx<'_> {
	pub async fn work_to_give(&mut self, who: &Who, query: &AgentQuery) -> Result<Option<WorkToGive>, Fault> {
		let subject = query.originator_subject.as_deref();
		let Some(work) = &query.may_start_for else {
			return match subject {
				Some(_) => Err(Fault::field("originator_subject", "goes only with `may_start_for`")),
				None => Ok(None),
			};
		};
		let item = match work {
			StartFor::New => None,
			StartFor::WorkItem(id) => Some(self.seen(who, id, "may_start_for").await?),
		};
		let originator = self.originator(who, item.as_ref(), subject, "originator_subject").await?;
		let reviewers = match &item {
			Some(doc) => self.reviewers(&doc.item.review, doc.item.parent_id.as_ref()).await?,
			None => BTreeSet::new(),
		};
		let may_give = match who {
			Who::Member(member) => member.role >= Role::Member,
			Who::Agent(_, connection) | Who::Runtime(connection) => {
				item.is_some() || connection.scopes.contains(&Scope::WorkCreate)
			}
		};
		Ok(Some(WorkToGive { may_give, originator, reviewers }))
	}

	/// Asks what decides about an assignment too. Each agent gets None if the caller named no work.
	pub async fn may_start_each(
		&mut self,
		who: &Who,
		agents: &[Agent],
		work: Option<&WorkToGive>,
	) -> Result<Vec<Option<MayStart>>, Fault> {
		let Some(work) = work else { return Ok(vec![None; agents.len()]) };
		let all: Vec<&Agent> = agents.iter().collect();
		let left_out = self.left_out(&all, &who.actor(), &work.originator).await?;
		self.load::<ConnectionDoc>(agents.iter().map(|agent| agent.runtime_id.to_string())).await?;
		let workspace = &self.workspace().workspace;
		let closed = workspace.state == Lifecycle::Archived || workspace.stopped.is_some();
		let mut marks = Vec::with_capacity(agents.len());
		for (agent, out) in agents.iter().zip(left_out) {
			let archived = agent.state == AgentState::Archived;
			let found = [
				(closed, StartObstacle::Workspace),
				(archived, StartObstacle::Archived),
				(out.giver || !work.may_give, StartObstacle::Giver),
				(out.originator, StartObstacle::Originator),
				(work.reviewers.contains(agent.id.as_str()), StartObstacle::Reviewer),
				(!archived && (agent.state != AgentState::Active || !agent.enabled), StartObstacle::Paused),
				(!self.can_work(agent).await?, StartObstacle::Disconnected),
			];
			let obstacles: Vec<_> = found.into_iter().filter(|(stands, _)| *stands).map(|(_, what)| what).collect();
			let allowed = !obstacles.iter().any(|obstacle| obstacle.refuses());
			marks.push(Some(MayStart { allowed, obstacles }));
		}
		Ok(marks)
	}
}
