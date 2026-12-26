//! Which agents the caller may start for some work, told before anybody gives it to them.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{
	ids::*,
	org::{Lifecycle, Role},
	runtime::*,
	values::requires_values,
};

use crate::{
	cx::{Cx, Who},
	docs::ConnectionDoc,
	fault::Fault,
};

/// An open stream is seen every 90 seconds at the latest. A runtime whose stream breaks off can need 45 more to
/// notice, and 30 to come back.
pub const AWAY_MS: i64 = 180_000;

/// What decides about work that is not given yet.
pub struct WorkToGive {
	/// Whether the caller may give work at all.
	may_give: bool,
	originator: MemberId,
	reviewers: BTreeSet<String>,
	requires_values: bool,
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
		let requires_values = item.as_ref().is_some_and(|doc| requires_values(&doc.item.expected_values));
		let may_give = match who {
			Who::Member(member) => member.role >= Role::Member,
			Who::Agent(_, connection) | Who::Runtime(connection) => {
				item.is_some() || connection.scopes.contains(&Scope::WorkCreate)
			}
		};
		Ok(Some(WorkToGive { may_give, originator, reviewers, requires_values }))
	}

	/// Their runtimes that are connected here, all read at once.
	pub async fn connections_of(&mut self, agents: &[Agent]) -> Result<BTreeMap<RuntimeId, ConnectionDoc>, Fault> {
		let found = self.load::<ConnectionDoc>(agents.iter().map(|agent| agent.runtime_id.to_string())).await?;
		let connected = found.into_values().filter(|doc| doc.connected);
		Ok(connected.map(|doc| (doc.connection.runtime_id.clone(), doc)).collect())
	}

	async fn offline<'a>(
		&mut self,
		connections: &'a BTreeMap<RuntimeId, ConnectionDoc>,
	) -> Result<BTreeSet<&'a RuntimeId>, Fault> {
		let now = self.now_ms();
		let silent = connections.iter().filter(|(_, doc)| doc.silent_ms(now) >= AWAY_MS).map(|(id, _)| id);
		let silent: BTreeSet<_> = silent.collect();
		// During an outage Guild hears from nobody, and after it they need time to come back.
		let sure = !silent.is_empty() && crate::outage::read(self).await?.steady_ms() >= AWAY_MS;
		Ok(if sure { silent } else { BTreeSet::new() })
	}

	/// Asks what decides about an assignment too. Each agent gets None if the caller named no work.
	pub async fn may_start_each(
		&mut self,
		who: &Who,
		agents: &[Agent],
		connections: &BTreeMap<RuntimeId, ConnectionDoc>,
		work: Option<&WorkToGive>,
	) -> Result<Vec<Option<MayStart>>, Fault> {
		let Some(work) = work else { return Ok(vec![None; agents.len()]) };
		let all: Vec<&Agent> = agents.iter().collect();
		let left_out = self.left_out(&all, &who.actor(), &work.originator).await?;
		let offline = self.offline(connections).await?;
		let idle = self.idle(&all).await?;
		let workspace = &self.workspace().workspace;
		let closed = workspace.state == Lifecycle::Archived || workspace.stopped.is_some();
		let mut marks = Vec::with_capacity(agents.len());
		for (agent, out) in agents.iter().zip(left_out) {
			let archived = agent.state == AgentState::Archived;
			let may_work = connections.get(&agent.runtime_id).is_some_and(ConnectionDoc::may_work);
			// An agent with a key of its own hears of its work without the runtime.
			let offline = agent.key_ids.is_empty() && offline.contains(&agent.runtime_id);
			let found = [
				(closed, StartObstacle::Workspace),
				(archived, StartObstacle::Archived),
				(out.giver || !work.may_give, StartObstacle::Giver),
				(out.originator, StartObstacle::Originator),
				(work.reviewers.contains(agent.id.as_str()), StartObstacle::Reviewer),
				(idle.contains(&agent.id), StartObstacle::Owner),
				(work.requires_values && !agent.returns_values(), StartObstacle::Values),
				(!archived && (agent.state != AgentState::Active || !agent.enabled), StartObstacle::Paused),
				(!may_work, StartObstacle::Disconnected),
				(offline, StartObstacle::Offline),
			];
			let obstacles: Vec<_> = found.into_iter().filter(|(stands, _)| *stands).map(|(_, what)| what).collect();
			let allowed = !obstacles.iter().any(|obstacle| obstacle.refuses());
			marks.push(Some(MayStart { allowed, obstacles }));
		}
		Ok(marks)
	}
}
