use base64::{Engine as _, prelude::BASE64_STANDARD as BASE64};
use guild_contract::{
	common::{Actor, PageQuery},
	confirmation::body_digest,
	contracts::*,
	error::ErrorCode,
	ids::{DepartmentId, MemberId},
	lifecycle::Cause,
	work::CreateWorkItem,
};
use guild_contract_kit::wire::FORMAT_VERSION;
use program_engine::{BlockingPool, Engine, Export, Limits};
use serde_json::json;
use std::{
	collections::HashSet,
	sync::{LazyLock, Mutex},
};

use super::{graph, turn};
use crate::{
	boxed::boxed,
	cx::{Cx, Pages, Reply, Who},
	docs::*,
	fault::{Fault, not_found, refuse, unavailable},
	store::Query,
	work,
};

static ENGINE: LazyLock<Result<Engine, program_engine::Error>> = LazyLock::new(Engine::new);
static POOL: LazyLock<BlockingPool> = LazyLock::new(|| {
	let workers = std::thread::available_parallelism().map_or(2, usize::from).clamp(2, 8);
	BlockingPool::new(workers, workers).expect("bounded engine pool")
});

pub(super) enum Workload {
	Live,
	Authored(String),
	Replay,
}

static IN_ENGINE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

impl Drop for Workload {
	fn drop(&mut self) {
		if let Self::Authored(owner) = self {
			IN_ENGINE.lock().unwrap().remove(owner);
		}
	}
}

impl Workload {
	fn live(cx: &Cx<'_>, version: &ContractVersionDoc) -> Result<Self, Fault> {
		if version.is_catalog_version() {
			return Ok(Self::Live);
		}
		Self::authored(owner_key(&cx.workspace().workspace.owner))
	}

	fn authored(owner: String) -> Result<Self, Fault> {
		if !IN_ENGINE.lock().unwrap().insert(owner.clone()) {
			return Err(unavailable("This owner's workflow engine is busy."));
		}
		Ok(Self::Authored(owner))
	}

	fn pool(&self) -> &'static BlockingPool {
		static AUTHORED: LazyLock<BlockingPool> = LazyLock::new(|| BlockingPool::new(2, 2).expect("authored workers"));
		static REPLAY: LazyLock<BlockingPool> = LazyLock::new(|| BlockingPool::new(1, 0).expect("one replay worker"));
		match self {
			Self::Live => &POOL,
			Self::Authored(_) => &AUTHORED,
			Self::Replay => &REPLAY,
		}
	}
}

#[cfg(test)]
#[tokio::test]
async fn one_owner_cannot_occupy_another_owners_or_a_built_in_place() {
	let first = Workload::authored("first".into()).unwrap();
	assert!(Workload::authored("first".into()).is_err());
	let (release, wait) = std::sync::mpsc::channel();
	let (start, started) = tokio::sync::oneshot::channel();
	let occupied = tokio::spawn(first.pool().run(move || {
		let _place = first;
		start.send(()).unwrap();
		let _ = wait.recv();
	}));
	started.await.unwrap();
	let other = Workload::authored("second".into()).unwrap();
	assert!(other.pool().run(|| ()).await.is_ok());
	assert!(Workload::Live.pool().run(|| ()).await.is_ok());
	assert!(Workload::authored("first".into()).is_err());
	release.send(()).unwrap();
	occupied.await.unwrap().unwrap();
	assert!(Workload::authored("first".into()).is_ok());
}

#[cfg(test)]
#[tokio::test]
async fn replay_cannot_use_the_places_reserved_for_live_calls() {
	let (start, started) = tokio::sync::oneshot::channel();
	let (release, wait) = std::sync::mpsc::channel();
	let occupied = tokio::spawn(Workload::Replay.pool().run(move || {
		start.send(()).unwrap();
		let _ = wait.recv();
	}));
	started.await.unwrap();
	let another = Workload::Replay.pool().run(|| ()).await;
	let live = Workload::Live.pool().run(|| ()).await;
	release.send(()).unwrap();
	occupied.await.unwrap().unwrap();
	assert!(matches!(another, Err(program_engine::PoolError::Busy)));
	assert!(live.is_ok());
}

pub(super) fn engine() -> Result<&'static Engine, Fault> {
	ENGINE.as_ref().map_err(|_| unavailable("The contract engine is unavailable."))
}

pub(super) fn invalid() -> Fault {
	refuse(ErrorCode::InvalidState, "This contract version cannot run.")
}

pub(super) async fn read(cx: &mut Cx<'_>, who: &Who) -> Result<ContractRunDoc, Fault> {
	let doc = cx.readable_item(who).await?;
	cx.tx.get(&within(&cx.workspace_id(), &doc.item.id)).await?.ok_or_else(not_found)
}

pub async fn get(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	Reply::json(200, &read(cx, &who).await?.run)
}

pub async fn list(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let doc = read(cx, &who).await?;
	let page: PageQuery = cx.query()?;
	let all = Query::default().is("workspace", cx.workspace_id().as_str()).is("root", doc.run.work_item_id.as_str());
	let mut entries = Pages::<ContractEntryDoc, _>::new(all, page.limit, page.cursor)?;
	while let Some(record) = entries.next(cx).await? {
		entries.add(record.entry);
	}
	if !doc.erased {
		graph::history_evidence(cx, &who, &doc, &mut entries.items).await?;
	}
	entries.reply(cx)
}

pub struct Start {
	version: ContractVersionDoc,
	approval: Approval,
	needs: Vec<u8>,
	field: &'static str,
}

impl Start {
	pub async fn ready(
		&self,
		cx: &mut Cx<'_>,
		who: &Who,
		originator: &MemberId,
		department_id: Option<&DepartmentId>,
	) -> Result<(), Fault> {
		let steps = self.version.version.outline.limits.steps;
		let workspace = cx.workspace().workspace.limits.ceilings.max_descendants;
		let department = match department_id {
			Some(id) => cx.department(id).await?.department.limits.max_descendants,
			None => None,
		};
		if let Some(limit) = workspace.into_iter().chain(department).min()
			&& limit < steps
		{
			let scope = if Some(limit) == workspace { "workspace" } else { "department" };
			return Err(Fault::field(
				self.field,
				format!("The {scope} sets max_descendants to {limit}. This workflow may need {steps} orders."),
			));
		}
		super::assignments(
			cx,
			who,
			originator,
			&self.version.version.outline,
			&self.approval.roles,
			&self.approval.checks,
		)
		.await
		.map_err(|mut e| {
			if let Fault::Refused(r) = &mut e {
				for error in &mut r.errors {
					error.field = self.field.into();
					error.message.clone_from(&r.detail);
				}
			}
			e
		})
	}
}

// This part belongs to the author and can stay when the starter's
// inputs or a worker's results are erased.
pub(crate) fn instructions(name: &str, role: Option<&str>, outline: &Outline) -> String {
	let mut goal = name.to_owned();
	if let Some(role) = outline.roles.iter().find(|r| Some(r.name.as_str()) == role) {
		goal.push_str(&format!("\n\nYour role: {}.", role.name));
		if !role.about.is_empty() {
			goal.push_str(&super::orders::goal::quote(&role.about));
		}
	}
	goal
}

pub(super) fn item(name: &str) -> CreateWorkItem {
	CreateWorkItem {
		title: name.into(),
		goal: name.into(),
		acceptance_criteria: vec![],
		expected_values: vec![],
		priority: Default::default(),
		labels: vec![],
		department_id: None,
		project_id: None,
		parent_id: None,
		blocked_by: vec![],
		blocker_failed: None,
		on_failure: None,
		participants: vec![],
		assignee: None,
		originator_subject: None,
		creator_ref: None,
		follows_id: None,
		checks_id: None,
		review: Default::default(),
		due_at: None,
		not_before: None,
		resources: vec![],
		input: None,
		limits: Default::default(),
		start: true,
		extensions: Default::default(),
	}
}

pub(super) fn built(version: &ContractVersion) -> bool {
	version.state == VersionState::Built
		&& version.build.as_ref().is_some_and(|b| b.source_sha256 == version.hash)
		&& version.source.as_ref().is_none_or(|files| {
			super::source_hash(&files.outline, &files.rust) == version.hash
				&& serde_json::from_str::<Outline>(&files.outline).is_ok_and(|outline| outline == version.outline)
		})
}

pub async fn start(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	work::can_create_root(&who)?;
	cx.open_workspace()?;
	let wanted: StartContract = cx.body()?;
	let contract = super::contract(cx).await?;
	let number = wanted.version.or(contract.contract.approved_version).unwrap_or(contract.contract.newest_version);
	let key = ContractVersionDoc::key_for(&cx.workspace_id(), &contract.contract.id, number);
	let version: Option<ContractVersionDoc> = cx.tx.get(&key).await?;
	if let Some(doc) = &version {
		super::check_profile(cx, &doc.version.outline)?;
		if doc.version.state == VersionState::Submitted {
			let detail = if cx.app.builder.is_some() {
				"Only built and approved versions can run. Check this version's build problems."
			} else {
				"This server does not run submitted source. Choose a built-in contract."
			};
			return Err(refuse(ErrorCode::InvalidState, detail));
		}
	}
	let approval = contract
		.approval
		.ok_or_else(|| refuse(ErrorCode::InvalidState, "Approve a built version before starting a run."))?;
	if Some(number) != contract.contract.approved_version {
		return Err(Fault::field("/version", "must be the approved version"));
	}
	let version = version.ok_or_else(invalid)?;
	let v = &version.version;
	if !built(v) || v.hash != approval.hash || v.number != number || version.contract_id != contract.contract.id {
		return Err(invalid());
	}
	version.check_image(&mut cx.tx).await?;
	let needs = turn::needs(&v.outline, &wanted)?;
	let field = if wanted.version.is_some() { "/version" } else { "" };
	let input = json!({"needs":wanted.needs});
	if input.to_string().len() > guild_contract::work::MAX_JSON_BYTES / 2 {
		return Err(Fault::field("/needs", "keep the needs object within 32 KiB to leave room for step inputs"));
	}
	let root = CreateWorkItem {
		title: wanted.title.unwrap_or_else(|| v.outline.name.clone()),
		department_id: wanted.department_id,
		project_id: wanted.project_id,
		priority: wanted.priority.unwrap_or_default(),
		labels: wanted.labels,
		originator_subject: wanted.originator_subject,
		creator_ref: wanted.creator_ref,
		follows_id: wanted.follows_id,
		input: Some(input),
		limits: guild_contract::common::Limits { max_children: Some(v.outline.limits.steps), ..Default::default() },
		..item(&v.outline.name)
	};
	work::create_checked(cx, who, root, Some(Start { version, approval, needs, field })).await
}

pub async fn begin(cx: &mut Cx<'_>, who: &Who, mut root: ItemDoc, start: Start) -> Result<(), Fault> {
	let Start { version, approval, needs, .. } = start;
	let workload = Workload::live(cx, &version)?;
	let v = version.version;
	let build = v.build.ok_or_else(invalid)?;
	root.wake_ms = Some(cx.now_ms() + i64::from(v.outline.limits.days) * 86_400_000);
	let mut doc = ContractRunDoc {
		workspace_id: cx.workspace_id(),
		erased: false,
		adopted: None,
		run: ContractRun {
			work_item_id: root.item.id.clone(),
			contract_id: version.contract_id,
			version: v.number,
			hash: v.hash,
			state: ContractRunState::Running,
			head: Head { number: 0, hash: "0".repeat(64) },
			steps: StepCounts { ordered: 0, open: 0, limit: v.outline.limits.steps },
			ordered_in: None,
			started_by: who.actor(),
			started_at: cx.time(),
			ended_at: None,
			ended: None,
		},
		approval,
		needs: BASE64.encode(&needs),
		state: String::new(),
		batches: vec![],
		principals: vec![],
		steps: vec![],
		events: vec![],
		module_sha256: build.module_sha256,
		engine: engine()?.identity(),
		limits: Limits { fuel: guild_contract_kit::FUEL_PER_CALL, ..Limits::CONTRACT },
	};
	let mut started = json!({"version":v.number,"module_sha256":doc.module_sha256,
		"approval":doc.approval,"needs":doc.needs,"engine":doc.engine,"limits":doc.limits,"format":FORMAT_VERSION});
	if let Some(hash) = build.logic_sha256 {
		started["logic_sha256"] = json!(hash);
	}
	doc.append(cx, ChainKind::Started, started).await?;
	let result = doc.call(workload, version.module, Export::Start, needs).await?;
	match turn::check_answer(&v.outline, None, &[], &[], result) {
		Ok((turn, run)) => doc.apply(cx, who, &mut root, &v.outline, turn, run.steps).await,
		Err(code) => doc.invalid_turn(cx, &mut root, code).await,
	}
}

pub(super) fn end(reason: ContractEndReason, detail: Option<&str>) -> ContractEnd {
	ContractEnd { reason, limit: None, code: None, detail: detail.map(str::to_owned) }
}

pub(super) fn checked_module(module: Option<&str>, digest: &str) -> Result<Vec<u8>, Fault> {
	let wasm = BASE64.decode(module.ok_or_else(invalid)?).map_err(|_| invalid())?;
	if body_digest(&wasm) != digest {
		return Err(invalid());
	}
	Ok(wasm)
}

impl ContractRunDoc {
	pub(super) async fn call(
		&self,
		workload: Workload,
		module: Option<String>,
		export: Export,
		input: Vec<u8>,
	) -> Result<turn::Answer, Fault> {
		use program_engine::Error;
		let wasm = checked_module(module.as_deref(), &self.module_sha256)?;
		let engine = engine()?;
		let limits = self.limits;
		let answer = workload
			.pool()
			.run(move || {
				let _place = workload;
				let module = engine.load(&wasm)?;
				engine.call(&module, export, &input, limits)
			})
			.await
			.map_err(|_| unavailable("The contract engine is busy."))?;
		match answer {
			Ok(run) => Ok(Ok(run)),
			Err(Error::HostMemory) => Err(unavailable("The contract engine is unavailable.")),
			Err(Error::Steps) => Ok(Err(InvalidTurnCode::TooMuchComputing)),
			Err(Error::Memory | Error::Depth) => Ok(Err(InvalidTurnCode::TooMuchMemory)),
			Err(_) => Ok(Err(InvalidTurnCode::StepNotAllowed)),
		}
	}

	pub(super) async fn record(&mut self, cx: &mut Cx<'_>, turn: &turn::Checked, fuel: u64) -> Result<(), Fault> {
		self.run.ordered_in = Some(turn.phase);
		self.state = BASE64.encode(&turn.state);
		let orders = BASE64.encode(&turn.orders);
		self.append(cx, ChainKind::Turn, json!({"state":self.state,"orders":orders,"fuel":fuel})).await?;
		self.batches.push(orders);
		Ok(())
	}

	pub(super) async fn save(&self, cx: &mut Cx<'_>, root: &mut ItemDoc) -> Result<(), Fault> {
		let run = &self.run;
		let updated = root.item.contract.is_some();
		root.item.contract = Some(WorkItemContract {
			contract_id: run.contract_id.clone(),
			version: run.version,
			hash: run.hash.clone(),
			state: run.state,
			head: run.head.number,
		});
		cx.tx.put(self).await?;
		if updated && run.ended_at.is_none() { cx.edited(root, &["contract"]).await } else { cx.tx.put(root).await }
	}

	async fn invalid_turn(&mut self, cx: &mut Cx<'_>, root: &mut ItemDoc, code: InvalidTurnCode) -> Result<(), Fault> {
		let ended = ContractEnd { code: Some(code), ..end(ContractEndReason::InvalidTurn, None) };
		self.finish(cx, root, ContractRunState::Failed, ended, None).await
	}

	pub(super) async fn finish(
		&mut self,
		cx: &mut Cx<'_>,
		root: &mut ItemDoc,
		state: ContractRunState,
		ended: ContractEnd,
		result: Option<u32>,
	) -> Result<(), Fault> {
		self.adopted = result;
		let mut body = json!(ended);
		body["outcome"] = json!(state);
		if state == ContractRunState::Canceled {
			body["by"] = json!(cx.actor);
		}
		if let Some(n) = result {
			body["result_of"] = json!(n);
		}
		self.append(cx, ChainKind::Ended, body).await?;
		self.run.ended = Some(ended);
		self.run.ended_at = Some(cx.time());
		self.run.state = state;
		self.run.steps.open = 0;
		self.save(cx, root).await?;
		let cause = match state {
			ContractRunState::Canceled => return Ok(()),
			ContractRunState::Done => Cause::Submit,
			ContractRunState::Failed => Cause::PermanentFailure,
			_ => Cause::Cancel,
		};
		boxed(|| cx.go(root, cause, None)).await
	}
}

impl ContractRunDoc {
	pub(super) fn delegated(&self, outline: &Outline) -> Result<bool, Fault> {
		let Some(name) = outline.reviewed.as_ref().and_then(|r| r.delegate_input.as_ref()) else { return Ok(false) };
		let index = outline.needs.iter().position(|n| &n.name == name).ok_or_else(invalid)?;
		let bytes = BASE64.decode(&self.needs).map_err(|_| invalid())?;
		let needs = guild_contract_kit::wire::decode_start(&bytes).ok_or_else(invalid)?;
		Ok(matches!(needs.values.get(index), Some(guild_contract_kit::kit::Val::Flag(true))))
	}

	pub(super) async fn version(&self, cx: &mut Cx<'_>) -> Result<ContractVersionDoc, Fault> {
		let key = ContractVersionDoc::key_for(&self.workspace_id, &self.run.contract_id, self.run.version);
		let doc: ContractVersionDoc = cx.tx.get(&key).await?.ok_or_else(invalid)?;
		if !built(&doc.version)
			|| doc.version.number != self.run.version
			|| doc.contract_id != self.run.contract_id
			|| doc.version.hash != self.run.hash
			|| doc.version.build.as_ref().is_none_or(|b| b.module_sha256 != self.module_sha256)
		{
			return Err(invalid());
		}
		Ok(doc)
	}

	async fn starter(&self, cx: &mut Cx<'_>) -> Result<Option<Who>, Fault> {
		use guild_contract::org::Lifecycle;
		use guild_contract::runtime::{AgentState, Scope};
		let who = match &self.run.started_by {
			Actor::Member(id) => {
				let Some(member) = cx.member(id).await? else { return Ok(None) };
				let Some(member) = cx.here(&cx.workspace().workspace.owner, member)? else { return Ok(None) };
				Who::Member(member)
			}
			Actor::Agent(id) => {
				let doc = cx.agent(id).await?;
				if (doc.agent.calls_by_itself && doc.agent.key_ids.is_empty())
					|| !doc.agent.enabled
					|| doc.agent.state == AgentState::Archived
				{
					return Err(invalid());
				}
				if let guild_contract::runtime::AgentOwner::Member(id) = &doc.agent.owner {
					let Some(member) = cx.member(id).await? else { return Ok(None) };
					if cx.here(&cx.workspace().workspace.owner, member)?.is_none() {
						return Ok(None);
					}
				}
				cx.has_able_owner(&doc.agent, "/agent").await?;
				let connection = match ConnectionDoc::of(&cx.workspace_id(), &doc.agent) {
					Some(own) => own.connection,
					None => cx.active_connection(&doc.agent.runtime_id).await?,
				};
				if !connection.scopes.contains(&Scope::WorkPerform) {
					return Err(invalid());
				}
				cx.as_agent(doc.agent, connection)
			}
			Actor::Runtime(id) => Who::Runtime(Box::new(cx.active_connection(id).await?)),
			_ => return Err(invalid()),
		};
		if cx.workspace().workspace.state != Lifecycle::Active {
			return Err(invalid());
		}
		work::can_create_root(&who)?;
		Ok(Some(who))
	}

	async fn advance(
		&mut self,
		cx: &mut Cx<'_>,
		root: &mut ItemDoc,
		step: &ItemDoc,
		run: Option<&guild_contract::work::Run>,
	) -> Result<(), Fault> {
		use guild_contract_kit::wire;
		if root.wake_ms.is_some_and(|at| at <= cx.now_ms()) {
			return boxed(|| {
				self.finish(cx, root, ContractRunState::Failed, end(ContractEndReason::TimeLimit, None), None)
			})
			.await;
		}
		if self.engine.abi != engine()?.identity().abi {
			return Err(unavailable("The contract ABI for this run is unavailable."));
		}
		let version = self.version(cx).await?;
		let outline = &version.version.outline;
		let (orders, mut events) = turn::prefix(self).ok_or_else(invalid)?;
		let n = step.item.step.as_ref().ok_or_else(invalid)?.number;
		let index = n.checked_sub(1).ok_or_else(invalid)? as usize;
		let order = orders.get(index).ok_or_else(invalid)?;
		if self.steps.get(index).is_none_or(|s| s.item != step.item.id) {
			return Err(invalid());
		}
		// An automatic removal has no signed-in answerer. Stop directly
		// without inventing a decision or delivering an event to the module.
		if matches!(order, guild_contract_kit::kit::Order::Decide { .. })
			&& step.item.status == guild_contract::lifecycle::Status::Failed
			&& step.item.failure.as_ref().is_some_and(|f| f.code == "assignee_gone")
		{
			return self
				.finish(
					cx,
					root,
					ContractRunState::Stopped,
					end(
						ContractEndReason::AssigneeGone,
						Some("The person assigned to this decision can no longer work here."),
					),
					None,
				)
				.await;
		}
		let pending = if run.is_none()
			&& step.item.status == guild_contract::lifecycle::Status::Completed
			&& !matches!(order, guild_contract_kit::kit::Order::Decide { .. })
		{
			let id = self.steps[index].run_id.as_ref().ok_or_else(invalid)?;
			Some(cx.run(id).await?.run)
		} else {
			None
		};
		let (event, facts) =
			boxed(|| self.checked_answer(cx, outline, &orders, &events, step, run.or(pending.as_deref()))).await?;
		let encoded = BASE64.encode(wire::encode_event(&event).ok_or_else(invalid)?);
		let mut body = json!({"order":n,"event":encoded,"facts":super::facts::snapshot(&facts)});
		if run.is_none_or(|r| r.state == guild_contract::work::RunState::Revoked)
			&& step.item.failure.as_ref().is_some_and(|f| f.code == "assignee_gone")
		{
			body["reason"] = json!("assignee_gone");
		}
		self.append(cx, ChainKind::Event, body).await?;
		self.events.push(encoded);
		self.run.steps.open = self.run.steps.open.checked_sub(1).ok_or_else(invalid)?;
		let state = BASE64.decode(&self.state).map_err(|_| invalid())?;
		let input = turn::input(&self.needs, &state, &event).ok_or_else(invalid)?;
		events.push(event);
		let result = self.call(Workload::live(cx, &version)?, version.module, Export::Next, input).await?;
		let (turn, run) = match turn::check_answer(outline, self.run.ordered_in, &orders, &events, result) {
			Ok(answer) => answer,
			Err(code) => return boxed(|| self.invalid_turn(cx, root, code)).await,
		};
		let starter = match boxed(|| self.starter(cx)).await {
			Ok(Some(who)) => who,
			Ok(None) => {
				return self
					.finish(
						cx,
						root,
						ContractRunState::Failed,
						end(ContractEndReason::AccessLost, Some("The starter lost workspace membership.")),
						None,
					)
					.await;
			}
			Err(Fault::Refused(r)) if r.code.status() < 429 => {
				return self
					.finish(
						cx,
						root,
						ContractRunState::Failed,
						end(ContractEndReason::AccessLost, Some("The starter lost the right to give work here.")),
						None,
					)
					.await;
			}
			Err(error) => return Err(error),
		};
		boxed(|| self.apply(cx, &starter, root, outline, turn, run.steps)).await
	}
}

impl Cx<'_> {
	async fn active_connection(
		&mut self,
		id: &guild_contract::ids::RuntimeId,
	) -> Result<guild_contract::runtime::Connection, Fault> {
		let runtime: RuntimeDoc = self.tx.get(id.as_str()).await?.ok_or_else(invalid)?;
		if runtime.runtime.state != guild_contract::org::Lifecycle::Active {
			return Err(invalid());
		}
		self.connection_of(&runtime.runtime).await
	}

	pub(crate) async fn delegated_step(&mut self, link: &WorkItemStep) -> Result<bool, Fault> {
		let run: ContractRunDoc =
			self.tx.get(&within(&self.workspace_id(), &link.run_item_id)).await?.ok_or_else(invalid)?;
		if run.erased || run.run.ended_at.is_some() {
			return Ok(false);
		}
		run.delegated(&run.version(self).await?.version.outline)
	}

	pub async fn expire_contract(&mut self, root: &mut ItemDoc) -> Result<(), Fault> {
		let mut doc: ContractRunDoc =
			self.tx.get(&within(&self.workspace_id(), &root.item.id)).await?.ok_or_else(invalid)?;
		doc.finish(self, root, ContractRunState::Failed, end(ContractEndReason::TimeLimit, None), None).await
	}

	pub fn contract_closed<'a>(
		&'a mut self,
		doc: &'a mut ItemDoc,
		run: Option<&'a guild_contract::work::Run>,
	) -> std::pin::Pin<Box<dyn Future<Output = Result<(), Fault>> + Send + 'a>> {
		boxed(|| async move {
			if let Some(step) = &doc.item.step {
				let mut root = self.item(&step.run_item_id).await?;
				if root.item.status.is_terminal() {
					return Ok(());
				}
				if !self.app.contracts {
					return Err(invalid());
				}
				let mut saved: ContractRunDoc =
					self.tx.get(&within(&self.workspace_id(), &root.item.id)).await?.ok_or_else(invalid)?;
				if saved.run.ended_at.is_some() {
					return Err(invalid());
				}
				return boxed(|| saved.advance(self, &mut root, doc, run)).await;
			}
			if doc.item.contract.is_some() {
				let mut saved: ContractRunDoc =
					self.tx.get(&within(&self.workspace_id(), &doc.item.id)).await?.ok_or_else(invalid)?;
				if saved.run.ended_at.is_none() {
					saved
						.finish(self, doc, ContractRunState::Canceled, end(ContractEndReason::Closed, None), None)
						.await?;
				}
			}
			Ok(())
		})
	}
}

impl Cx<'_> {
	pub async fn pause_contracts(&mut self, stopped: bool) -> Result<(), Fault> {
		let workspace = self.workspace_id();
		let query = Query::default().is("open", workspace.as_str());
		let mut keys = self.tx.keys_of::<ContractRunDoc>(query).await?;
		// An older replica can still write unindexed records during a rollout.
		let old = Query::default().is("workspace", workspace.as_str()).before(INDEX_VERSION, CONTRACT_RUNS_VERSION);
		keys.extend(self.tx.keys_of::<ContractRunDoc>(old).await?);
		keys.sort_unstable();
		keys.dedup();
		self.tx.load::<ContractRunDoc>(keys.iter().cloned()).await?;
		let mut open = vec![];
		for key in keys {
			let doc: ContractRunDoc = self.tx.get(&key).await?.ok_or_else(invalid)?;
			if doc.run.ended_at.is_none() {
				open.push(doc);
			}
		}
		self.tx.load::<ItemDoc>(open.iter().map(|d| within(&workspace, &d.run.work_item_id))).await?;
		for mut doc in open {
			let mut root = self.item(&doc.run.work_item_id).await?;
			let kind = if stopped { ChainKind::Stopped } else { ChainKind::Continued };
			// The operator's reason and identity belong to the platform audit.
			doc.append(self, kind, json!({"reason":"workspace","by":self.actor})).await?;
			doc.save(self, &mut root).await?;
		}
		Ok(())
	}
}
