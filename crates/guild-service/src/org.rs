//! Workspaces, members, runtimes, connections and agents.

use std::collections::BTreeSet;

use guild_contract::{
	CONTRACT_VERSION,
	ask::{PassReason, StopReason},
	common::*,
	error::ErrorCode,
	event::*,
	ids::*,
	inbox::{Me, Membership, OwnerChange},
	lifecycle::{Cause, Status},
	org::*,
	runtime::*,
	work::*,
};
use guild_rules::members::{self, Answer, By};

use crate::{
	app::fits,
	background::ATTEMPT_MS,
	boxed::boxed,
	cx::{Cx, Pages, Reply, Who},
	docs::*,
	erasure::ERASED,
	fault::{Fault, not_found, refuse},
	invitations::{end_all, end_beyond},
	kept_out::{closed_to, let_in},
	memberships::{can_work, highest, role_here, rule},
	runtimes::{check_external_id, tie},
	starts::WorkToGive,
	store::Query,
	switches::{Offs, agent_of},
	teams::{frozen, take},
	texts::Clean,
	work::open_decision,
};

/// More than any person looks through.
const MOST_PLACES: usize = 1000;

fn first() -> Revision {
	Revision(1)
}

pub fn next(revision: Revision) -> Revision {
	Revision(revision.0 + 1)
}

pub fn forbidden(why: &str) -> Fault {
	refuse(ErrorCode::Forbidden, why)
}

fn needs(least: Role) -> Fault {
	forbidden(&format!("This needs the role `{}` or higher.", word(least)))
}

fn nobody() -> BTreeSet<String> {
	BTreeSet::new()
}

impl Cx<'_> {
	/// The caller must be a member with at least this role.
	pub async fn enter_as(&mut self, least: Role) -> Result<Member, Fault> {
		match self.enter().await? {
			Who::Member(member) if member.role >= least => Ok(member),
			_ => Err(needs(least)),
		}
	}

	/// The caller's own record, if they name themselves. This asks NyxID for no role.
	async fn own_record(&mut self, subject: &str) -> Result<Option<MemberDoc>, Fault> {
		if self.call().caller.subject != subject || self.call().headers.contains_key("acting-as") {
			return Ok(None);
		}
		self.load_workspace(self.segment("workspace_id")).await?;
		self.tx.get(&within(&self.workspace_id(), subject)).await
	}

	async fn runtime_agents(&mut self, runtime: &RuntimeId) -> Result<Vec<AgentDoc>, Fault> {
		self.tx.find(Query::default().is("runtime", within(&self.workspace_id(), runtime))).await
	}

	pub async fn connection_changed(&mut self, doc: &ConnectionDoc) -> Result<Sequence, Fault> {
		let connection = &doc.connection;
		let body = EventBody::ConnectionUpdated(ConnectionChanged {
			runtime_id: connection.runtime_id.clone(),
			revision: connection.revision,
			scopes: connection.scopes.clone(),
			connected: doc.connected,
			delivery_state: connection.delivery_state,
		});
		let id = connection.runtime_id.to_string();
		self.emit(&id, BTreeSet::from([id.clone()]), body).await
	}

	pub async fn agent_changed(&mut self, agent: &Agent, fields: Vec<String>) -> Result<(), Fault> {
		let body = EventBody::AgentUpdated(AgentChanged {
			change: Changed { id: agent.id.clone(), revision: agent.revision, fields },
			runtime_id: agent.runtime_id.clone(),
			external_id: agent.external_id.clone(),
			state: agent.state,
			removed: agent.removed.is_some(),
		});
		let id = agent.id.to_string();
		self.emit(&id, BTreeSet::from([id.clone()]), body).await?;
		Ok(())
	}

	/// Whether NyxID names this person as an admin of the organization that owns the workspace.
	fn leads_organization(&self, subject: &str) -> Result<bool, Fault> {
		let owner = &self.workspace().workspace.owner;
		Ok(self.standing(owner, subject)? == Some(Some(OrganizationRole::Admin)))
	}

	/// Refuses to give this person another role, or to take them out, if the caller may not do it.
	async fn may_change_role(
		&mut self,
		caller: &Member,
		subject: &str,
		held: Option<Role>,
		wanted: Option<Role>,
	) -> Result<(), Fault> {
		let own = caller.subject == subject;
		// Whoever leaves needs no role, so this asks NyxID for none.
		let leads = !(own && wanted.is_none()) && self.leads_organization(&caller.subject)?;
		let by = By { role: rule(caller.role), leads, own };
		let why = match members::change(by, held.map(rule), wanted.map(rule)) {
			Answer::Yes => return Ok(()),
			Answer::IfAnotherOwner => {
				if another_owner(self, subject).await?.is_some() {
					return Ok(());
				}
				let why = match wanted {
					Some(_) => "The last owner must stay an owner.",
					None => "This is the last owner, and a workspace always has one. Make someone else an owner first.",
				};
				return Err(refuse(ErrorCode::InvalidState, why));
			}
			Answer::NeedsAdmin => return Err(needs(Role::Admin)),
			Answer::NeedsOwner if wanted.is_none() => "Only an owner may remove an owner.",
			Answer::NeedsOwner => "Only an owner may grant or remove `owner`.",
			Answer::NeedsOwnerForAdmin => "Only an owner may grant or remove `admin`.",
		};
		Err(forbidden(why))
	}

	/// Who the workspace belongs to from now on, if `loses` stops being an owner and it needs someone else.
	async fn heir(
		&mut self,
		loses: Option<&Member>,
		(field, named): (&str, Option<&str>),
	) -> Result<Option<Member>, Fault> {
		let refused = |why: &str| Err(Fault::field(field, why));
		let mut owners = vec![];
		let stays = match (loses, self.workspace().workspace.owner.clone()) {
			(None, _) | (_, Owner::Organization(_)) => true,
			(Some(loses), Owner::Person(owner)) => {
				let active = Query::default().is("active", self.workspace_id().as_str());
				let active: Vec<MemberDoc> = self.tx.find(active).await?;
				let others = active.into_iter().map(|doc| doc.member);
				owners = others.filter(|other| other.role == Role::Owner && other.id != loses.id).collect();
				owners.iter().any(|other| other.subject == owner)
			}
		};
		match named {
			None if stays => Ok(None),
			None if owners.len() > 1 => refused(
				"is missing. The workspace belongs to this person. Name the owner it belongs to from now on, because there are several",
			),
			None => Ok(owners.pop()),
			Some(_) if stays => refused("is not needed, because the workspace goes to nobody else with this"),
			Some(named) => {
				match owners.into_iter().find(|other| other.subject == named || other.id.as_str() == named) {
					None => refused("is no other active owner of this workspace"),
					heir => Ok(heir),
				}
			}
		}
	}

	/// Gives the workspace to this owner. They have not agreed yet to pay for its own agents, so those stop and
	/// are switched off until they do. [`Cx::with_new_owner`] does it for one that is archived, and `putAgent` for
	/// a new one.
	pub async fn pass_on(&mut self, from: MemberId, to: &Member) -> Result<(), Fault> {
		let id = self.workspace_id();
		let now = self.time();
		// An erasure has said it already, with its own id.
		self.owner_change.get_or_insert(OwnerChange {
			workspace_id: id.clone(),
			erasure_id: None,
			from_member_id: from,
			to_member_id: to.id.clone(),
		});
		let doc = self.change_workspace();
		doc.workspace.owner = Owner::Person(to.subject.clone());
		(doc.owner_since, doc.owner_agreed) = (Some(now), false);
		doc.same_prefix = false;
		let had_external_id = doc.workspace.external_id.take().is_some();
		let prefix = prefix_key(doc);
		let taken: Vec<WorkspaceDoc> = self.tx.find(Query::default().is("prefix", prefix).limit(1)).await?;
		self.change_workspace().same_prefix = taken.iter().any(|doc| doc.workspace.id != id);
		let fields = if had_external_id { &["owner", "external_id"][..] } else { &["owner"] };
		workspace_changed(self, fields).await?;
		self.changed_fields.extend(fields.iter().map(|field| (*field).to_owned()));
		let mut agents: Vec<AgentDoc> = self.tx.find(Query::default().is("active", id.as_str())).await?;
		agents.retain(|doc| doc.agent.owner == AgentOwner::Workspace);
		let ids: Vec<String> = agents.iter().map(|doc| doc.agent.id.to_string()).collect();
		for doc in agents {
			let mut offs = Offs::of(&doc);
			offs.add(self.switched_off(OffReason::NewOwner));
			self.switch(doc, offs).await?;
		}
		self.stop_agents(ids, "The workspace has a new owner.").await
	}

	/// These agents do nothing for now. Their runs end, which counts as no attempt, and a person answers for them.
	async fn stop_agents(&mut self, ids: Vec<String>, why: &str) -> Result<(), Fault> {
		for run in self.tx.find::<RunDoc>(Query::default().one_of("active_holder", ids.clone())).await? {
			let item = self.item(&run.run.work_item_id).await?;
			boxed(|| self.interrupt(item, why)).await?;
		}
		self.pass_on_asks_to(ids, PassReason::AgentStopped).await
	}

	/// The agent as it is since the workspace went to a new owner. That step writes to no agent of the workspace
	/// that is archived, because there can be any number of them.
	pub fn with_new_owner(&self, mut doc: AgentDoc) -> AgentDoc {
		let of_workspace = doc.agent.owner == AgentOwner::Workspace && doc.agent.state == AgentState::Archived;
		let since = self.workspace().owner_since.filter(|_| of_workspace);
		let missed = since.filter(|since| doc.archived_at.is_none_or(|at| at.0 < since.0));
		if let Some(at) = missed {
			doc.archived_at = Some(at);
			let mut offs = Offs::of(&doc);
			offs.add(SwitchedOff { reason: OffReason::NewOwner, by: None, at });
			doc.agent.enabled = false;
			(doc.agent.switched_off, doc.also_off) = offs.split();
			(doc.agent.revision, doc.agent.updated_at) = (next(doc.agent.revision), at);
		}
		doc
	}

	/// Whether the workspace has a new owner who has agreed to pay for none of its agents yet.
	pub fn unasked(&self) -> bool {
		self.workspace().owner_since.is_some() && !self.workspace().owner_agreed
	}

	/// Who switched something off now, and why.
	pub fn switched_off(&self, reason: OffReason) -> SwitchedOff {
		SwitchedOff { reason, by: Some(self.actor.clone()), at: self.time() }
	}

	/// Leaves the agent off for these reasons, or on without one.
	pub async fn switch(&mut self, mut doc: AgentDoc, offs: Offs) -> Result<Agent, Fault> {
		let (on, (off, also_off)) = (offs.is_empty(), offs.split());
		let mut fields = vec![];
		if doc.agent.enabled != on {
			fields.push("enabled".to_owned());
		}
		if doc.agent.switched_off != off {
			fields.push("switched_off".into());
		}
		let known = std::mem::replace(&mut doc.also_off, also_off) == doc.also_off;
		if fields.is_empty() {
			if !known {
				self.tx.put(&doc).await?;
			}
			return Ok(doc.agent);
		}
		(doc.agent.enabled, doc.agent.switched_off) = (on, off);
		doc.agent.revision = next(doc.agent.revision);
		doc.agent.updated_at = self.time();
		self.tx.put(&doc).await?;
		self.agent_changed(&doc.agent, fields).await?;
		if !on {
			self.pass_on_asks_of(&doc.agent).await?;
		}
		self.recheck_queue_of(doc.agent.id.as_str()).await?;
		self.recheck_teams_of(doc.agent.id.as_str()).await?;
		Ok(doc.agent)
	}

	/// Puts the names of the changed fields into the audit record.
	fn note_changes<T: serde::Serialize>(&mut self, old: &T, new: &T) {
		self.changed_fields.extend(differences(old, new).into_iter().filter(|name| name != "revision"));
	}

	/// Ends the agent's runs and takes its open work away. Its id and history stay.
	pub async fn archive_agent(&mut self, mut doc: AgentDoc) -> Result<(), Fault> {
		if let Some(removed) = &mut doc.agent.removed {
			// Its runtime withdrew it, the connection ended or its owner left.
			if removed.on_restore != AgentState::Archived {
				removed.on_restore = AgentState::Archived;
				self.save_agent_state(&mut doc, vec!["removed".into()]).await?;
			}
			return Ok(());
		}
		if doc.agent.state == AgentState::Archived {
			return Ok(());
		}
		self.archive(doc, vec![]).await
	}

	async fn remove_agent(&mut self, mut doc: AgentDoc, by: MemberId) -> Result<(), Fault> {
		doc.agent.removed = Some(AgentRemoval { at: self.time(), by: Some(by), on_restore: doc.agent.state });
		self.changed_fields.push("removed".into());
		if doc.agent.state == AgentState::Archived {
			return self.save_agent_state(&mut doc, vec!["removed".into()]).await;
		}
		self.changed_fields.push("state".into());
		self.archive(doc, vec!["removed".into()]).await
	}

	async fn save_agent_state(&mut self, doc: &mut AgentDoc, fields: Vec<String>) -> Result<(), Fault> {
		doc.agent.revision = next(doc.agent.revision);
		doc.agent.updated_at = self.time();
		self.tx.put(doc).await?;
		self.agent_changed(&doc.agent, fields).await
	}

	async fn archive(&mut self, mut doc: AgentDoc, mut fields: Vec<String>) -> Result<(), Fault> {
		doc.agent.state = AgentState::Archived;
		doc.archived_at = Some(self.time());
		fields.push("state".into());
		self.save_agent_state(&mut doc, fields).await?;
		if self.workspace().workspace.coordinator.as_ref() == Some(&doc.agent.id) {
			self.change_workspace().workspace.coordinator = None;
			workspace_changed(self, &["coordinator"]).await?;
		}
		boxed(|| self.orphan(doc.agent.id.as_str(), "The agent was archived.")).await
	}

	/// Takes away what the agent's new `access` or owner does not allow, as if the agent were gone for it.
	async fn enforce_access(&mut self, agent: &Agent) -> Result<(), Fault> {
		let id = agent.id.as_str();
		let mut denied = Vec::new();
		let theirs = self.tx.keys_of::<ItemDoc>(Query::default().is("assignee", id).is("open", 1)).await?;
		self.tx.load::<ItemDoc>(theirs.clone()).await?;
		for key in theirs {
			if let Some(item) = self.tx.get(&key).await?
				&& !self.may_do(agent, &item).await?
			{
				denied.push(key);
			}
		}
		let why = "The agent's `access` does not allow this work any more.";
		self.take_away_all(denied, why).await?;
		for run in self.tx.find::<RunDoc>(Query::default().is("active_holder", id)).await? {
			let item = self.item(&run.run.work_item_id).await?;
			if !self.may_do(agent, &item).await? {
				boxed(|| self.interrupt(item, why)).await?;
			}
		}
		self.pass_on_asks_without_access(agent).await
	}

	/// Takes open work away from an assignee that is gone. Settling then tells someone.
	async fn orphan(&mut self, assignee: &str, why: &str) -> Result<(), Fault> {
		// What is running comes first, however much more there is.
		for run in self.tx.find::<RunDoc>(Query::default().is("active_holder", assignee)).await? {
			let item = self.item(&run.run.work_item_id).await?;
			if item.item.assignee.as_ref().map(assignee_id) == Some(assignee) {
				boxed(|| self.take_away(item, why)).await?;
			} else {
				boxed(|| self.interrupt(item, why)).await?;
			}
		}
		boxed(|| self.empty_queue_of(assignee, why)).await?;
		self.recheck_teams_of(assignee).await?;
		boxed(|| self.pass_on_asks(assignee)).await
	}

	/// The same for many, by their keys. Each can be large, so it holds one at a time.
	pub async fn take_away_all(&mut self, items: Vec<String>, why: &str) -> Result<(), Fault> {
		self.tx.load::<ItemDoc>(items.clone()).await?;
		for key in items {
			if let Some(item) = self.tx.get(&key).await? {
				boxed(|| self.take_away(item, why)).await?;
			}
		}
		Ok(())
	}

	pub async fn take_away(&mut self, mut item: ItemDoc, why: &str) -> Result<(), Fault> {
		if item.item.status.is_terminal() {
			return Ok(());
		}
		let keep = item.must_keep_holder();
		let can_accept = keep
			&& item.item.result.is_some()
			&& (item.item.status == Status::InReview || open_decision(&item.item).is_some());
		// A claimed order with `end` cannot return to its department.
		// Only a result already awaiting approval may outlive its holder.
		if item.item.step.is_some() && !can_accept {
			if !keep && let Some(department) = self.step_department(&item.item).await? {
				if item.item.run_id.is_some() {
					self.end_run(&mut item, RunState::Revoked, |_| {}).await?;
				}
				let giver = item.given_by.take();
				self.set_assignee(&mut item, Some(department)).await?;
				item.given_by = giver;
				// The previous worker's retry delay must not postpone the routing question.
				item.ready_ms = 0;
				item.back = Some(Back { declined_reason: None, unclaimed: true });
				if item.item.status == Status::Waiting {
					if item.item.result.take().is_some() {
						boxed(|| self.pending_step(&item, None)).await?;
					}
					boxed(|| self.close_rest(&item, None)).await?;
				}
				return self.go(&mut item, Cause::Reassign, Some(why.into())).await;
			}
			if !keep && item.item.status == Status::Waiting {
				self.go(&mut item, Cause::Resume, None).await?;
			}
			item.item.failure = Some(Failure { code: "assignee_gone".into(), message: why.into() });
			return boxed(|| self.close(item, Cause::PermanentFailure, Some(why.into()))).await;
		}
		let router = if keep {
			if !can_accept {
				return boxed(|| self.close(item, Cause::PermanentFailure, Some(why.to_owned()))).await;
			}
			None
		} else {
			self.router_for(&item.item).await?
		};
		item.claimed_as = None;
		item.item.assignee = router.as_ref().and_then(|router| router.assignee());
		boxed(|| self.workers_changed(&item, None)).await?;
		if router.is_some() {
			item.back = Some(Back { declined_reason: None, unclaimed: true });
		} else {
			item.assignee_gone = true;
		}
		if item.item.run_id.is_some() {
			self.end_run(&mut item, RunState::Revoked, |_| {}).await?;
			// It goes to a leader or a person at once, so the wait of a normal return does not apply.
			item.item.returns += 1;
			self.go(&mut item, Cause::Restart, Some(why.to_owned())).await
		} else {
			self.edited(&mut item, &["assignee"]).await
		}
	}

	/// Ends a run on work that was given to a department, so someone else there can take it.
	pub async fn interrupt(&mut self, mut item: ItemDoc, why: &str) -> Result<(), Fault> {
		// Ending a parent may already have canceled this child in the same batch.
		if item.item.status.is_terminal() {
			return Ok(());
		}
		self.end_run(&mut item, RunState::Revoked, |_| {}).await?;
		self.again(&mut item, Cause::Restart, false, Some(why.to_owned())).await
	}

	/// Whether the agent's runtime may still act for it here.
	pub async fn has_runtime(&mut self, agent: &Agent) -> Result<bool, Fault> {
		Ok(self.working_connection(agent).await?.is_some())
	}

	/// What the agent acts through, if it may.
	pub async fn working_connection(&mut self, agent: &Agent) -> Result<Option<Connection>, Fault> {
		let workspace = self.workspace_id();
		let doc = match ConnectionDoc::of(&workspace, agent) {
			None => self.tx.get(&within(&workspace, &agent.runtime_id)).await?,
			own => own,
		};
		Ok(doc.filter(ConnectionDoc::may_work).map(|doc| doc.connection))
	}

	/// This person cannot work here any more. Whoever takes their place as the escalation contact gets what was
	/// asked of them there, because nothing can be put to them now. Their agents do nothing until they can again.
	async fn steps_back(&mut self, person: &Member, successor: MemberId) -> Result<(), Fault> {
		if self.workspace().workspace.escalation_contact == person.id {
			self.change_workspace().workspace.escalation_contact = successor;
			workspace_changed(self, &["escalation_contact"]).await?;
		}
		if self.app.contracts {
			// Close assigned steps before passing on questions. Nobody else
			// can answer a decision in the approved member's place.
			let id = person.id.as_str();
			let why = "The person assigned to this step can no longer work here.";
			let assigned = Query::default().is("assignee", id).is("open", 1);
			let steps = self
				.tx
				.sift(assigned, |doc: ItemDoc| doc.item.step.is_some().then(|| crate::store::Doc::key(&doc)))
				.await?;
			boxed(|| self.take_away_all(steps, why)).await?;
			// A claim on an open department offer keeps the department as assignee.
			for run in self.tx.find::<RunDoc>(Query::default().is("active_holder", id)).await? {
				let item = self.item(&run.run.work_item_id).await?;
				if item.item.step.is_some() {
					boxed(|| self.interrupt(item, why)).await?;
				}
			}
		}
		boxed(|| self.pass_on_asks_to(vec![person.id.to_string()], PassReason::Gone)).await?;
		let agents: Vec<AgentDoc> = self.tx.find(Query::default().is("owner", person.id.as_str())).await?;
		let ids = agents.into_iter().map(|doc| doc.agent.id.to_string()).collect();
		boxed(|| self.stop_agents(ids, "The agent's owner may not work here any more.")).await
	}
}

pub async fn get_me(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let caller = &cx.call().caller;
	let subject = Query::default().is("subject", caller.subject.as_str());
	let members: Vec<MemberDoc> = cx.tx.find(subject.limit(MOST_PLACES)).await?;
	let mut partial = members.len() == MOST_PLACES;
	let mut all = Vec::new();
	for MemberDoc { workspace_id, member, .. } in members {
		let workspace: Option<WorkspaceDoc> = cx.tx.get(workspace_id.as_str()).await?;
		let workspace = workspace.ok_or_else(|| Fault::Internal("a member has no workspace".into()))?;
		all.push((workspace.workspace, member));
	}
	cx.need(all.iter().map(|(workspace, member)| (&workspace.owner, member.subject.as_str())))?;
	let mut memberships = Vec::new();
	for (workspace, member) in all {
		if let Some(member) = cx.here(&workspace.owner, member)? {
			let (workspace_id, workspace_name) = (workspace.id, workspace.name);
			memberships.push(Membership { workspace_id, workspace_name, member_id: member.id, role: member.role });
		}
	}
	let theirs = Query::default().is("for", subject_key(&caller.subject));
	let runtimes: Vec<RuntimeDoc> = cx.tx.find(theirs.limit(MOST_PLACES)).await?;
	partial |= runtimes.len() == MOST_PLACES;
	let runtimes = runtimes.into_iter().map(|d| d.runtime.id).collect();
	let (subject, person_present) = (caller.subject.clone(), caller.person_present);
	let version = Some(CONTRACT_VERSION.to_owned());
	Reply::json(200, &Me { subject, person_present, memberships, runtimes, partial, version })
}

/// Where the person is a member, and what their organizations open to them. Also whether there can be more.
async fn places(
	cx: &mut Cx<'_>,
	subject: &str,
	organizations: &[String],
) -> Result<(Vec<WorkspacePlace>, bool), Fault> {
	let mut all: Vec<(Workspace, Option<Member>)> = Vec::new();
	let mut partial = false;
	for MemberDoc { workspace_id, member, .. } in cx.tx.find(Query::default().is("subject", subject)).await? {
		let doc: Option<WorkspaceDoc> = cx.tx.get(workspace_id.as_str()).await?;
		all.extend(doc.map(|doc| (doc.workspace, Some(member))));
	}
	if !organizations.is_empty() {
		let theirs = Query::default().one_of("organization", organizations.iter().map(String::as_str));
		let theirs: Vec<WorkspaceDoc> = cx.tx.find(theirs.limit(MOST_PLACES)).await?;
		partial = theirs.len() == MOST_PLACES;
		let mut open: Vec<Workspace> = theirs.into_iter().map(|doc| doc.workspace).collect();
		open.retain(|workspace| workspace.organization_access == Some(OrganizationAccess::Members));
		cx.tx.load::<MemberDoc>(open.iter().map(|workspace| within(&workspace.id, subject))).await?;
		let closed = closed_to(&mut cx.tx, subject, open.iter().map(|workspace| &workspace.id)).await?;
		for workspace in open.into_iter().filter(|workspace| !closed.contains(&workspace.id)) {
			// Whoever has a record is listed above, or was removed.
			if cx.tx.get::<MemberDoc>(&within(&workspace.id, subject)).await?.is_none() {
				all.push((workspace, None));
			}
		}
	}
	cx.need(all.iter().map(|(workspace, _)| (&workspace.owner, subject)))?;
	let mut places = Vec::new();
	for (workspace, member) in all {
		let entered = member.is_some();
		let role = match member {
			Some(member) => cx.here(&workspace.owner, member)?.map(|member| member.role),
			None => role_here(Some(Role::Member), cx.standing(&workspace.owner, subject)?.and_then(highest)),
		};
		let Workspace { id, name, owner, state, external_id, .. } = workspace;
		places.extend(role.map(|role| WorkspacePlace { id, name, owner, state, role, entered, external_id }));
	}
	Ok((places, partial))
}

pub async fn get_my_workspaces(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let call = cx.call();
	let subject = call.caller.subject.clone();
	let organizations = call.profile.as_ref().and_then(|profile| profile.organizations.clone());
	let ids: Vec<String> = organizations.iter().flatten().map(|one| one.id.clone()).collect();
	let (workspaces, partial) = places(cx, &subject, &ids).await?;
	let name = call.profile.as_ref().and_then(|profile| profile.name.clone());
	Reply::json(200, &MyWorkspaces { subject, name, organizations, workspaces, partial })
}

pub async fn find_workspaces(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	if !cx.app.directory_accounts.contains(&cx.call().caller.subject) {
		return Err(forbidden("This service account may not ask where people can work."));
	}
	let wanted: FindWorkspaces = cx.body()?;
	cx.target = Some(wanted.subject.clone());
	let owners: Vec<Owner> = wanted.organization_ids.iter().cloned().map(Owner::Organization).collect();
	cx.need(owners.iter().map(|owner| (owner, wanted.subject.as_str())))?;
	let mut can_create_for = Vec::new();
	for (owner, id) in owners.iter().zip(&wanted.organization_ids) {
		if cx.standing(owner, &wanted.subject)? == Some(Some(OrganizationRole::Admin)) && !can_create_for.contains(id) {
			can_create_for.push(id.clone());
		}
	}
	let (workspaces, partial) = places(cx, &wanted.subject, &wanted.organization_ids).await?;
	Reply::json(200, &FoundWorkspaces { workspaces, can_create_for, partial })
}

fn most_workspaces(cx: &Cx<'_>, owner: &Owner) -> u32 {
	match owner {
		Owner::Person(_) => cx.app.limits.workspaces_per_person,
		Owner::Organization(_) => cx.app.limits.workspaces_per_organization,
	}
}

pub async fn create_workspace(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let wanted: CreateWorkspace = cx.body()?;
	Clean::default().name("/name", &wanted.name)?;
	let subject = cx.call().caller.subject.clone();
	match &wanted.owner {
		Owner::Person(id) if *id == subject => {}
		Owner::Person(_) => return Err(forbidden("A person can create a workspace only for themselves.")),
		Owner::Organization(_) if cx.call().caller.operator => {}
		Owner::Organization(_) if cx.standing(&wanted.owner, &subject)? == Some(Some(OrganizationRole::Admin)) => {}
		Owner::Organization(_) => {
			let why = "Only an admin of the organization or a platform administrator can create a workspace for it.";
			return Err(forbidden(why));
		}
	}
	let organization_access = access_of(&wanted.owner, wanted.organization_access)?;
	let organization_access = match &wanted.owner {
		Owner::Organization(_) => Some(organization_access.unwrap_or(OrganizationAccess::Members)),
		Owner::Person(_) => None,
	};
	let owner = owner_key(&wanted.owner);
	cx.room_for_another::<WorkspaceDoc>(&owner, most_workspaces(cx, &wanted.owner), StopReason::WorkspacesPerOwner)
		.await?;
	cx.free_external_id::<WorkspaceDoc>(&owner, wanted.external_id.as_deref(), "workspace of this owner").await?;
	cx.app.limits.check(&wanted.limits)?;
	let workspace_id: WorkspaceId = cx.id();
	let mut doc = MemberDoc::new(workspace_id.clone(), cx.id(), subject, Role::Owner, cx.time());
	if let Some(named) = cx.named() {
		doc.rename(named);
	}
	let member = &doc.member;
	let workspace = Workspace {
		id: workspace_id.clone(),
		revision: first(),
		owner: wanted.owner,
		external_id: wanted.external_id,
		name: wanted.name,
		key_prefix: wanted.key_prefix,
		state: Lifecycle::Active,
		escalation_contact: member.id.clone(),
		coordinator: None,
		spend_unit: wanted.spend_unit.unwrap_or_else(|| "credit".into()),
		limits: wanted.limits,
		organization_access,
		questions_to_people: wanted.questions_to_people.unwrap_or_default(),
		stopped: None,
		extensions: wanted.extensions,
		created_at: cx.time(),
		updated_at: cx.time(),
	};
	cx.new_workspace(workspace.clone());
	let prefix = crate::store::Doc::index(cx.workspace()).remove(0).1;
	let taken: Vec<WorkspaceDoc> = cx.tx.find(Query::default().is("prefix", prefix).limit(1)).await?;
	if !taken.is_empty() {
		return Err(refuse(ErrorCode::AlreadyExists, "This owner already has a workspace with this `key_prefix`."));
	}
	cx.actor = Actor::Member(member.id.clone());
	cx.tx.put(&doc).await?;
	let change = Changed { id: workspace_id.clone(), revision: first(), fields: vec![] };
	let body = EventBody::WorkspaceCreated(WorkspaceChanged { change, state: Lifecycle::Active, stopped: false });
	cx.emit(workspace_id.as_str(), nobody(), body).await?;
	Reply::json(201, &workspace)
}

/// Only the workspace of an organization has this setting.
fn access_of(owner: &Owner, wanted: Option<OrganizationAccess>) -> Result<Option<OrganizationAccess>, Fault> {
	if wanted.is_some() && !matches!(owner, Owner::Organization(_)) {
		return Err(Fault::field("/organization_access", "is only for a workspace of an organization"));
	}
	Ok(wanted)
}

/// Someone who answers for the organization becomes an owner, whatever happened to the others and however many
/// members there are.
pub async fn recover_workspace(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.load_workspace(cx.segment("workspace_id")).await?;
	let subject = cx.call().caller.subject.clone();
	let workspace = cx.workspace().workspace.clone();
	match cx.standing(&workspace.owner, &subject)?.flatten() {
		Some(OrganizationRole::Admin) => {}
		Some(_) => return Err(forbidden("Only an admin of the organization can do this.")),
		None => return Err(not_found()),
	}
	let doc: Option<MemberDoc> = cx.tx.get(&within(&workspace.id, &subject)).await?;
	let member = match doc {
		Some(doc) if doc.member.active && doc.member.role == Role::Owner => doc.member,
		had => seat(cx, had, subject, Role::Owner, None).await?,
	};
	cx.actor = Actor::Member(member.id.clone());
	let contact = workspace.escalation_contact;
	if !cx.able(&contact).await? {
		cx.changed_fields.push("escalation_contact".into());
		cx.change_workspace().workspace.escalation_contact = member.id.clone();
		workspace_changed(cx, &["escalation_contact"]).await?;
		cx.pass_on_asks(contact.as_str()).await?;
	}
	Reply::json(200, &cx.with_effective_role(member)?)
}

pub async fn get_workspace(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.enter().await?;
	Reply::json(200, &cx.workspace().workspace)
}

/// Every runtime that is connected, also one that may not read everything.
async fn runtimes_in(cx: &mut Cx<'_>) -> Result<BTreeSet<String>, Fault> {
	let connected = Query::default().is("workspace", cx.workspace_id().as_str());
	let connected: Vec<ConnectionDoc> = cx.tx.find(connected).await?;
	Ok(connected.into_iter().map(|doc| doc.connection.runtime_id.to_string()).collect())
}

pub async fn workspace_changed(cx: &mut Cx<'_>, fields: &[&str]) -> Result<(), Fault> {
	let time = cx.time();
	let workspace = &mut cx.change_workspace().workspace;
	workspace.revision = next(workspace.revision);
	workspace.updated_at = time;
	let (id, revision, state) = (workspace.id.clone(), workspace.revision, workspace.state);
	let stopped = workspace.stopped.is_some();
	let seen_by = if fields.contains(&"stopped") { runtimes_in(cx).await? } else { nobody() };
	let fields = fields.iter().map(|f| (*f).to_owned()).collect();
	let change = Changed { id: id.clone(), revision, fields };
	let body = EventBody::WorkspaceUpdated(WorkspaceChanged { change, state, stopped });
	cx.emit(id.as_str(), seen_by, body).await?;
	Ok(())
}

pub async fn update_workspace(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let caller = cx.enter_as(Role::Admin).await?;
	let wanted: UpdateWorkspace = cx.body()?;
	let old = &cx.workspace().workspace;
	if caller.role != Role::Owner && wanted.state.is_some_and(|state| state != old.state) {
		return Err(forbidden("Only an owner may archive a workspace or use it again."));
	}
	cx.if_match(old.revision)?;
	if let Some(change) = &wanted.limits
		&& crate::work::raises_workspace_limits(&old.limits, change)
	{
		cx.need_person()?;
	}
	frozen(old.state, wanted.state, "workspace")?;
	let clean = Clean::default().keeps([&old.name]);
	wanted.name.iter().try_for_each(|name| clean.name("/name", name))?;
	// A form can send back what it did not change, also if someone could not be chosen for it any more.
	let had = cx.workspace().workspace.clone();
	if let Some(contact) = wanted.escalation_contact.as_ref().filter(|contact| **contact != had.escalation_contact)
		&& !cx.able(contact).await?
	{
		return Err(Fault::field("/escalation_contact", "is not an active agent or member of this workspace"));
	}
	if let Some(Some(id)) = &wanted.coordinator {
		if !wanted.coordinator_reads_all {
			let why = "must be true, because the coordinator can read all work of the workspace";
			return Err(Fault::field("/coordinator_reads_all", why));
		}
		if had.coordinator.as_ref() != Some(id) {
			let found: Option<AgentDoc> = cx.tx.get(&within(&cx.workspace_id(), id)).await?;
			let found = found.map(|doc| doc.agent).filter(|agent| agent.state == AgentState::Active);
			let found =
				found.ok_or_else(|| Fault::field("/coordinator", "is not an active agent of this workspace"))?;
			cx.can_be_chosen(&found, "/coordinator").await?;
		}
	}
	access_of(&cx.workspace().workspace.owner, wanted.organization_access)?;
	let had = had.coordinator;
	let mut changed = cx.workspace().workspace.clone();
	let access = wanted.organization_access.filter(|new| Some(*new) != changed.organization_access);
	let mut fields = take!(
		wanted into changed,
		name escalation_contact coordinator limits questions_to_people state extensions
	);
	fits(&changed.extensions)?;
	if access.is_some() {
		changed.organization_access = access;
		fields.push("organization_access");
	}
	if fields.contains(&"limits") {
		cx.app.limits.check(&changed.limits)?;
	}
	if fields.contains(&"state") && changed.state == Lifecycle::Active {
		let most = most_workspaces(cx, &changed.owner);
		let owner = owner_key(&changed.owner);
		cx.room_for_another::<WorkspaceDoc>(&owner, most, StopReason::WorkspacesPerOwner).await?;
	}
	if !fields.is_empty() {
		cx.change_workspace().workspace = changed;
		cx.changed_fields.extend(fields.iter().map(|f| (*f).to_owned()));
		workspace_changed(cx, &fields).await?;
		if wanted.state == Some(Lifecycle::Archived) {
			end_all(cx).await?;
			cx.withdraw_questions(None).await?;
		}
		if fields.contains(&"coordinator")
			&& let Some(old) = had
		{
			cx.new_coordinator(&old).await?;
		}
		if fields.contains(&"limits") || fields.contains(&"coordinator") {
			cx.look_at_queue_again().await?;
		}
	}
	Reply::json(200, &cx.workspace().workspace)
}

pub async fn list_members(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.look_around().await?;
	let query: PageQuery = cx.query()?;
	let members = Query::default().is("workspace", cx.workspace_id().as_str());
	let mut pages = Pages::<MemberDoc, Member>::new(members, query.limit, query.cursor)?;
	let owner = cx.workspace().workspace.owner.clone();
	let mut asked = false;
	while let Some(doc) = pages.next(cx).await? {
		if !std::mem::replace(&mut asked, true) {
			// One question to NyxID for the whole page, which the first read brings.
			let page = std::iter::once(&doc).chain(pages.ahead()).filter(|doc| doc.member.active);
			cx.need(page.map(|doc| (&owner, doc.member.subject.as_str())))?;
		}
		pages.add(cx.with_effective_role(doc.member)?);
	}
	pages.reply(cx)
}

pub async fn another_owner(cx: &mut Cx<'_>, except: &str) -> Result<Option<Member>, Fault> {
	let members: Vec<MemberDoc> = cx.tx.find(Query::default().is("workspace", cx.workspace_id().as_str())).await?;
	let mut members = members.into_iter().map(|d| d.member);
	Ok(members.find(|m| m.active && m.role == Role::Owner && m.subject != except))
}

pub async fn member_changed(cx: &mut Cx<'_>, member: &Member, fields: &[&str]) -> Result<(), Fault> {
	let fields = fields.iter().map(|f| (*f).to_owned()).collect();
	let change = Changed { id: member.id.clone(), revision: member.revision, fields };
	let body = EventBody::MemberUpdated(MemberChanged { change, active: member.active });
	cx.emit(member.id.as_str(), nobody(), body).await?;
	Ok(())
}

pub async fn put_member(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let subject = cx.segment("subject").to_owned();
	let caller = match cx.enter().await? {
		Who::Member(member) if member.role >= Role::Admin || member.subject == subject => member,
		_ => return Err(needs(Role::Admin)),
	};
	let wanted: PutMember = cx.body()?;
	if subject.starts_with(ERASED) {
		return Err(Fault::field("subject", "stands for a person who was erased"));
	}
	let key = within(&cx.workspace_id(), &subject);
	let existing: Option<MemberDoc> = cx.tx.get(&key).await?;
	let as_it_is = existing.as_ref().map(|doc| &doc.member).filter(|member| {
		member.active
			&& (member.role, &member.display_name) == (wanted.role, &wanted.display_name)
			&& (wanted.role < Role::Owner || wanted.new_owner.is_none())
	});
	if caller.role < Role::Admin {
		// Whoever stepped down may have lost the answer, and then gets the same one again.
		let member = as_it_is.ok_or_else(|| needs(Role::Admin))?;
		return Reply::json(200, &cx.with_effective_role(member.clone())?);
	}
	let held = existing.as_ref().filter(|d| d.member.active).map(|d| d.member.role);
	if held.is_none_or(|held| wanted.role > held) {
		cx.may_get(&subject, wanted.role)?;
	}
	cx.may_change_role(&caller, &subject, held, Some(wanted.role)).await?;
	if let Some(member) = as_it_is {
		return Reply::json(200, &cx.with_effective_role(member.clone())?);
	}
	let loses =
		existing.as_ref().map(|doc| &doc.member).filter(|_| held == Some(Role::Owner) && wanted.role < Role::Owner);
	let heir = cx.heir(loses, ("/new_owner", wanted.new_owner.as_deref())).await?;
	if held.is_none() {
		cx.room_here::<MemberDoc>(StopReason::MembersPerWorkspace).await?;
	}
	let clean = Clean::default().keeps(existing.iter().map(|doc| &doc.member.display_name));
	clean.name("/display_name", &wanted.display_name)?;
	let member = seat(cx, existing, subject, wanted.role, Some(wanted.display_name)).await?;
	if held.is_some_and(|held| held >= Role::Member) && member.role < Role::Member {
		let successor = successor(cx, &caller, &member, heir.as_ref()).await?;
		boxed(|| cx.steps_back(&member, successor)).await?;
	}
	// After that, because the questions of its agents go to the escalation contact.
	if let Some(heir) = heir {
		cx.pass_on(member.id.clone(), &heir).await?;
	}
	end_beyond(cx, &member).await?;
	Reply::json(200, &cx.with_effective_role(member)?)
}

/// Who becomes the escalation contact if this person was it: whoever sends them away, or else an owner.
async fn successor(
	cx: &mut Cx<'_>,
	caller: &Member,
	person: &Member,
	heir: Option<&Member>,
) -> Result<MemberId, Fault> {
	if caller.id != person.id {
		return Ok(caller.id.clone());
	}
	let owner = match heir {
		Some(heir) => Some(heir.clone()),
		None => another_owner(cx, &person.subject).await?,
	};
	owner.map(|owner| owner.id).ok_or_else(|| Fault::Internal("a workspace has no owner".into()))
}

/// Gives the person this role, also if they are new or were here before. `chosen` is the name that an admin gave
/// them. Without it, they come in by themselves.
pub async fn seat(
	cx: &mut Cx<'_>,
	existing: Option<MemberDoc>,
	subject: String,
	role: Role,
	chosen: Option<String>,
) -> Result<Member, Fault> {
	let old = existing.as_ref().map(|doc| doc.member.clone());
	if old.is_none() {
		let_in(cx, &subject).await?;
	}
	let new = || MemberDoc::new(cx.workspace_id(), cx.id(), subject, role, cx.time());
	let mut doc = existing.unwrap_or_else(new);
	match chosen {
		// Whoever changes only the role sends the name that is there.
		Some(name) if name == doc.member.display_name => {}
		Some(name) => (doc.member.display_name, doc.named_ms) = (name, None),
		None => {
			cx.named().map(|named| doc.rename(named));
		}
	}
	let worked = old.as_ref().is_some_and(|old| old.active && old.role >= Role::Member);
	let fields: &[&str] = match old {
		Some(old) => {
			(doc.member.role, doc.member.active, doc.member.revision) = (role, true, next(old.revision));
			cx.note_changes(&old, &doc.member);
			&["role", "display_name", "active"]
		}
		None => {
			cx.changed_fields.extend(["active", "display_name", "role"].map(str::to_owned));
			&[]
		}
	};
	cx.tx.put(&doc).await?;
	let member = doc.member;
	if cx.actor == Actor::System {
		// Nobody gave them the role in this request, so they came in by themselves.
		cx.actor = Actor::Member(member.id.clone());
	}
	member_changed(cx, &member, fields).await?;
	cx.recheck_teams_of(member.id.as_str()).await?;
	if worked != (member.role >= Role::Member) {
		if worked {
			cx.recheck_queue_of(member.id.as_str()).await?;
		}
		cx.recheck_agents_of(&member.id).await?;
	}
	Ok(member)
}

/// An admin removes others. Everyone can take themselves out, and needs no role for it. So it also works for someone
/// who has none in NyxID any more, and while NyxID does not say which one.
pub async fn remove_member(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let subject = cx.segment("subject").to_owned();
	let (caller, doc) = match cx.own_record(&subject).await? {
		// Whoever takes themselves out may have lost the answer, and then gets the same one again.
		Some(doc) if !doc.member.active => return Ok(Reply::empty()),
		Some(doc) => {
			// Passing on open questions must not make this person wait for another member's role.
			cx.asks = false;
			cx.actor = Actor::Member(doc.member.id.clone());
			(doc.member.clone(), doc)
		}
		None => {
			let caller = match cx.enter().await? {
				// Someone new can leave an open workspace too, and then stays out.
				Who::Member(member) if member.role >= Role::Admin || member.subject == subject => member,
				_ => return Err(needs(Role::Admin)),
			};
			let doc: Option<MemberDoc> = cx.tx.get(&within(&cx.workspace_id(), &subject)).await?;
			(caller, doc.ok_or_else(not_found)?)
		}
	};
	let RemoveMember { new_owner } = cx.query()?;
	if !doc.member.active {
		return Ok(Reply::empty());
	}
	cx.may_change_role(&caller, &subject, Some(doc.member.role), None).await?;
	let owner = Some(&doc.member).filter(|member| member.role == Role::Owner);
	let heir = cx.heir(owner, ("new_owner", new_owner.as_deref())).await?;
	let successor = successor(cx, &caller, &doc.member, heir.as_ref()).await?;
	let id = doc.member.id.clone();
	boxed(|| leave(cx, doc, successor)).await?;
	// After that, because the questions of its agents go to the new escalation contact.
	if let Some(heir) = heir {
		cx.pass_on(id, &heir).await?;
	}
	Ok(Reply::empty())
}

/// Takes the person out. The successor becomes the escalation contact if this person was it.
pub async fn leave(cx: &mut Cx<'_>, mut doc: MemberDoc, successor: MemberId) -> Result<(), Fault> {
	doc.member.active = false;
	cx.changed_fields.push("active".into());
	doc.member.revision = next(doc.member.revision);
	cx.tx.put(&doc).await?;
	if cx.workspace().workspace.escalation_contact == doc.member.id {
		cx.change_workspace().workspace.escalation_contact = successor;
		workspace_changed(cx, &["escalation_contact"]).await?;
	}
	member_changed(cx, &doc.member, &["active"]).await?;
	end_beyond(cx, &doc.member).await?;
	let agents: Vec<AgentDoc> = cx.tx.find(Query::default().is("owner", doc.member.id.as_str())).await?;
	for agent in agents {
		boxed(|| cx.archive_agent(agent)).await?;
	}
	let runtimes: Vec<RuntimeDoc> = cx.tx.find(Query::default().is("for", subject_key(&doc.member.subject))).await?;
	for RuntimeDoc { runtime, .. } in runtimes {
		if runtime.visibility == RuntimeVisibility::Private
			&& runtime.owner_subject.as_ref() == Some(&doc.member.subject)
		{
			boxed(|| disconnect(cx, &runtime.id)).await?;
		}
	}
	cx.disable_triggers_of(&doc.member.id).await?;
	boxed(|| cx.orphan(doc.member.id.as_str(), "The person left the workspace.")).await
}

/// The path of an address for pushes can hold a secret of the receiver.
fn hide_details(runtime: &mut Runtime) {
	runtime.external_id = None;
	if let Delivery::Push { url, .. } = &mut runtime.delivery {
		*url = url::Url::parse(url).map_or_else(|_| String::new(), |url| url.origin().ascii_serialization());
	}
}

pub async fn list_runtimes(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let query: ExternalIdQuery = cx.query()?;
	let subject = &cx.call().caller.subject;
	let runtimes = match &query.external_id {
		Some(id) => Query::default().is("external", external_key(subject, id)),
		None => Query::default().one_of("for", [subject_key(subject), EVERYONE.to_owned()]),
	};
	let keep = |mut doc: RuntimeDoc| {
		if !doc.belongs_to(subject) {
			hide_details(&mut doc.runtime);
		}
		Some(doc.runtime)
	};
	cx.page(runtimes, query.limit, query.cursor, keep).await
}

pub async fn get_runtime(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let id: RuntimeId = cx.path_id("runtime_id")?;
	let subject = &cx.call().caller.subject;
	let mut doc: RuntimeDoc = cx.tx.get(id.as_str()).await?.ok_or_else(not_found)?;
	if !doc.belongs_to(subject) {
		if doc.runtime.visibility != RuntimeVisibility::Public && !shares_workspace(cx, &id, subject).await? {
			return Err(not_found());
		}
		hide_details(&mut doc.runtime);
	}
	Reply::json(200, &doc.runtime)
}

/// Whether the runtime is connected to a workspace that this subject is a member of.
async fn shares_workspace(cx: &mut Cx<'_>, runtime: &RuntimeId, subject: &str) -> Result<bool, Fault> {
	let connections: Vec<ConnectionDoc> = cx.tx.find(Query::default().is("runtime", runtime.as_str())).await?;
	for doc in connections {
		let workspace = doc.connection.workspace_id;
		if let Some(member) = cx.tx.get::<MemberDoc>(&within(&workspace, subject)).await? {
			let owner = cx.owner_of(&workspace).await?;
			if cx.here(&owner, member.member)?.is_some() {
				return Ok(true);
			}
		}
	}
	Ok(false)
}

pub async fn list_connections(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.enter().await?;
	let query: PageQuery = cx.query()?;
	let connections = Query::default().is("workspace", cx.workspace_id().as_str());
	cx.page(connections, query.limit, query.cursor, |doc: ConnectionDoc| Some(doc.connection)).await
}

pub(crate) fn check_visibility(cx: &Cx<'_>, visibility: Option<RuntimeVisibility>) -> Result<RuntimeVisibility, Fault> {
	let visibility = visibility.unwrap_or(RuntimeVisibility::Private);
	if visibility == RuntimeVisibility::Public && !cx.call().caller.operator {
		return Err(forbidden("Only a platform administrator can create a `public` runtime."));
	}
	Ok(visibility)
}

pub async fn create_runtime(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let wanted: CreateRuntime = cx.body()?;
	Clean::default().name("/name", &wanted.name)?;
	let visibility = check_visibility(cx, wanted.visibility)?;
	cx.app.push.check(&wanted.delivery)?;
	let subject = cx.call().caller.subject.clone();
	if visibility == RuntimeVisibility::Private {
		let most = cx.app.limits.runtimes_per_person;
		cx.room_for_another::<RuntimeDoc>(&subject, most, StopReason::RuntimesPerPerson).await?;
	} else {
		cx.one_at_a_time::<RuntimeDoc>(&subject).await?;
	}
	cx.free_external_id::<RuntimeDoc>(&subject, wanted.external_id.as_deref(), "runtime of yours").await?;
	let runtime = Runtime {
		id: cx.id(),
		revision: first(),
		external_id: wanted.external_id,
		name: wanted.name,
		principal: Some(wanted.principal.unwrap_or_else(|| subject.clone())),
		owner_subject: Some(subject),
		visibility,
		delivery: wanted.delivery,
		state: Lifecycle::Active,
		created_at: cx.time(),
		updated_at: cx.time(),
	};
	let secret = matches!(runtime.delivery, Delivery::Push { .. }).then(|| cx.app.new_signing_secret());
	let sealed = secret.iter().map(|secret| cx.app.keys.seal::<RuntimeDoc>(runtime.id.as_str(), secret));
	let secrets = sealed.map(|sealed| Ok(SealedSecret { sealed: sealed?, expires_ms: None }));
	let secrets = secrets.collect::<Result<_, Fault>>()?;
	cx.tx.put(&RuntimeDoc { runtime: runtime.clone(), secrets }).await?;
	let signing_secret = secret.map(|secret| IssuedSecret { secret, previous_expires_at: None });
	Reply::json(201, &RuntimeAndSecret { runtime, signing_secret })
}

pub async fn list_runtime_connections(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let id: RuntimeId = cx.path_id("runtime_id")?;
	let doc: Option<RuntimeDoc> = cx.tx.get(id.as_str()).await?;
	let subject = &cx.call().caller.subject;
	let own = doc.map(|doc| doc.runtime).filter(|runtime| {
		// The owner of a private runtime is in every workspace that connects it. A public one is connected by
		// strangers too, and only the product that serves them sees who they are.
		let owns = runtime.owner_subject.as_ref() == Some(subject) && runtime.visibility == RuntimeVisibility::Private;
		runtime.state == Lifecycle::Active && (runtime.principal.as_ref() == Some(subject) || owns)
	});
	own.ok_or_else(not_found)?;
	let query: PageQuery = cx.query()?;
	let connections = Query::default().is("runtime", id.as_str());
	cx.page(connections, query.limit, query.cursor, |doc: ConnectionDoc| Some(doc.connection)).await
}

pub async fn put_connection(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.enter_as(Role::Admin).await?;
	let mut wanted: PutConnection = cx.body()?;
	wanted.scopes.sort();
	wanted.scopes.dedup();
	let runtime_id: RuntimeId = cx.path_id("runtime_id")?;
	let runtime: Option<RuntimeDoc> = cx.tx.get(runtime_id.as_str()).await?;
	let runtime = runtime.map(|doc| doc.runtime).filter(|runtime| runtime.state == Lifecycle::Active);
	let runtime = runtime.ok_or_else(not_found)?;
	if runtime.visibility == RuntimeVisibility::Private {
		let owner: Option<MemberDoc> = cx.tx.get(&within(&cx.workspace_id(), owner_of(&runtime)?)).await?;
		owner.filter(|d| d.member.active).ok_or_else(not_found)?;
		if !cx.may_connect(&cx.workspace().workspace.owner, &runtime)? {
			return Err(not_found());
		}
	}
	let old: Option<ConnectionDoc> = cx.tx.get(&within(&cx.workspace_id(), &runtime_id)).await?;
	let before_reporter = old.as_ref().and_then(|doc| doc.connection.spend_reporter.clone());
	let spend_reporter = wanted.spend_reporter.unwrap_or_else(|| before_reporter.clone());
	let is_new = spend_reporter != before_reporter;
	if is_new && spend_reporter.as_ref().is_some_and(|id| !cx.app.spend_reporters.contains(id)) {
		return Err(Fault::field("/spend_reporter", "is not a service that this installation accepts spend from"));
	}
	let same = |d: &&ConnectionDoc| d.connected && d.connection.scopes == wanted.scopes && !is_new;
	if let Some(old) = old.as_ref().filter(same) {
		return Reply::json(200, &old.connection);
	}
	let was_connected = old.as_ref().is_some_and(|doc| doc.connected);
	// Delivery starts with the event that records the connection.
	let before = Sequence::new(cx.workspace().sequence).unwrap_or_else(|| unreachable!("it was stored"));
	let mut doc = match old {
		Some(old) if old.connected => old,
		// It still has to hear about the disconnection, so it goes on from where it was.
		Some(old) if old.closing.is_some() => {
			ConnectionDoc { connected: true, closing: None, batch: None, next_attempt_ms: 0, ..old }
		}
		old => ConnectionDoc {
			connection: Connection {
				workspace_id: cx.workspace_id(),
				runtime_id,
				revision: old.map_or(Revision(0), |d| d.connection.revision),
				scopes: vec![],
				delivery_state: DeliveryState::Healthy,
				acknowledged: before,
				last_acknowledged_at: None,
				last_seen_at: None,
				spend_reporter: None,
				created_at: cx.time(),
			},
			connected: true,
			streams: runtime.delivery == Delivery::Stream,
			closing: None,
			batch: None,
			failures: 0,
			failing_since_ms: None,
			next_attempt_ms: 0,
		},
	};
	cx.told.insert(doc.connection.runtime_id.to_string());
	let could_work = doc.connection.scopes.contains(&Scope::WorkPerform);
	if !was_connected {
		cx.changed_fields.push("connected".into());
	}
	if doc.connection.scopes != wanted.scopes {
		cx.changed_fields.push("scopes".into());
	}
	if is_new {
		cx.changed_fields.push("spend_reporter".into());
	}
	doc.connection.scopes = wanted.scopes;
	doc.connection.spend_reporter = spend_reporter;
	doc.connection.revision = next(doc.connection.revision);
	cx.tx.put(&doc).await?;
	if could_work && !doc.connection.scopes.contains(&Scope::WorkPerform) {
		let runtime = within(&cx.workspace_id(), &doc.connection.runtime_id);
		let runs: Vec<RunDoc> = cx.tx.find(Query::default().is("active_runtime", runtime)).await?;
		for run in runs {
			let item = cx.item(&run.run.work_item_id).await?;
			boxed(|| cx.interrupt(item, "The runtime may no longer work here.")).await?;
		}
	}
	for agent in cx.runtime_agents(&doc.connection.runtime_id).await? {
		cx.recheck_queue_of(agent.agent.id.as_str()).await?;
		cx.recheck_teams_of(agent.agent.id.as_str()).await?;
	}
	cx.connection_changed(&doc).await?;
	Reply::json(200, &doc.connection)
}

pub async fn remove_connection(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.enter_as(Role::Admin).await?;
	let runtime_id: RuntimeId = cx.path_id("runtime_id")?;
	let doc: Option<ConnectionDoc> = cx.tx.get(&within(&cx.workspace_id(), &runtime_id)).await?;
	doc.ok_or_else(not_found)?;
	disconnect(cx, &runtime_id).await?;
	Ok(Reply::empty())
}

/// Ends the connection and archives the runtime's agents here. The runtime still hears of it.
pub async fn disconnect(cx: &mut Cx<'_>, runtime_id: &RuntimeId) -> Result<(), Fault> {
	let doc: Option<ConnectionDoc> = cx.tx.get(&within(&cx.workspace_id(), runtime_id)).await?;
	let Some(mut doc) = doc.filter(|doc| doc.connected) else { return Ok(()) };
	for agent in cx.runtime_agents(runtime_id).await? {
		boxed(|| cx.archive_agent(agent)).await?;
	}
	doc.connected = false;
	doc.connection.revision = next(doc.connection.revision);
	cx.changed_fields.push("connected".into());
	if cx.holds_old_events(&doc).await? {
		cx.changed_fields.push("acknowledged".into());
	}
	doc.closing = Some(cx.connection_changed(&doc).await?);
	cx.tx.put(&doc).await
}

/// The connection in the path, for the runtime's own principal or a signed-in admin.
pub async fn managed_connection(cx: &mut Cx<'_>) -> Result<ConnectionDoc, Fault> {
	cx.acting_as()?;
	cx.load_workspace(cx.segment("workspace_id")).await?;
	let runtime_id: RuntimeId = cx.path_id("runtime_id")?;
	let own = cx.own_runtime(&runtime_id).await.is_ok();
	let doc: Option<ConnectionDoc> = cx.tx.get(&within(&cx.workspace_id(), &runtime_id)).await?;
	let doc = doc.filter(|d| d.connected).ok_or_else(not_found)?;
	if own {
		cx.actor = Actor::Runtime(runtime_id);
	} else {
		cx.enter_as(Role::Admin).await.map_err(|fault| match fault {
			Fault::Refused(refusal) if refusal.code == ErrorCode::Unauthenticated => not_found(),
			other => other,
		})?;
		cx.need_person()?;
		cx.runtime_app_refused = false;
	}
	Ok(doc)
}

pub async fn seek_connection(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let mut doc = managed_connection(cx).await?;
	let wanted: SeekConnection = cx.body()?;
	cx.changed_fields.push("acknowledged".into());
	doc.connection.acknowledged = cx.position("/acknowledged", wanted.acknowledged, cx.workspace().sequence)?;
	cx.not_gone(doc.connection.acknowledged).await?;
	let mut kept = cx.kept().await?;
	kept.writes += 1;
	cx.tx.put(&kept).await?;
	if doc.streams {
		// The old stream must not acknowledge what is about to be replayed.
		let runtime_id = doc.connection.runtime_id.clone();
		cx.told.insert(runtime_id.to_string());
		cx.tx.put(&StreamDoc::new(runtime_id, None)).await?;
	}
	doc.batch = None;
	// An attempt may be running, and no other may start before it ends.
	doc.next_attempt_ms = doc.next_attempt_ms.min(cx.now_ms() + ATTEMPT_MS);
	doc.failures = 0;
	doc.failing_since_ms = None;
	if doc.connection.delivery_state == DeliveryState::Retrying {
		doc.connection.delivery_state = DeliveryState::Healthy;
	}
	cx.tx.put(&doc).await?;
	Reply::json(200, &doc.connection)
}

pub async fn resume_connection(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let mut doc = managed_connection(cx).await?;
	let suspended = doc.connection.delivery_state == DeliveryState::Suspended;
	doc.next_attempt_ms = 0;
	doc.failures = 0;
	doc.failing_since_ms = None;
	doc.connection.delivery_state = DeliveryState::Healthy;
	if suspended {
		cx.changed_fields.push("delivery_state".into());
		doc.connection.revision = next(doc.connection.revision);
		cx.connection_changed(&doc).await?;
	}
	cx.tx.put(&doc).await?;
	Reply::json(200, &doc.connection)
}

/// The names of the top-level fields whose values differ.
fn differences<T: serde::Serialize>(old: &T, new: &T) -> Vec<String> {
	let fields = |record| serde_json::to_value(record).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default();
	let (old, new) = (fields(old), fields(new));
	let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
	names.into_iter().filter(|name| old.get(*name) != new.get(*name)).cloned().collect()
}

/// The runtime in the path, for its own principal and only while it may manage its agents here.
async fn agents_runtime(cx: &mut Cx<'_>) -> Result<(Runtime, Connection), Fault> {
	cx.load_workspace(cx.segment("workspace_id")).await?;
	let runtime_id: RuntimeId = cx.path_id("runtime_id")?;
	let runtime = cx.own_runtime(&runtime_id).await?;
	let connection: Option<ConnectionDoc> = cx.tx.get(&within(&cx.workspace_id(), &runtime_id)).await?;
	let connection = connection.filter(|d| d.connected).ok_or_else(not_found)?;
	if !connection.connection.scopes.contains(&Scope::AgentsManage) {
		return Err(forbidden("The connection has no `agents_manage` scope."));
	}
	cx.actor = Actor::Runtime(runtime_id);
	Ok((runtime, connection.connection))
}

/// The agent that this runtime registered under the `external_id` in the path.
async fn registered(cx: &mut Cx<'_>, runtime: &RuntimeId) -> Result<Option<AgentDoc>, Fault> {
	let external_id = cx.segment("external_id");
	let key = within(&cx.workspace_id(), format_args!("{runtime}/{external_id}"));
	let found: Vec<AgentDoc> = cx.tx.find(Query::default().is("external", key)).await?;
	Ok(found.into_iter().next().map(|doc| cx.with_new_owner(doc)))
}

/// A person may also be the principal. Keep a runtime's existing calls temporary unless the person says otherwise.
pub async fn archive_agent(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let query: ArchiveAgentQuery = cx.query()?;
	let runtime: RuntimeId = cx.path_id("runtime_id")?;
	let caller = &cx.call().caller;
	let as_runtime = query.as_person != Some(true)
		&& caller.agent_key.is_none()
		&& cx.header("acting-as").is_none_or(|id| id == runtime.as_str())
		&& cx
			.tx
			.get::<RuntimeDoc>(runtime.as_str())
			.await?
			.is_some_and(|doc| doc.runtime.principal.as_ref() == Some(&caller.subject));
	if as_runtime {
		agents_runtime(cx).await?;
		// A product can have forgotten everything but the id. It learns nothing about the registration.
		if let Some(doc) = registered(cx, &runtime).await? {
			cx.target = Some(doc.agent.id.to_string());
			if doc.agent.state != AgentState::Archived {
				cx.changed_fields.push("state".into());
			} else if doc.agent.removed.as_ref().is_some_and(|r| r.on_restore != AgentState::Archived) {
				cx.changed_fields.push("removed".into());
			}
			cx.archive_agent(doc).await?;
		}
	} else {
		let who = cx.enter().await?;
		cx.need_member(&who)?;
		let Who::Member(member) = who else { unreachable!() };
		let doc = registered(cx, &runtime)
			.await?
			.filter(|d| !d.agent.external_id.starts_with(ERASED))
			.ok_or_else(not_found)?;
		if member.role < Role::Admin && doc.agent.owner != AgentOwner::Member(member.id.clone()) {
			return Err(forbidden("Only the agent's owner or a workspace admin can remove it."));
		}
		cx.target = Some(doc.agent.id.to_string());
		if doc.agent.removed.is_none() {
			cx.remove_agent(doc, member.id).await?;
		}
	}
	Ok(Reply::empty())
}

/// Only lifts the person's removal. Any later withdrawal by a runtime, or a switch, still counts.
pub async fn restore_agent(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.enter_as(Role::Admin).await?;
	let id = cx.path_id("agent_id")?;
	let mut doc = cx.agent(&id).await?;
	cx.if_match(doc.agent.revision)?;
	cx.target = Some(id.to_string());
	if let Some(removed) = doc.agent.removed.take() {
		let mut fields = vec!["removed".to_owned()];
		if removed.on_restore != AgentState::Archived {
			cx.room_here::<AgentDoc>(StopReason::AgentsPerWorkspace).await?;
			if let AgentOwner::Member(owner) = &doc.agent.owner
				&& !cx.able(owner).await?
			{
				return Err(refuse(ErrorCode::InvalidState, "The agent's owner cannot work here."));
			}
			doc.agent.state = removed.on_restore;
			doc.archived_at = None;
			fields.push("state".into());
		}
		cx.changed_fields.extend(fields.clone());
		cx.save_agent_state(&mut doc, fields).await?;
		cx.recheck_queue_of(id.as_str()).await?;
		cx.recheck_teams_of(id.as_str()).await?;
	}
	Reply::json(200, &doc.agent)
}

/// The agent in the path, if it is one that calls by itself.
fn itself(cx: &Cx<'_>) -> Option<AgentId> {
	let id = AgentId::try_from(cx.segment("external_id").to_owned()).ok()?;
	(own_runtime_id(&id).as_str() == cx.segment("runtime_id")).then_some(id)
}

/// This agent, for the person who may register it again.
async fn changes_itself(cx: &mut Cx<'_>, id: &AgentId) -> Result<(AgentDoc, Member), Fault> {
	let who = cx.enter().await?;
	cx.need_member(&who)?;
	let (doc, _) = cx.managed_agent(&who, id).await?;
	let Who::Member(member) = who else { return Err(not_found()) };
	// It can have a runtime by now, or it was erased.
	if !doc.agent.calls_by_itself || doc.agent.external_id != id.as_str() {
		return Err(not_found());
	}
	Ok((doc, member))
}

/// What such an agent may do. An admin decides that for the connection of a runtime, so also here.
pub(crate) fn scopes_of_itself(
	member: &Member,
	wanted: Option<Vec<Scope>>,
	had: &[Scope],
) -> Result<Vec<Scope>, Fault> {
	let mut scopes = wanted.unwrap_or_default();
	if scopes.contains(&Scope::AgentsManage) {
		return Err(Fault::field("/scopes", "must not have `agents_manage`, which is for a runtime"));
	}
	scopes.push(Scope::WorkPerform);
	scopes.sort();
	scopes.dedup();
	let gets_more = scopes.iter().any(|scope| *scope != Scope::WorkPerform && !had.contains(scope));
	if gets_more && member.role < Role::Admin {
		return Err(forbidden("Only an owner or admin of the workspace gives an agent more than `work_perform`."));
	}
	Ok(scopes)
}

/// An agent that somebody may register, before anything is known about what it says of itself.
struct Registration {
	id: AgentId,
	runtime_id: RuntimeId,
	external_id: String,
	old: Option<AgentDoc>,
	/// None if a runtime runs it.
	scopes: Option<Vec<Scope>>,
	/// Its first key.
	key_id: Option<String>,
}

pub async fn put_agent(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	if let Some(id) = itself(cx) {
		let (old, member) = changes_itself(cx, &id).await?;
		let mut wanted: PutAgent = cx.body()?;
		let owner = agents_owner(cx, &wanted).await?;
		if owner != old.agent.owner {
			return Err(Fault::field("/owner", "never changes for an agent with `calls_by_itself`"));
		}
		let registration = Registration {
			runtime_id: old.agent.runtime_id.clone(),
			external_id: old.agent.external_id.clone(),
			scopes: Some(scopes_of_itself(&member, wanted.scopes.take(), &old.agent.scopes)?),
			id,
			old: Some(old),
			key_id: None,
		};
		return Reply::json(200, &boxed(|| register(cx, registration, owner, wanted)).await?);
	}
	let (runtime, connection) = agents_runtime(cx).await?;
	let wanted: PutAgent = cx.body()?;
	if wanted.scopes.is_some() {
		let why = "is only for an agent with `calls_by_itself`. For this one, the connection of its runtime has them";
		return Err(Fault::field("/scopes", why));
	}
	let private = runtime.visibility == RuntimeVisibility::Private;
	let theirs = match &wanted.owner {
		NewAgentOwner::Workspace => false,
		NewAgentOwner::Person(subject) => Some(subject) == runtime.owner_subject.as_ref(),
	};
	if private && !theirs {
		return Err(forbidden("An agent of a `private` runtime belongs to the runtime's owner."));
	}
	let owner = agents_owner(cx, &wanted).await?;
	let external_id = cx.segment("external_id").to_owned();
	if external_id.starts_with(ERASED) {
		return Err(Fault::field("external_id", "stands for an agent that was erased"));
	}
	let old = registered(cx, &runtime.id).await?;
	// Whoever has another one from before this rule keeps it.
	if old.is_none() {
		check_external_id("external_id", &external_id)?;
	}
	let id = old.as_ref().map_or_else(|| cx.id(), |doc| doc.agent.id.clone());
	let registration = Registration { id, runtime_id: runtime.id, external_id, old, scopes: None, key_id: None };
	let mut agent = boxed(|| register(cx, registration, owner, wanted)).await?;
	hide_remover(&Who::Runtime(Box::new(connection)), &mut agent);
	Reply::json(200, &agent)
}

/// Registers an agent that no runtime runs, together with its key.
pub async fn create_agent(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let member = cx.enter_as(Role::Member).await?;
	let CreateAgent { agent: mut wanted, key_id } = cx.body()?;
	let inside = |fault: Fault| fault.under("/agent");
	match &wanted.owner {
		NewAgentOwner::Workspace if member.role < Role::Admin => {
			return Err(forbidden("Only an owner or admin registers an agent for the workspace."));
		}
		NewAgentOwner::Person(subject) if *subject != member.subject => {
			return Err(forbidden("A person registers an agent of their own here, or one of the workspace."));
		}
		_ => {}
	}
	let owner = agents_owner(cx, &wanted).await.map_err(inside)?;
	cx.free_key("/key_id", &key_id).await?;
	let id: AgentId = cx.id();
	let registration = Registration {
		runtime_id: own_runtime_id(&id),
		external_id: id.to_string(),
		id,
		old: None,
		scopes: Some(scopes_of_itself(&member, wanted.scopes.take(), &[]).map_err(inside)?),
		key_id: Some(key_id),
	};
	Reply::json(201, &boxed(|| register(cx, registration, owner, wanted)).await.map_err(inside)?)
}

/// Whom the agent belongs to from now on.
async fn agents_owner(cx: &mut Cx<'_>, wanted: &PutAgent) -> Result<AgentOwner, Fault> {
	let NewAgentOwner::Person(subject) = &wanted.owner else { return Ok(AgentOwner::Workspace) };
	let member: Option<MemberDoc> = cx.tx.get(&within(&cx.workspace_id(), subject)).await?;
	let member = member.filter(|d| d.member.active);
	let member = member.ok_or_else(|| Fault::field("/owner/id", "is not an active member"))?.member;
	// An agent can be withdrawn, whatever happened to its owner.
	if wanted.state != Some(AgentState::Archived)
		&& let Some(held) = cx.standing(&cx.workspace().workspace.owner, subject)?
		&& !can_work(highest(held))
	{
		return Err(Fault::field("/owner/id", "may not work here, by their role in the organization"));
	}
	Ok(AgentOwner::Member(member.id))
}

async fn register(
	cx: &mut Cx<'_>,
	registration: Registration,
	owner: AgentOwner,
	wanted: PutAgent,
) -> Result<Agent, Fault> {
	let Registration { id, runtime_id, external_id, old, scopes, key_id } = registration;
	let mut clean = Clean::default();
	if let Some(Agent { name, skills, resources, .. }) = old.as_ref().map(|doc| &doc.agent) {
		let of_skills = skills.iter().flat_map(|skill| std::iter::once(&skill.name).chain(&skill.uri));
		clean = clean.keeps([name]).keeps(of_skills).keeps_resources(resources);
	}
	clean.name("/name", &wanted.name)?;
	clean.resources(&wanted.resources)?;
	for (i, skill) in wanted.skills.iter().enumerate() {
		clean.name(&format!("/skills/{i}/name"), &skill.name)?;
		skill.uri.iter().try_for_each(|uri| clean.address(&format!("/skills/{i}/uri"), uri))?;
	}
	// With another owner, the erasure would not find it any more.
	if let Some(AgentOwner::Member(id)) = old.as_ref().map(|doc| &doc.agent.owner)
		&& cx.member(id).await?.is_some_and(|owner| owner.subject.starts_with(ERASED))
	{
		return Err(refuse(ErrorCode::InvalidState, "The agent is being erased. Later, this registers a new one."));
	}
	let mut state = wanted.state.unwrap_or(AgentState::Active);
	let mut removed = old.as_ref().and_then(|doc| doc.agent.removed.clone());
	if state == AgentState::Archived
		&& scopes.is_some()
		&& let Some(old) = &old
	{
		// Only a person can change the registration of an agent that calls by itself.
		if let Actor::Member(by) = &cx.actor {
			removed.get_or_insert_with(|| AgentRemoval {
				at: cx.time(),
				by: Some(by.clone()),
				on_restore: old.agent.state,
			});
		}
	} else if let Some(removed) = &mut removed {
		removed.on_restore = state;
		state = AgentState::Archived;
	}
	if state != AgentState::Archived && old.as_ref().is_none_or(|d| d.agent.state == AgentState::Archived) {
		cx.room_here::<AgentDoc>(StopReason::AgentsPerWorkspace).await?;
	}
	let mut agent = Agent {
		id,
		revision: old.as_ref().map_or(first(), |d| d.agent.revision),
		runtime_id,
		external_id,
		name: wanted.name,
		description: wanted.description,
		model: wanted.model,
		owner,
		access: wanted.access.unwrap_or(AgentAccess::Owner),
		state,
		removed,
		enabled: old.as_ref().is_none_or(|d| d.agent.enabled),
		switched_off: old.as_ref().and_then(|d| d.agent.switched_off.clone()),
		calls_by_itself: scopes.is_some(),
		scopes: scopes.unwrap_or_default(),
		takes_work: wanted.takes_work.unwrap_or(true),
		max_concurrent_runs: wanted.max_concurrent_runs.unwrap_or(1),
		active_runs: old.as_ref().map_or(0, |d| d.agent.active_runs),
		capabilities: wanted.capabilities,
		supports: wanted.supports,
		skills: wanted.skills,
		resources: wanted.resources,
		key_ids: old.as_ref().map_or_else(Vec::new, |d| d.agent.key_ids.clone()),
		keys: old.as_ref().map_or_else(Vec::new, |d| d.agent.keys.clone()),
		extensions: wanted.extensions,
		created_at: old.as_ref().map_or(cx.time(), |d| d.agent.created_at),
		updated_at: old.as_ref().map_or(cx.time(), |d| d.agent.updated_at),
		last_seen_at: None,
		may_start: None,
	};
	if let Some(key_id) = key_id {
		tie(&mut agent, key_id, cx.time());
		cx.changed_fields.push("key_ids".into());
	}
	let mut offs = old.as_ref().map(Offs::of).unwrap_or_default();
	let was = old.as_ref().map(|old| agent_of(&old.agent.owner));
	// Who has to agree can change here, and the runtime did not cause that.
	let by_nobody = |reason| SwitchedOff { by: None, ..cx.switched_off(reason) };
	if offs.register(was, agent_of(&agent.owner), cx.unasked(), by_nobody) {
		agent.enabled = false;
	}
	let also_off;
	(agent.switched_off, also_off) = offs.split();
	let workspace_id = cx.workspace_id();
	// The record names the agent by the id that Guild gave it. The other one can name a person.
	cx.target = Some(agent.id.to_string());
	match &old {
		Some(old) => cx.note_changes(&old.agent, &agent),
		None => cx.changed_fields.extend(["name", "owner", "access", "state"].map(str::to_owned)),
	}
	match old {
		Some(old) if old.agent == agent => return Ok(agent),
		Some(old) if state == AgentState::Archived && old.agent.state != AgentState::Archived => {
			// Archiving bumps the revision and tells everyone, after the other fields are stored.
			agent.state = old.agent.state;
			let doc = AgentDoc { workspace_id, agent, archived_at: None, also_off };
			cx.tx.put(&doc).await?;
			let id = doc.agent.id.clone();
			let fields = if doc.agent.removed.is_some() { vec!["removed".into()] } else { vec![] };
			boxed(|| cx.archive(doc, fields)).await?;
			return Ok(cx.agent(&id).await?.agent);
		}
		Some(old) => {
			agent.revision = next(old.agent.revision);
			agent.updated_at = cx.time();
			let archived_at = old.archived_at.filter(|_| state == AgentState::Archived);
			cx.tx.put(&AgentDoc { workspace_id, agent: agent.clone(), archived_at, also_off }).await?;
			cx.agent_changed(&agent, differences(&old.agent, &agent)).await?;
			if !agent.enabled || agent.state == AgentState::Paused || !agent.takes_work {
				boxed(|| cx.pass_on_asks_of(&agent)).await?;
			}
			let new_owner = agent.owner != old.agent.owner;
			if new_owner && !cx.idle(&[&agent]).await?.is_empty() {
				// As when its owner becomes a viewer.
				let why = "The agent has a new owner, who may not work here.";
				boxed(|| cx.stop_agents(vec![agent.id.to_string()], why)).await?;
			}
			if (new_owner || agent.access != old.agent.access) && agent.access != AgentAccess::Workspace {
				boxed(|| cx.enforce_access(&agent)).await?;
			}
		}
		None => {
			let archived_at = (state == AgentState::Archived).then(|| cx.time());
			cx.tx.put(&AgentDoc { workspace_id, agent: agent.clone(), archived_at, also_off }).await?;
			cx.agent_changed(&agent, vec![]).await?;
		}
	}
	cx.recheck_queue_of(agent.id.as_str()).await?;
	cx.recheck_teams_of(agent.id.as_str()).await?;
	// Runs that ended no longer count.
	Ok(cx.agent(&agent.id).await?.agent)
}

fn hide_remover(who: &Who, agent: &mut Agent) {
	if !who.reads_directory()
		&& let Some(removal) = &mut agent.removed
	{
		removal.by = None;
	}
}

fn hide_resources(who: &Who, agent: &mut Agent) {
	hide_remover(who, agent);
	let own = match who {
		Who::Member(member) => member.role >= Role::Admin || agent.owner == AgentOwner::Member(member.id.clone()),
		Who::Agent(caller, _) => caller.id == agent.id,
		Who::Runtime(connection) => connection.runtime_id == agent.runtime_id,
	};
	if !own {
		agent.resources.clear();
		agent.key_ids.clear();
		agent.keys.clear();
	}
}

pub async fn list_agents(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: AgentQuery = cx.query()?;
	let work = cx.work_to_give(&who, &query).await?;
	let all = Query::default().is("workspace", cx.workspace_id().as_str());
	let mut pages = Pages::new(all, query.limit, query.cursor)?;
	while let Some(doc) = pages.next(cx).await? {
		let agent = cx.with_new_owner(doc).agent;
		if who.may_know(&agent) {
			// The page ends as soon as it is full, so this cannot wait until all are read.
			pages.add(agent);
		}
	}
	let agents = std::mem::take(&mut pages.items);
	pages.items = cx.agents_shown(&who, agents, work.as_ref()).await?;
	pages.reply(cx)
}

pub async fn get_agent(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let OneAgentQuery { may_start_for, originator_subject } = cx.query()?;
	let query = AgentQuery { may_start_for, originator_subject, ..Default::default() };
	let id: AgentId = cx.path_id("agent_id")?;
	let mut agent = Some(cx.agent(&id).await?.agent).filter(|agent| who.may_know(agent)).ok_or_else(not_found)?;
	if let Some(work) = cx.work_to_give(&who, &query).await? {
		return Reply::json(200, &cx.agents_shown(&who, vec![agent], Some(&work)).await?[0]);
	}
	hide_resources(&who, &mut agent);
	Reply::json(200, &agent)
}

impl Cx<'_> {
	/// The agents as the caller may read them, with what it takes to choose one for this work.
	async fn agents_shown(
		&mut self,
		who: &Who,
		agents: Vec<Agent>,
		work: Option<&WorkToGive>,
	) -> Result<Vec<Agent>, Fault> {
		let reached = self.reached(&agents).await?;
		let marks = self.may_start_each(who, &agents, &reached, work).await?;
		let agents = agents.into_iter().zip(marks).map(|(mut agent, may_start)| {
			let last_seen_at = reached.last(&agent);
			hide_resources(who, &mut agent);
			Agent { last_seen_at, may_start, ..agent }
		});
		Ok(agents.collect())
	}
}
