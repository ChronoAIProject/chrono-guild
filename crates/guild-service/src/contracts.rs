use std::{
	collections::{BTreeMap, BTreeSet},
	sync::LazyLock,
};

use axum::{extract::State, response::Response};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use guild_contract::{
	common::{Actor, Assignee, Page, PageQuery, Revision},
	confirmation::body_digest,
	contracts::*,
	error::ErrorCode,
	event::{Changed, ContractChanged, EventBody},
	ids::*,
	org::{Lifecycle, Role},
	runtime::{AgentOwner, Scope},
};

use crate::{
	app::Shared,
	cx::{Cx, Reply, Who, Words},
	docs::{ContractDoc, ContractVersionDoc, within, word},
	fault::{Fault, not_found, refuse},
	http,
	org::{forbidden, next},
	store::Query,
	texts::Clean,
	vault::sha256,
	views::reads_all,
};

// A format change needs a reader for runs pinned to the earlier version.
const _: () = assert!(guild_contract_kit::wire::FORMAT_VERSION == 1);

mod answers;
pub(crate) use answers::Exclusions;
mod facts;
pub mod graph;
mod history;
mod orders;
pub(crate) use orders::goal::quote;
pub mod runs;
mod turn;
pub mod verify;

pub const RUN_CALLS: &[&str] = &["moveContractRun"];

pub async fn unavailable(State(app): State<Shared>) -> Response {
	let why = if app.contracts { "Moving a contract run is not available yet." } else { "Contracts are switched off." };
	http::answer(Err(refuse(ErrorCode::NotFound, why)))
}

// Only the catalog entry is public. Copy the matching bytes into each
// workspace version so a later catalog update cannot change a live run.
struct BuiltIn {
	entry: BuiltInContract,
	module: &'static [u8],
}

fn built_in(
	key: &str,
	description: Option<&str>,
	replaces: Option<&str>,
	record: &[u8],
	module: &'static [u8],
) -> Option<BuiltIn> {
	let mut version: ContractVersion = serde_json::from_slice(record).ok()?;
	if !runs::built(&version) || version.build.as_ref()?.module_sha256 != body_digest(module) {
		return None;
	}
	graph::examples(&mut version);
	let entry = BuiltInContract {
		key: key.into(),
		name: version.outline.name.clone(),
		description: description.map(str::to_owned),
		replaces: replaces.map(str::to_owned),
		version,
	};
	Some(BuiltIn { entry, module })
}

type Package = (&'static str, Option<&'static str>, Option<&'static str>, &'static [u8], &'static [u8]);
const PACKAGES: &[Package] = include!(concat!(env!("OUT_DIR"), "/catalog.rs"));

static BUILT_INS: LazyLock<Vec<BuiltIn>> = LazyLock::new(|| {
	let catalog = PACKAGES.iter().map(|&(key, description, replaces, record, module)| {
		built_in(key, description, replaces, record, module).expect("invalid built-in contract")
	});
	#[cfg(test)]
	let catalog = catalog.chain(built_in("example", None, None, &tests::example(), tests::MODULE));
	catalog.collect()
});

fn check_profile(cx: &Cx<'_>, outline: &Outline) -> Result<(), Fault> {
	if outline.reviewed.is_some() && !cx.app.reviewed_contracts {
		return Err(refuse(ErrorCode::InvalidState, "Reviewed contracts are switched off."));
	}
	Ok(())
}

pub async fn list_built_in_contracts(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let mut items: Vec<_> = BUILT_INS
		.iter()
		.filter(|built| check_profile(cx, &built.entry.version.outline).is_ok())
		.map(|built| built.entry.clone())
		.collect();
	for entry in &mut items {
		entry.version.source = None;
	}
	Reply::json(200, &Page { items, next_cursor: None, as_of: None })
}

async fn viewer(cx: &mut Cx<'_>) -> Result<(), Fault> {
	if !reads_all(&cx.enter().await?) {
		return Err(forbidden("Reading contracts needs the scope `workspace_read`."));
	}
	Ok(())
}

pub async fn list_contracts(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	viewer(cx).await?;
	let query: ContractQuery = cx.query()?;
	let words = Words::of(query.q.as_deref());
	let mut all = Query::default().is("workspace", cx.workspace_id().as_str());
	if let Some(state) = query.state {
		all = all.is("state", word(state));
	}
	cx.page(all, query.limit, query.cursor, |doc: ContractDoc| words.are_in(&doc.contract.name).then_some(doc.contract))
		.await
}

async fn contract(cx: &mut Cx<'_>) -> Result<ContractDoc, Fault> {
	let id: ContractId = cx.path_id("contract_id")?;
	cx.tx.get(&within(&cx.workspace_id(), id)).await?.ok_or_else(not_found)
}

pub async fn get_contract(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	viewer(cx).await?;
	Reply::json(200, &contract(cx).await?.contract)
}

impl ContractDoc {
	fn with_approval(&self, mut version: ContractVersion) -> ContractVersion {
		if self.contract.approved_version == Some(version.number) {
			version.approval.clone_from(&self.approval);
		}
		version
	}

	async fn stored_version(&self, cx: &mut Cx<'_>) -> Result<ContractVersionDoc, Fault> {
		let number = cx.segment("number").parse().map_err(|_| not_found())?;
		let key = ContractVersionDoc::key_for(&self.contract.workspace_id, &self.contract.id, number);
		let mut doc: ContractVersionDoc = cx.tx.get(&key).await?.ok_or_else(not_found)?;
		doc.version = self.with_approval(doc.version);
		Ok(doc)
	}

	pub async fn save(&mut self, cx: &mut Cx<'_>, fields: &[&str]) -> Result<(), Fault> {
		if !fields.is_empty() {
			self.contract.revision = next(self.contract.revision);
			self.contract.updated_at = cx.time();
		}
		cx.tx.put(self).await?;
		let c = &self.contract;
		let change = Changed {
			id: c.id.clone(),
			revision: c.revision,
			fields: fields.iter().map(|s| (*s).to_owned()).collect(),
		};
		if fields.contains(&"approval") {
			cx.changed_fields.clone_from(&change.fields);
		}
		let event = ContractChanged { change, newest_version: c.newest_version, approved_version: c.approved_version };
		cx.emit(c.id.as_str(), Default::default(), EventBody::ContractChanged(event)).await?;
		Ok(())
	}

	async fn store_version(&self, cx: &mut Cx<'_>, submission: Submission) -> Result<ContractVersion, Fault> {
		let mut doc = ContractVersionDoc {
			built_in: Some(submission.built_in.is_some()),
			module: submission.built_in.map(|built| BASE64_STANDARD.encode(built.module)),
			workspace_id: self.contract.workspace_id.clone(),
			contract_id: self.contract.id.clone(),
			version: submission.version,
			image_id: None,
			build_status: None,
			tries: None,
			stopped: None,
		};
		cx.tx.put(&doc).await?;
		doc.version.source = None;
		Ok(doc.version)
	}
}

pub async fn list_versions(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	viewer(cx).await?;
	let doc = contract(cx).await?;
	let query: PageQuery = cx.query()?;
	let versions =
		Query::default().is("workspace", cx.workspace_id().as_str()).is("contract", doc.contract.id.as_str());
	cx.page(versions, query.limit, query.cursor, |mut d: ContractVersionDoc| {
		d.version.source = None;
		Some(doc.with_approval(d.version))
	})
	.await
}

pub async fn get_version(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	viewer(cx).await?;
	Reply::json(200, &contract(cx).await?.stored_version(cx).await?.version)
}

pub async fn author(cx: &mut Cx<'_>) -> Result<Actor, Fault> {
	let who = cx.enter().await?;
	match &who {
		Who::Member(m) if m.role >= Role::Member => {}
		Who::Agent(_, connection) if connection.scopes.contains(&Scope::WorkCreate) => {}
		_ => return Err(forbidden("Only a member or an agent who can create work can publish contracts.")),
	}
	Ok(who.actor())
}

fn source_hash(outline: &str, source: &str) -> String {
	sha256(&[outline.as_bytes(), source.as_bytes()])
}

struct Submission {
	built_in: Option<&'static BuiltIn>,
	version: ContractVersion,
}

fn submission(cx: &Cx<'_>, id: &ContractId, number: u32, by: Actor) -> Result<Submission, Fault> {
	match cx.body()? {
		CreateContract::BuiltIn { built_in } => {
			let built = BUILT_INS
				.iter()
				.find(|c| c.entry.key == built_in)
				.ok_or_else(|| Fault::field("/built_in", "is not a built-in contract"))?;
			check_profile(cx, &built.entry.version.outline)?;
			let mut version = ContractVersion {
				contract_id: Some(id.clone()),
				number,
				published_by: by,
				published_at: cx.time(),
				..built.entry.version.clone()
			};
			graph::examples(&mut version);
			Ok(Submission { built_in: Some(built), version })
		}
		CreateContract::Source { outline, source } => {
			for (what, size, limit) in [
				("The outline is", outline.len(), MAX_OUTLINE_BYTES),
				("The two files total", outline.len() + source.len(), MAX_CONTRACT_BYTES),
			] {
				if size > limit {
					let detail = format!("{what} {size} bytes, {} over the {} KiB limit.", size - limit, limit / 1024);
					return Err(refuse(ErrorCode::PayloadTooLarge, detail));
				}
			}
			let invalid = || Fault::field("/outline", "must describe a contract outline");
			let value = serde_json::from_str(&outline).map_err(|_| invalid())?;
			if !cx.app.checks.valid_outline(&value) {
				return Err(invalid());
			}
			let parsed: Outline = serde_json::from_str(&outline).map_err(|_| invalid())?;
			check_profile(cx, &parsed)?;
			Clean::default().name("/outline/name", &parsed.name)?;
			for (i, step) in parsed.steps.iter().enumerate() {
				Clean::default().name("/outline", &step.name)?;
				if step.kind != StepKind::Check && value["steps"][i].get("report").is_some() {
					return Err(Fault::field("/outline", "only a check can require a report"));
				}
			}
			let mut phases = BTreeSet::new();
			for (i, state) in parsed.states.iter().enumerate() {
				Clean::default().name("/outline", &state.name)?;
				let phase = parsed.library_phase(state);
				// A submitted null and an omitted phase both deserialize as None.
				if value["states"][i].get("phase").is_some() && (state.phase.is_none() || phase.is_none()) {
					return Err(Fault::field("/outline", "omit phase or name a library block"));
				}
				if let Some(phase) = phase
					&& !phases.insert(phase)
				{
					return Err(Fault::field("/outline", "only one state can use each library block"));
				}
			}
			let version = ContractVersion {
				contract_id: Some(id.clone()),
				number,
				hash: source_hash(&outline, &source),
				state: VersionState::Submitted,
				outline: parsed,
				promises: vec![],
				proven: false,
				build: None,
				problems: vec![],
				examples: vec![],
				source: Some(Source { outline, rust: source }),
				published_by: by,
				published_at: cx.time(),
				approval: None,
			};
			Ok(Submission { built_in: None, version })
		}
	}
}

pub async fn create_contract(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let created_by = author(cx).await?;
	cx.open_workspace()?;
	let id = cx.id();
	let submitted = submission(cx, &id, 1, created_by.clone())?;
	let contract = Contract {
		id,
		workspace_id: cx.workspace_id(),
		revision: Revision(1),
		name: submitted.version.outline.name.clone(),
		state: Lifecycle::Active,
		built_in: submitted.built_in.map(|b| b.entry.key.clone()),
		newest_version: 1,
		approved_version: None,
		created_by,
		created_at: cx.time(),
		updated_at: cx.time(),
	};
	cx.target = Some(contract.id.to_string());
	let mut doc = ContractDoc { contract, approval: None };
	doc.store_version(cx, submitted).await?;
	doc.save(cx, &[]).await?;
	Reply::json(201, &doc.contract)
}

pub async fn publish(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let by = author(cx).await?;
	cx.open_workspace()?;
	let mut doc = contract(cx).await?;
	let number = doc
		.contract
		.newest_version
		.checked_add(1)
		.ok_or_else(|| refuse(ErrorCode::InvalidState, "This contract has no more version numbers."))?;
	let version = submission(cx, &doc.contract.id, number, by)?;
	doc.contract.newest_version = number;
	let answer = doc.store_version(cx, version).await?;
	doc.save(cx, &["newest_version"]).await?;
	Reply::json(201, &answer)
}

fn independence_error(field: String, message: impl Into<String>) -> Fault {
	let mut fault = Fault::field(field, message);
	if let Fault::Refused(r) = &mut fault {
		r.code = ErrorCode::NotIndependent;
	}
	fault
}

// Neither a fixed reviewer nor a check agent can do any of the work,
// including parts assigned after approval. A department names no worker yet.
fn fixed_reviewers<'a>(
	outline: &Outline,
	roles: &'a BTreeMap<String, Assignee>,
	checks: &'a BTreeMap<String, AgentId>,
) -> Result<Vec<(&'a str, String)>, Fault> {
	let mut fixed = Vec::new();
	for step in &outline.steps {
		let (field, worker) = match step.kind {
			StepKind::Review => {
				let name = step.role.as_ref().ok_or_else(runs::invalid)?;
				let worker = roles.get(name).ok_or_else(runs::invalid)?;
				if matches!(worker, Assignee::Department { .. }) {
					continue;
				}
				(format!("/roles/{name}"), crate::docs::assignee_id(worker))
			}
			StepKind::Check => {
				let name = step.run.as_ref().ok_or_else(runs::invalid)?;
				let worker = checks.get(name).ok_or_else(runs::invalid)?;
				(format!("/checks/{name}"), worker.as_str())
			}
			_ => continue,
		};
		fixed.push((worker, field));
	}
	Ok(fixed)
}

fn in_phase(outline: &Outline, step: &StepOutline, phase: &str) -> bool {
	outline.states.iter().any(|state| state.steps.contains(&step.number) && outline.library_phase(state) == Some(phase))
}

fn binding(outline: &Outline, step: &StepOutline, assignee: &Assignee, field: &str) -> Result<(), Fault> {
	if step.kind == StepKind::Decide && !matches!(assignee, Assignee::Member(_)) {
		return Err(Fault::field(field, "choose a person to answer this question"));
	}
	if in_phase(outline, step, "Judging") && (step.kind != StepKind::Review || !matches!(assignee, Assignee::Agent(_)))
	{
		return Err(Fault::field(field, "choose one named agent to judge this result"));
	}
	Ok(())
}

async fn assignments(
	cx: &mut Cx<'_>,
	who: &Who,
	originator: &MemberId,
	outline: &Outline,
	roles: &BTreeMap<String, Assignee>,
	checks: &BTreeMap<String, AgentId>,
) -> Result<(), Fault> {
	if outline.reviewed.as_ref().is_some_and(|r| r.delegate_input.is_some()) {
		for (i, step) in outline.steps.iter().enumerate() {
			if in_phase(outline, step, "RiskChecks") && !step.report {
				return Err(Fault::field(format!("/steps/{i}/report"), "a risk check needs a report"));
			}
		}
	}
	let mut owners = BTreeMap::new();
	for role in &outline.roles {
		let field = format!("/roles/{}", role.name);
		if role.apart == Some(Apart::Unknown) {
			return Err(Fault::field(field, "has an unknown independence rule"));
		}
		let assignee = roles.get(&role.name).ok_or_else(|| Fault::field(&field, "needs an assignee"))?;
		if role.person && !matches!(assignee, Assignee::Member(_)) {
			return Err(Fault::field(field, "needs a person"));
		}
		let mut values = false;
		for step in outline.steps.iter().filter(|s| s.role.as_ref() == Some(&role.name)) {
			binding(outline, step, assignee, &field)?;
			if in_phase(outline, step, "Judging")
				&& let Assignee::Agent(id) = assignee
				&& checks.values().any(|check| check == id)
			{
				return Err(independence_error(field, "choose a judge who runs none of the checks"));
			}
			values |= step.kind == StepKind::Review || guild_contract::values::requires_values(&step.gives);
		}
		orders::available(cx, who, originator, assignee, &field, values, None).await?;
		let owner = match assignee {
			Assignee::Member(id) => AgentOwner::Member(id.clone()),
			Assignee::Agent(id) => cx.agent(id).await?.agent.owner,
			Assignee::Department { .. } => continue,
		};
		owners.insert(&role.name, cx.effective_owner(owner).await?);
	}
	for role in &outline.roles {
		let Some(owner) = owners.get(&role.name) else { continue };
		for other in &role.never {
			let Some(another) = owners.get(other) else { continue };
			if roles[&role.name] == roles[other] || (role.apart == Some(Apart::Owners) && owner == another) {
				return Err(independence_error(
					format!("/roles/{}", role.name),
					format!("must be independent of {other}"),
				));
			}
		}
	}
	for name in roles.keys() {
		if !outline.roles.iter().any(|r| r.name == *name) {
			return Err(Fault::field(format!("/roles/{name}"), "is not a role in this version"));
		}
	}
	for name in &outline.commands {
		let field = format!("/checks/{name}");
		let id = checks.get(name).ok_or_else(|| Fault::field(&field, "needs a check agent"))?;
		let check = outline.steps.iter().filter(|s| s.run.as_ref() == Some(name)).max_by_key(|s| s.report);
		orders::available(cx, who, originator, &Assignee::Agent(id.clone()), &field, check.is_some(), check).await?;
	}
	// A fixed reviewer or command runner cannot check their own work.
	let mut work = BTreeMap::new();
	for step in &outline.steps {
		if step.kind != StepKind::Work {
			continue;
		}
		let name = step.role.as_ref().ok_or_else(runs::invalid)?;
		let worker = roles.get(name).ok_or_else(runs::invalid)?;
		if !matches!(worker, Assignee::Department { .. }) {
			work.insert(crate::docs::assignee_id(worker), name);
		}
	}
	for (worker, field) in fixed_reviewers(outline, roles, checks)? {
		if let Some(name) = work.get(worker) {
			return Err(independence_error(field, format!("choose someone who does not do the work of {name}")));
		}
	}
	for name in checks.keys() {
		if !outline.commands.contains(name) {
			return Err(Fault::field(format!("/checks/{name}"), "is not a command in this version"));
		}
	}
	Ok(())
}

pub async fn approve(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.need_person()?;
	let member = cx.enter_as(Role::Admin).await?;
	cx.open_workspace()?;
	let wanted: ApproveContract = cx.body()?;
	let mut doc = contract(cx).await?;
	let stored = doc.stored_version(cx).await?;
	let version = &stored.version;
	if version.hash != wanted.hash {
		return Err(Fault::field("/hash", "does not match this version"));
	}
	if version.state != VersionState::Built {
		return Err(refuse(
			ErrorCode::InvalidState,
			"Only built versions can be approved. This server does not run submitted source.",
		));
	}
	assignments(cx, &Who::Member(member.clone()), &member.id, &version.outline, &wanted.roles, &wanted.checks).await?;
	if !stored.is_catalog_version() {
		if !runs::built(version) {
			return Err(runs::invalid());
		}
		let build = version.build.as_ref().ok_or_else(runs::invalid)?;
		runs::checked_module(stored.module.as_deref(), &build.module_sha256)?;
		stored.check_image(&mut cx.tx).await?;
	}
	let mut version = stored.version;
	version.source = None;
	if version
		.approval
		.as_ref()
		.is_some_and(|a| a.roles == wanted.roles && a.checks == wanted.checks && a.approved_by == member.id)
	{
		return Reply::json(200, &version);
	}
	let replacing = doc.contract.approved_version == Some(version.number);
	doc.contract.approved_version = Some(version.number);
	doc.approval = Some(Approval {
		hash: wanted.hash,
		roles: wanted.roles,
		checks: wanted.checks,
		approved_by: member.id,
		approved_at: cx.time(),
		revision: next(doc.contract.revision),
	});
	let fields: &[_] = if replacing { &["approval"] } else { &["approved_version", "approval"] };
	doc.save(cx, fields).await?;
	Reply::json(200, &doc.with_approval(version))
}

pub async fn revoke(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.need_person()?;
	cx.enter_as(Role::Admin).await?;
	cx.open_workspace()?;
	let mut doc = contract(cx).await?;
	if doc.stored_version(cx).await?.version.approval.is_some() {
		doc.contract.approved_version = None;
		doc.approval = None;
		doc.save(cx, &["approved_version", "approval"]).await?;
	}
	Ok(Reply::empty())
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	pub(super) const MODULE: &[u8] = include_bytes!("../tests/contract_fixture/guest.wasm");

	pub(super) fn example() -> Vec<u8> {
		let by = Actor::System;
		let at = "2026-01-01T00:00:00Z";
		let outline = json!({"name":"Example","needs":[{"name":"part","type":"number","required":true}],
			"roles":[{"name":"writer","about":"Write"}],"limits":{"steps":2,"at_once":1,"days":1},
			"steps":[{"number":1,"kind":"work","name":"Draft","role":"writer"}],
			"states":[{"number":1,"name":"Drafting","steps":[1],"next":[{"to":4}]},
				{"number":2,"name":"Review","steps":[],"next":[]},
				{"number":3,"name":"Choose","steps":[],"next":[]},
				{"number":4,"name":"End","steps":[],"next":[]}],"commands":[]});
		let rust = include_str!("../tests/contract_fixture/guest.rs");
		let hash = source_hash(&outline.to_string(), rust);
		serde_json::to_vec(&json!({
			"outline_sha256":body_digest(outline.to_string().as_bytes()),"contract_sha256":body_digest(rust.as_bytes()),
			"number":1,"hash":hash,"state":"built","published_by":by,"published_at":at,
			"outline":outline,"source":{"outline":outline.to_string(),"rust":rust},
			"promises":[{"id":"ends","text":"The run ends.","proven":true}],"proven":true,
			"build":{"source_sha256":hash,"module_sha256":body_digest(MODULE),
				"compiler":"1","verus":"1","library":"1","built_by":by,"built_at":at},
			"examples":[{"example":"all_good","needs":{"part":3},"graph":{
				"contract":{"name":"Example","version":1,"hash":hash},"partial":false,"nodes":[],"edges":[]
			}}]
		}))
		.unwrap()
	}

	#[test]
	fn a_built_in_requires_the_matching_module() {
		let record = example();
		assert!(built_in("example", None, None, &record, MODULE).is_some());
		assert!(built_in("example", None, None, &record, b"other").is_none());
		assert!(built_in("example", None, None, b"{}", MODULE).is_none());
	}

	#[cfg(feature = "mock")]
	#[tokio::test]
	async fn a_built_in_arrives_with_its_build_promises_and_examples() {
		use crate::{
			app::{App, PushPolicy},
			auth::Identity,
			keys::Keys,
			store::Store,
			vault::random,
		};
		use guild_client::{Client, Credential};
		use std::sync::Arc;

		let keys = Keys::local(&random(), false, Arc::default());
		let store = Store::memory();
		keys.load(&store).await.unwrap();
		let mut app = App::new(store, Identity::Development(Box::default()), keys, PushPolicy::Local);
		app.contracts = true;
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let url = format!("http://{}", listener.local_addr().unwrap());
		let router = http::router(Arc::new(app));
		let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
		let token = Credential::Bearer("dev-person-owner".into());
		let person = Client::new(reqwest::Client::new(), &url, Some(token));
		let space = json!({"owner":{"type":"person","id":"owner"},"name":"Test","key_prefix":"EX"});
		let workspace = person.create_workspace(&serde_json::from_value(space).unwrap(), "workspace").await.unwrap();
		let id = workspace.id;
		let catalog = person.list_built_in_contracts().await.unwrap();
		let entry = catalog.items.iter().find(|entry| entry.key == "example").unwrap();
		assert!(entry.version.source.is_none());
		let from_key = CreateContract::BuiltIn { built_in: entry.key.clone() };
		let contract = person.create_contract(&id, &from_key, "contract").await.unwrap();
		assert_eq!(contract.built_in.as_ref(), Some(&entry.key));
		let built = person.get_contract_version(&id, &contract.id, 1).await.unwrap();
		assert_eq!(built.state, VersionState::Built);
		let files = built.source.unwrap();
		assert_eq!(built.hash, source_hash(&files.outline, &files.rust));
		assert_eq!(built.build.unwrap().source_sha256, built.hash);
		let mut examples = entry.version.examples.clone();
		examples[0].graph.contract.id = Some(contract.id.clone());
		assert_eq!(built.examples, examples);
		let second = person.publish_contract_version(&id, &contract.id, &from_key, "again").await.unwrap();
		assert_eq!(second.examples[0].graph.contract.version, 2);
		assert_eq!(built.promises, entry.version.promises);
		assert!(built.proven);
		let roles = [("writer".into(), Assignee::Member(workspace.escalation_contact))].into();
		let request = ApproveContract { hash: built.hash, roles, checks: Default::default() };
		let approved = person.approve_contract(&id, &contract.id, 1, &request).await.unwrap();
		assert!(approved.approval.is_some());
		let start = serde_json::from_value(json!({"needs":{"part":3}})).unwrap();
		let root = person.start_contract(&id, &contract.id, &start, "start").await.unwrap();
		let graph = person.get_contract_graph(&id, &root.id).await.unwrap();
		let child = graph.nodes[1].work_item_id.as_ref().unwrap();
		let claim = guild_contract::work::Claim { lease_seconds: None, accepts_guidance: false };
		let held = person.claim_work_item(&id, child, &claim, "claim").await.unwrap();
		let result = serde_json::from_value(json!({"result":{"summary":"Ready"}})).unwrap();
		person.submit_run(&guild_client::Held::from(&held), &result, "submit").await.unwrap();
		assert_eq!(person.get_contract_run(&id, &root.id).await.unwrap().state, ContractRunState::Done);
		assert!(person.verify_contract_run(&id, &root.id).await.unwrap().ok);
		let history = person.list_contract_history(&id, &root.id, &PageQuery::default()).await.unwrap();
		let guide = include_str!("../../../spec/contracts.md");
		let mut lines = guide.split_once("### Replay a turn").unwrap().1.lines().filter(|l| l.starts_with("| "));
		for (n, key) in [(1, "needs"), (2, "state"), (2, "orders"), (3, "event"), (4, "state"), (4, "orders")] {
			let frame = history.items[n - 1].body.as_ref().unwrap()[key].as_str().unwrap();
			let row = format!("| {n} | {key} | `{frame}` |");
			assert!(lines.any(|line| line == row));
		}
		server.abort();
	}
}
