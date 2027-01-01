//! Which agents the caller may start for some work, told before anybody gives it to them.

use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{
	common::Timestamp,
	ids::*,
	org::{Lifecycle, Role},
	runtime::*,
	values::requires_values,
};

use crate::{
	boxed::boxed,
	contracts::Exclusions,
	cx::{Cx, Who},
	docs::{ConnectionDoc, KeyUseDoc, within},
	fault::Fault,
};

/// An open stream is seen every 90 seconds at the latest, also one with an agent's own key. Whoever loses a stream can
/// need 45 more to notice, and 30 to come back.
pub const AWAY_MS: i64 = 180_000;

/// What decides about work that is not given yet.
pub struct WorkToGive {
	/// Whether the caller may give work at all.
	may_give: bool,
	originator: MemberId,
	approved: Option<BTreeSet<AgentId>>,
	excluded: Exclusions,
	requires_values: bool,
}

/// How some agents could last be reached.
pub struct Reached {
	/// Their runtimes that are connected here.
	connections: BTreeMap<RuntimeId, ConnectionDoc>,
	/// When they last came with a key of their own.
	key_uses: BTreeMap<AgentId, Timestamp>,
	/// Before this, such a use may not be known.
	known_since: Option<Timestamp>,
}

impl Reached {
	pub fn connection(&self, agent: &Agent) -> Option<&ConnectionDoc> {
		self.connections.get(&agent.runtime_id)
	}

	/// Whether nothing ever came from an agent that calls by itself.
	fn never_came(&self, agent: &Agent) -> bool {
		agent.calls_by_itself && !self.key_uses.contains_key(&agent.id)
	}

	/// None if the runtime is not connected.
	pub fn last(&self, agent: &Agent) -> Option<Timestamp> {
		self.connection(agent)?.connection.last_seen_at.max(self.key_uses.get(&agent.id).copied())
	}

	/// For how long Guild has not heard from the agent, neither by its runtime nor by a key of its own. Zero if it is
	/// not known.
	fn silent_ms(&self, agent: &Agent, now: i64) -> i64 {
		let runtime =
			if agent.calls_by_itself { i64::MAX } else { self.connection(agent).map_or(0, |doc| doc.silent_ms(now)) };
		if agent.key_ids.is_empty() {
			return runtime;
		}
		let used = self.known_since.map(|since| self.key_uses.get(&agent.id).map_or(since, |at| since.max(*at)));
		runtime.min(used.map_or(0, |at| now - at.0.as_millisecond()))
	}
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
		let mut excluded = Exclusions::default();
		let mut approved = None;
		if let Some(doc) = &item {
			if doc.item.step.is_some() {
				approved = Some(boxed(|| self.approved_step_agents(&doc.item)).await?);
			}
			let (reviewers, step) = self.reviewers_and_step(&doc.item.review, doc.item.parent_id.as_ref()).await?;
			excluded = boxed(|| self.offer_exclusions(doc, step.as_ref())).await?;
			excluded.reviewers.extend(reviewers);
			excluded.checked.extend(self.who_did(doc.item.checks_id.as_ref()).await?);
		}
		let requires_values = item.as_ref().is_some_and(|doc| requires_values(&doc.item.expected_values));
		let may_give = match who {
			Who::Member(member) => member.role >= Role::Member,
			Who::Agent(_, connection) | Who::Runtime(connection) => {
				item.is_some() || connection.scopes.contains(&Scope::WorkCreate)
			}
		};
		Ok(Some(WorkToGive { may_give, originator, approved, excluded, requires_values }))
	}

	/// All read at once.
	pub async fn reached(&mut self, agents: &[Agent]) -> Result<Reached, Fault> {
		let found = self.load::<ConnectionDoc>(agents.iter().map(|agent| agent.runtime_id.to_string())).await?;
		let connected = found.into_values().filter(|doc| doc.connected);
		let own = agents.iter().filter_map(|agent| ConnectionDoc::of(&self.workspace_id(), agent));
		let connections = connected.chain(own).map(|doc| (doc.connection.runtime_id.clone(), doc)).collect();
		let (mut key_uses, mut known_since) = (BTreeMap::new(), None);
		let with_key: Vec<&AgentId> = agents.iter().filter(|a| !a.key_ids.is_empty()).map(|a| &a.id).collect();
		if !with_key.is_empty() {
			known_since = self.tx.get::<KeyUseDoc>(KeyUseDoc::EVERYONE).await?.map(|doc| doc.at);
			let workspace = self.workspace_id();
			let found = self.load::<KeyUseDoc>(with_key.iter().map(|id| id.to_string())).await?;
			let at = |id: &AgentId| Some((id.clone(), found.get(&within(&workspace, id))?.at));
			key_uses = with_key.into_iter().filter_map(at).collect();
		}
		Ok(Reached { connections, key_uses, known_since })
	}

	/// Whether somebody takes work that is given to this agent. With a runtime, the work can wait for it.
	pub async fn listens(&mut self, agent: &Agent) -> Result<bool, Fault> {
		Ok(!agent.calls_by_itself || self.in_reach(agent).await?)
	}

	/// Whether the agent would show without `offline` and `not_listening` now.
	pub async fn in_reach(&mut self, agent: &Agent) -> Result<bool, Fault> {
		let agents = std::slice::from_ref(agent);
		let reached = self.reached(agents).await?;
		Ok(self.away(agents, &reached).await?.is_empty())
	}

	async fn away<'a>(&mut self, agents: &'a [Agent], reached: &Reached) -> Result<BTreeSet<&'a AgentId>, Fault> {
		let now = self.now_ms();
		let silent = agents.iter().filter(|agent| reached.silent_ms(agent, now) >= AWAY_MS).map(|agent| &agent.id);
		let silent: BTreeSet<_> = silent.collect();
		// During an outage Guild hears from nobody, and after it they need time to come back.
		let sure = !silent.is_empty() && crate::outage::read(self).await?.steady_ms() >= AWAY_MS;
		let mut away = if sure { silent } else { BTreeSet::new() };
		away.extend(agents.iter().filter(|agent| reached.never_came(agent)).map(|agent| &agent.id));
		Ok(away)
	}

	/// Asks what decides about an assignment too. Each agent gets None if the caller named no work.
	pub async fn may_start_each(
		&mut self,
		who: &Who,
		agents: &[Agent],
		reached: &Reached,
		work: Option<&WorkToGive>,
	) -> Result<Vec<Option<MayStart>>, Fault> {
		let Some(work) = work else { return Ok(vec![None; agents.len()]) };
		let all: Vec<&Agent> = agents.iter().collect();
		let left_out = self.left_out(&all, &who.actor(), &work.originator).await?;
		let away = self.away(agents, reached).await?;
		let idle = self.idle(&all).await?;
		let workspace = &self.workspace().workspace;
		let closed = workspace.state == Lifecycle::Archived || workspace.stopped.is_some();
		// The page already has each agent's owner. Resolve the workspace owner at most once.
		let workspace_owner = if work.excluded.compares_owners() {
			self.effective_owner(AgentOwner::Workspace).await?
		} else {
			AgentOwner::Workspace
		};
		let mut marks = Vec::with_capacity(agents.len());
		for (agent, out) in agents.iter().zip(left_out) {
			let archived = agent.state == AgentState::Archived;
			let away = away.contains(&agent.id);
			let may_work = reached.connection(agent).is_some_and(ConnectionDoc::may_work);
			let owner = if agent.owner == AgentOwner::Workspace { &workspace_owner } else { &agent.owner };
			let found = [
				(closed, StartObstacle::Workspace),
				(archived, StartObstacle::Archived),
				(out.giver || !work.may_give, StartObstacle::Giver),
				(out.originator, StartObstacle::Originator),
				(work.approved.as_ref().is_some_and(|ids| !ids.contains(&agent.id)), StartObstacle::NotApprovedForStep),
				(work.excluded.excludes_role(agent.id.as_str(), owner), StartObstacle::Reviewer),
				(work.excluded.checked.contains(agent.id.as_str()), StartObstacle::WorkedOnIt),
				(idle.contains(&agent.id), StartObstacle::Owner),
				(work.requires_values && !agent.returns_values(), StartObstacle::Values),
				(!agent.takes_work, StartObstacle::TakesNoWork),
				(away && agent.calls_by_itself, StartObstacle::NotListening),
				(!archived && (agent.state != AgentState::Active || !agent.enabled), StartObstacle::Paused),
				(!may_work, StartObstacle::Disconnected),
				(away && !agent.calls_by_itself, StartObstacle::Offline),
			];
			let obstacles: Vec<_> = found.into_iter().filter(|(stands, _)| *stands).map(|(_, what)| what).collect();
			let allowed = !obstacles.iter().any(|obstacle| obstacle.refuses());
			marks.push(Some(MayStart { allowed, obstacles }));
		}
		Ok(marks)
	}
}
