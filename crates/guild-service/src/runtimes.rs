//! Changing runtimes, and moving agents between them.

use std::{collections::BTreeSet, fmt::Display};

use guild_contract::{
	ask::StopReason, common::*, error::ErrorCode, event::*, ids::*, inbox::AgentMove, org::*, runtime::*, work::*,
};

use guild_rules::switches::{Caller, agrees};

use crate::{
	background::ATTEMPT_MS,
	cx::{Cx, Reply, Who},
	docs::*,
	erasure::ERASED,
	fault::{Fault, not_found, refuse},
	keys::Sealed,
	org::{forbidden, next},
	store::{Doc, Query},
	switches::{Offs, agent_of},
	teams::{frozen, take},
	texts::Clean,
	work::at_limit,
};

/// How long the old signing secret counts, if the owner does not say it.
const OVERLAP_SECONDS: u32 = 86_400;

impl Cx<'_> {
	/// Only its owner may change a runtime. Its principal may not, because a stolen sign-in could then keep
	/// itself in.
	pub(crate) async fn owned_runtime(&mut self) -> Result<RuntimeDoc, Fault> {
		let id: RuntimeId = self.path_id("runtime_id")?;
		let doc: Option<RuntimeDoc> = self.tx.get(id.as_str()).await?;
		let subject = &self.call().caller.subject;
		let owned = doc.filter(|doc| doc.runtime.owner_subject.as_ref() == Some(subject)).ok_or_else(not_found)?;
		if self.call().caller.approved_request().is_some()
			&& owned.runtime.visibility == RuntimeVisibility::Public
			&& !self.call().caller.operator
		{
			return Err(forbidden(
				"Only a platform administrator can approve replacing the secret of a public runtime.",
			));
		}
		Ok(owned)
	}

	fn sealed_secret(&self, id: &RuntimeId, secret: &str) -> Result<SealedSecret, Fault> {
		Ok(SealedSecret { sealed: self.app.keys.seal::<RuntimeDoc>(id.as_str(), secret)?, expires_ms: None })
	}

	/// The agent in the path, for its owner or an admin.
	async fn owned_agent(&mut self) -> Result<AgentDoc, Fault> {
		Ok(self.own_or_managed_agent().await?.0)
	}

	/// The agent, and as whom the caller changes it.
	async fn own_or_managed_agent(&mut self) -> Result<(AgentDoc, Caller), Fault> {
		let who = self.enter().await?;
		let id: AgentId = self.path_id("agent_id")?;
		self.managed_agent(&who, &id).await
	}

	pub async fn managed_agent(&mut self, who: &Who, id: &AgentId) -> Result<(AgentDoc, Caller), Fault> {
		let doc = self.agent(id).await?;
		let Who::Member(member) = who else { return Err(forbidden("Only a person can do this.")) };
		let theirs = doc.agent.owner == AgentOwner::Member(member.id.clone());
		let by = self.changes_as(member, theirs);
		Ok((doc, by.ok_or_else(|| forbidden("Only the agent's owner or an admin can do this."))?))
	}

	async fn keys_changed(&mut self, doc: &mut AgentDoc) -> Result<(), Fault> {
		doc.agent.revision = next(doc.agent.revision);
		doc.agent.updated_at = self.time();
		self.changed_fields.push("key_ids".into());
		self.tx.put(doc).await?;
		self.agent_changed(&doc.agent, vec!["key_ids".into(), "keys".into()]).await
	}

	/// The next batch is made again, for what the runtime may see now.
	async fn forget_batch(&mut self, runtime: &RuntimeId) -> Result<(), Fault> {
		let key = within(&self.workspace_id(), runtime);
		let Some(mut doc) = self.tx.get::<ConnectionDoc>(&key).await? else { return Ok(()) };
		if doc.batch.take().is_some() {
			// An attempt may be running, and no other may start before it ends.
			doc.next_attempt_ms = doc.next_attempt_ms.min(self.now_ms() + ATTEMPT_MS);
			self.tx.put(&doc).await?;
		}
		Ok(())
	}
}

pub async fn update_runtime(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let mut doc = cx.owned_runtime().await?;
	cx.if_match(doc.runtime.revision)?;
	let wanted: UpdateRuntime = cx.body()?;
	frozen(doc.runtime.state, wanted.state, "runtime")?;
	let clean = Clean::default().keeps([&doc.runtime.name]);
	wanted.name.iter().try_for_each(|name| clean.name("/name", name))?;
	if let Some(delivery) = &wanted.delivery {
		cx.app.push.check(delivery)?;
	}
	if wanted.visibility == Some(RuntimeVisibility::Public)
		&& doc.runtime.visibility != RuntimeVisibility::Public
		&& !cx.call().caller.operator
	{
		return Err(forbidden("Only a platform administrator can make a runtime `public`."));
	}
	let old = doc.runtime.clone();
	let runtime = &mut doc.runtime;
	let mut fields = take!(wanted into runtime, name visibility delivery state);
	if wanted.external_id.is_some() && wanted.external_id != runtime.external_id {
		if runtime.external_id.is_some() {
			return Err(refuse(ErrorCode::InvalidState, "The runtime has an `external_id`, and it never changes."));
		}
		let owner = owner_of(runtime)?;
		cx.one_at_a_time::<RuntimeDoc>(owner).await?;
		cx.free_external_id::<RuntimeDoc>(owner, wanted.external_id.as_deref(), "runtime of yours").await?;
		runtime.external_id = wanted.external_id;
		fields.push("external_id");
	}
	if wanted.principal.is_some() && wanted.principal != runtime.principal {
		runtime.principal = wanted.principal;
		fields.push("principal");
	}
	if fields.is_empty() {
		return Reply::json(200, &RuntimeAndSecret { runtime: old, signing_secret: None });
	}
	if is_counted(runtime) && !is_counted(&old) {
		let most = cx.app.limits.runtimes_per_person;
		cx.room_for_another::<RuntimeDoc>(owner_of(runtime)?, most, StopReason::RuntimesPerPerson).await?;
	}
	runtime.revision = next(runtime.revision);
	runtime.updated_at = cx.time();
	let id = runtime.id.clone();
	let connections: Vec<ConnectionDoc> = cx.tx.find(Query::default().is("runtime", id.as_str())).await?;
	// Its agents can belong to people who may not have agents there, or would go on without a runtime.
	let closes = fields.contains(&"state") && doc.runtime.state != Lifecycle::Active
		|| fields.contains(&"visibility") && doc.runtime.visibility == RuntimeVisibility::Private;
	if closes && !connections.is_empty() {
		let mut detail = format!(
			"The runtime is still connected to a workspace. End each connection with `removeConnection`. There are {}.",
			connections.len()
		);
		if old.visibility == RuntimeVisibility::Private {
			let some = connections.iter().take(10).map(|doc| doc.connection.workspace_id.as_str());
			detail = format!("{detail} `listRuntimeConnections` has them: {}", some.collect::<Vec<_>>().join(", "));
		}
		return Err(refuse(ErrorCode::InvalidState, detail));
	}
	let mut signing_secret = None;
	if fields.contains(&"delivery") {
		let streams = doc.runtime.delivery == Delivery::Stream;
		if streams {
			doc.secrets.clear();
		} else if old.delivery == Delivery::Stream {
			let secret = cx.app.new_signing_secret();
			doc.secrets = vec![cx.sealed_secret(&id, &secret)?];
			signing_secret = Some(IssuedSecret { secret, previous_expires_at: None });
		}
		for mut connection in connections {
			connection.streams = streams;
			connection.failures = 0;
			connection.failing_since_ms = None;
			// An attempt at the old address may be running.
			connection.next_attempt_ms = connection.next_attempt_ms.min(cx.now_ms() + ATTEMPT_MS);
			if connection.connection.delivery_state == DeliveryState::Retrying {
				connection.connection.delivery_state = DeliveryState::Healthy;
			}
			cx.tx.put(&connection).await?;
		}
	}
	if fields.contains(&"principal") || fields.contains(&"delivery") {
		// Whoever held the stream may not acknowledge any more.
		cx.tx.put(&StreamDoc::new(id.clone(), None)).await?;
		cx.told.insert(id.to_string());
	}
	cx.changed_fields.extend(fields.into_iter().map(str::to_owned));
	cx.tx.put(&doc).await?;
	Reply::json(200, &RuntimeAndSecret { runtime: doc.runtime, signing_secret })
}

pub async fn rotate_runtime_secret(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let mut doc = cx.owned_runtime().await?;
	let wanted: RotateSecret = cx.body()?;
	if !matches!(doc.runtime.delivery, Delivery::Push { .. }) {
		return Err(refuse(ErrorCode::InvalidState, "Only a runtime with `push` delivery has a secret."));
	}
	frozen(doc.runtime.state, None, "runtime")?;
	let id = doc.runtime.id.to_string();
	let issued = rotate::<RuntimeDoc>(cx, &id, &mut doc.secrets, wanted.overlap_seconds)?;
	cx.tx.put(&doc).await?;
	Reply::json(200, &issued)
}

/// The new one and those that it replaced. Each request to the receiver carries a signature for each.
const MOST_SECRETS: usize = 5;

/// Puts a new secret first. The old ones count until the overlap ends.
pub fn rotate<D: Sealed>(
	cx: &mut Cx<'_>,
	record: &str,
	secrets: &mut Vec<SealedSecret>,
	overlap_seconds: Option<u32>,
) -> Result<IssuedSecret, Fault> {
	let now = cx.now_ms();
	let until = now + i64::from(overlap_seconds.unwrap_or(OVERLAP_SECONDS)) * 1000;
	for old in &mut *secrets {
		old.expires_ms = Some(old.expires_ms.map_or(until, |at| at.min(until)));
	}
	secrets.retain(|old| old.expires_ms.is_none_or(|at| at > now));
	if secrets.len() >= MOST_SECRETS {
		let why = "Too many earlier secrets still count. Wait until one has expired, or set `overlap_seconds` to 0.";
		return Err(Fault::Refused(at_limit(why, StopReason::SigningSecrets)));
	}
	let previous_expires_at = match secrets.first() {
		Some(_) => Some(Timestamp(jiff::Timestamp::from_millisecond(until).map_err(Fault::internal)?)),
		None => None,
	};
	let secret = cx.app.new_signing_secret();
	secrets.insert(0, SealedSecret { sealed: cx.app.keys.seal::<D>(record, &secret)?, expires_ms: None });
	cx.changed_fields.push("secret".into());
	Ok(IssuedSecret { secret, previous_expires_at })
}

pub async fn update_agent(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (doc, by) = cx.own_or_managed_agent().await?;
	cx.if_match(doc.agent.revision)?;
	let wanted: UpdateAgent = cx.body()?;
	let what = agent_of(&doc.agent.owner);
	let before = Offs::of(&doc);
	let mut offs = before.clone();
	offs.switch(wanted.enabled, what, by, |reason| cx.switched_off(reason))?;
	if cx.unasked() && agrees(what, by, offs.reasons()) {
		cx.change_workspace().owner_agreed = true;
	}
	let was_enabled = doc.agent.enabled;
	let changed = offs != before;
	let agent = cx.switch(doc, offs).await?;
	if agent.enabled != was_enabled {
		cx.changed_fields.push("enabled".into());
	}
	if changed {
		cx.changed_fields.push("switched_off".into());
	}
	Reply::json(200, &agent)
}

/// Longer than any id of NyxID.
const LONGEST_KEY_ID: usize = 128;
const KEYS_OF_AN_AGENT: usize = 10;

fn check_key_id(field: &str, id: &str) -> Result<(), Fault> {
	if id.is_empty() || id.len() > LONGEST_KEY_ID || !id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
	{
		return Err(Fault::field(field, "is not an id of a NyxID agent key"));
	}
	if nyxid_client::is_agent_key(id) {
		return Err(Fault::field(field, "is the key itself. Send the id of the key, and replace this key"));
	}
	Ok(())
}

/// Lets the key sign in as the agent. Nobody knows yet whether it does.
pub fn tie(agent: &mut Agent, key_id: String, now: Timestamp) {
	agent.keys.push(KeyStatus { id: key_id.clone(), state: KeyState::Unused, since: now, reason: None });
	agent.key_ids.push(key_id);
}

pub async fn put_agent_key(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let mut doc = cx.owned_agent().await?;
	let id = cx.segment("key_id").to_owned();
	check_key_id("key_id", &id)?;
	if doc.agent.external_id.starts_with(ERASED) {
		return Err(refuse(ErrorCode::InvalidState, "The agent was erased."));
	}
	if doc.agent.key_ids.contains(&id) {
		return Reply::json(200, &doc.agent);
	}
	cx.free_key("key_id", &id).await?;
	if doc.agent.key_ids.len() == KEYS_OF_AN_AGENT {
		let why = format!("These are all {KEYS_OF_AN_AGENT} keys that an agent may have. Remove one first.");
		return Err(Fault::Refused(at_limit(&why, StopReason::KeysPerAgent)));
	}
	let now = cx.time();
	tie(&mut doc.agent, id, now);
	cx.keys_changed(&mut doc).await?;
	Reply::json(200, &doc.agent)
}

pub async fn remove_agent_key(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let mut doc = cx.owned_agent().await?;
	let id = cx.segment("key_id");
	let before = doc.agent.key_ids.len();
	doc.agent.key_ids.retain(|key| key != id);
	doc.agent.keys.retain(|key| key.id != id);
	if doc.agent.key_ids.len() < before {
		cx.keys_changed(&mut doc).await?;
	}
	Ok(Reply::empty())
}

/// Refuses an id that cannot be a part of an address, because some of the operations name the agent there.
pub fn check_external_id(field: &str, id: &str) -> Result<(), Fault> {
	if matches!(id, "." | "..") || id.contains(|c: char| c.is_control() || matches!(c, '/' | '\\')) {
		return Err(Fault::field(field, "must not be `.` or `..`, or contain `/`, `\\` or control characters"));
	}
	Ok(())
}

impl Cx<'_> {
	/// Refuses the id of a key that another agent here has.
	pub async fn free_key(&mut self, field: &str, id: &str) -> Result<(), Fault> {
		check_key_id(field, id)?;
		let query = Query::default().is("key", within(&self.workspace_id(), id));
		if self.tx.find::<AgentDoc>(query).await?.is_empty() {
			return Ok(());
		}
		Err(refuse(ErrorCode::AlreadyExists, "Another agent in this workspace has this key."))
	}

	/// Refuses an `external_id` that the owner or the workspace in `of` has given already. Whoever stores the new
	/// one must also write what two of them at once would conflict on.
	pub async fn free_external_id<D: Doc>(
		&mut self,
		of: impl Display,
		id: Option<&str>,
		what: &str,
	) -> Result<(), Fault> {
		let Some(id) = id else { return Ok(()) };
		check_external_id("/external_id", id)?;
		let taken: Vec<D> = self.tx.find(Query::default().is("external", external_key(of, id)).limit(1)).await?;
		if taken.is_empty() {
			return Ok(());
		}
		Err(refuse(ErrorCode::AlreadyExists, format!("There is already a {what} with this `external_id`.")))
	}
}

/// The agent stays who it is. Only a person may do this, because the new runtime then acts with the agent's
/// name and reads its history.
pub async fn move_agent(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let mut doc = cx.owned_agent().await?;
	let wanted: MoveAgent = cx.body()?;
	if wanted.external_id.starts_with(ERASED) {
		return Err(Fault::field("/external_id", "stands for an agent that was erased"));
	}
	if wanted.external_id != doc.agent.external_id {
		check_external_id("/external_id", &wanted.external_id)?;
	}
	let owner = match &doc.agent.owner {
		AgentOwner::Member(id) => cx.member(id).await?.map(|owner| owner.subject),
		AgentOwner::Workspace => None,
	};
	if doc.agent.external_id.starts_with(ERASED) || owner.as_ref().is_some_and(|owner| owner.starts_with(ERASED)) {
		return Err(refuse(ErrorCode::InvalidState, "The agent was erased."));
	}
	if doc.agent.runtime_id == wanted.runtime_id && doc.agent.external_id == wanted.external_id {
		return Reply::json(200, &doc.agent);
	}
	let target: Option<ConnectionDoc> = cx.tx.get(&within(&cx.workspace_id(), &wanted.runtime_id)).await?;
	let target = target.filter(|d| d.connected).ok_or_else(|| Fault::field("/runtime_id", "is not connected here"))?;
	let scopes = &target.connection.scopes;
	if !scopes.contains(&Scope::AgentsManage) || !scopes.contains(&Scope::WorkPerform) {
		let why = "The runtime's connection needs `agents_manage` and `work_perform`.";
		return Err(refuse(ErrorCode::InvalidState, why));
	}
	let runtime: Option<RuntimeDoc> = cx.tx.get(wanted.runtime_id.as_str()).await?;
	let runtime = runtime.ok_or_else(|| Fault::Internal("a connection has no runtime".into()))?.runtime;
	if runtime.visibility == RuntimeVisibility::Private && owner != runtime.owner_subject {
		return Err(forbidden("An agent of a `private` runtime belongs to the runtime's owner."));
	}
	if !cx.may_connect(&cx.workspace().workspace.owner, &runtime)? {
		return Err(refuse(ErrorCode::InvalidState, "The runtime's owner has no access to this workspace."));
	}
	let key = within(&cx.workspace_id(), format_args!("{}/{}", wanted.runtime_id, wanted.external_id));
	if !cx.tx.find::<AgentDoc>(Query::default().is("external", key)).await?.is_empty() {
		return Err(refuse(ErrorCode::AlreadyExists, "The runtime has another agent with this `external_id`."));
	}
	let old_runtime = std::mem::replace(&mut doc.agent.runtime_id, wanted.runtime_id);
	cx.moved = Some(AgentMove { from_runtime_id: old_runtime.clone(), to_runtime_id: doc.agent.runtime_id.clone() });
	doc.agent.external_id = wanted.external_id;
	// From now on, the connection of the runtime says what it may do.
	(doc.agent.calls_by_itself, doc.agent.scopes) = (false, vec![]);
	doc.agent.revision = next(doc.agent.revision);
	doc.agent.updated_at = cx.time();
	cx.tx.put(&doc).await?;
	let fields = ["runtime_id", "external_id"].map(str::to_owned);
	cx.changed_fields.extend(fields.clone());
	let id = doc.agent.id.clone();
	let body = EventBody::AgentUpdated(AgentChanged {
		change: Changed { id: id.clone(), revision: doc.agent.revision, fields: fields.into() },
		runtime_id: doc.agent.runtime_id.clone(),
		external_id: doc.agent.external_id.clone(),
		state: doc.agent.state,
		removed: doc.agent.removed.is_some(),
	});
	// The old runtime learns that it lost the agent. It hears nothing else about it.
	cx.emit(id.as_str(), BTreeSet::from([id.to_string(), old_runtime.to_string()]), body).await?;
	cx.forget_batch(&old_runtime).await?;
	for run in cx.tx.find::<RunDoc>(Query::default().is("active_holder", id.as_str())).await? {
		debug_assert_eq!(run.run.state, RunState::Active);
		let item = cx.item(&run.run.work_item_id).await?;
		cx.interrupt(item, "The agent moved to another runtime.").await?;
	}
	cx.recheck_queue_of(id.as_str()).await?;
	cx.recheck_teams_of(id.as_str()).await?;
	// What was on offer is offered again, because the new runtime has not heard of it.
	for key in cx.recheck.clone() {
		let Some(mut item) = cx.tx.get::<ItemDoc>(&key).await? else { continue };
		let before = item.candidates.len();
		item.candidates.retain(|party| *party != Party::Agent(id.clone()));
		if item.candidates.len() < before {
			cx.tx.put(&item).await?;
		}
	}
	Reply::json(200, &cx.agent(&id).await?.agent)
}
