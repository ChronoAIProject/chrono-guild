use std::{
	collections::{BTreeMap, BTreeSet},
	sync::LazyLock,
};

use axum::{extract::State, response::Response};
use guild_contract::{
	common::{Actor, Assignee, Page, PageQuery, Revision},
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

pub const RUN_CALLS: &[&str] = &[
	"startContract",
	"getContractRun",
	"getContractGraph",
	"listContractHistory",
	"verifyContractRun",
	"moveContractRun",
];

pub async fn unavailable(State(app): State<Shared>) -> Response {
	let why = if app.contracts { "Contracts are not available yet." } else { "Contracts are switched off." };
	http::answer(Err(refuse(ErrorCode::NotFound, why)))
}

static BUILT_INS: LazyLock<Vec<BuiltInContract>> = LazyLock::new(|| {
	vec![
		#[cfg(test)]
		tests::example(),
	]
});

pub async fn list_built_in_contracts(_: &mut Cx<'_>) -> Result<Reply, Fault> {
	let mut items = BUILT_INS.clone();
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

	async fn version(&self, cx: &mut Cx<'_>) -> Result<ContractVersion, Fault> {
		let number = cx.segment("number").parse().map_err(|_| not_found())?;
		let key = ContractVersionDoc::key_for(&self.contract.workspace_id, &self.contract.id, number);
		let doc: ContractVersionDoc = cx.tx.get(&key).await?.ok_or_else(not_found)?;
		Ok(self.with_approval(doc.version))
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

	async fn store_version(&self, cx: &mut Cx<'_>, version: ContractVersion) -> Result<ContractVersion, Fault> {
		let mut doc = ContractVersionDoc {
			workspace_id: self.contract.workspace_id.clone(),
			contract_id: self.contract.id.clone(),
			version,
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
	Reply::json(200, &contract(cx).await?.version(cx).await?)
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

fn submission(
	cx: &Cx<'_>,
	id: &ContractId,
	number: u32,
	by: Actor,
) -> Result<(Option<String>, ContractVersion), Fault> {
	match cx.body()? {
		CreateContract::BuiltIn { built_in } => {
			let entry = BUILT_INS
				.iter()
				.find(|c| c.key == built_in)
				.ok_or_else(|| Fault::field("/built_in", "is not a built-in contract"))?;
			let version = ContractVersion {
				contract_id: Some(id.clone()),
				number,
				published_by: by,
				published_at: cx.time(),
				..entry.version.clone()
			};
			Ok((Some(built_in), version))
		}
		CreateContract::Source { outline, source } => {
			if outline.len() > MAX_OUTLINE_BYTES || outline.len() + source.len() > MAX_CONTRACT_BYTES {
				return Err(refuse(
					ErrorCode::PayloadTooLarge,
					"The outline must fit in 32 KiB and both files in 96 KiB.",
				));
			}
			let invalid = || Fault::field("/outline", "must describe a contract outline");
			let value = serde_json::from_str(&outline).map_err(|_| invalid())?;
			if !cx.app.checks.valid_outline(&value) {
				return Err(invalid());
			}
			let parsed: Outline = serde_json::from_str(&outline).map_err(|_| invalid())?;
			Clean::default().name("/outline/name", &parsed.name)?;
			parsed.steps.iter().try_for_each(|step| Clean::default().name("/outline", &step.name))?;
			let mut phases = BTreeSet::new();
			for (i, state) in parsed.states.iter().enumerate() {
				Clean::default().name("/outline", &state.name)?;
				let phase = state.library_phase();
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
			Ok((None, version))
		}
	}
}

pub async fn create_contract(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let created_by = author(cx).await?;
	cx.open_workspace()?;
	let id = cx.id();
	let (built_in, version) = submission(cx, &id, 1, created_by.clone())?;
	let contract = Contract {
		id,
		workspace_id: cx.workspace_id(),
		revision: Revision(1),
		name: version.outline.name.clone(),
		state: Lifecycle::Active,
		built_in,
		newest_version: 1,
		approved_version: None,
		created_by,
		created_at: cx.time(),
		updated_at: cx.time(),
	};
	cx.target = Some(contract.id.to_string());
	let mut doc = ContractDoc { contract, approval: None };
	doc.store_version(cx, version).await?;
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
	let (_, version) = submission(cx, &doc.contract.id, number, by)?;
	doc.contract.newest_version = number;
	let answer = doc.store_version(cx, version).await?;
	doc.save(cx, &["newest_version"]).await?;
	Reply::json(201, &answer)
}

async fn assignments(cx: &mut Cx<'_>, outline: &Outline, wanted: &ApproveContract) -> Result<(), Fault> {
	let mut owners = BTreeMap::new();
	for role in &outline.roles {
		let field = format!("/roles/{}", role.name);
		if role.apart == Some(Apart::Unknown) {
			return Err(Fault::field(field, "has an unknown independence rule"));
		}
		let assignee = wanted.roles.get(&role.name).ok_or_else(|| Fault::field(&field, "needs an assignee"))?;
		if role.person && !matches!(assignee, Assignee::Member(_)) {
			return Err(Fault::field(field, "needs a person"));
		}
		let owner = match assignee {
			Assignee::Member(id) => {
				if !cx.able(id).await? {
					return Err(Fault::field(field, "needs an active member who can work here"));
				}
				AgentOwner::Member(id.clone())
			}
			Assignee::Agent(id) => {
				let agent = cx.active_agent(id, &field).await?;
				cx.can_be_chosen(&agent, &field).await?;
				agent.owner
			}
			Assignee::Department { id, role } => {
				cx.open_department(id, &field).await?;
				if let Some(role) = role {
					cx.role_is_there(id, role, &field).await?;
				}
				continue;
			}
		};
		owners.insert(&role.name, cx.effective_owner(owner).await?);
	}
	for role in &outline.roles {
		let Some(owner) = owners.get(&role.name) else { continue };
		for other in &role.never {
			let Some(another) = owners.get(other) else { continue };
			if wanted.roles[&role.name] == wanted.roles[other]
				|| (role.apart == Some(Apart::Owners) && owner == another)
			{
				let mut error =
					Fault::field(format!("/roles/{}", role.name), format!("must be independent of {other}"));
				if let Fault::Refused(refusal) = &mut error {
					refusal.code = ErrorCode::NotIndependent;
				}
				return Err(error);
			}
		}
	}
	for name in wanted.roles.keys() {
		if !outline.roles.iter().any(|r| r.name == *name) {
			return Err(Fault::field(format!("/roles/{name}"), "is not a role in this version"));
		}
	}
	for name in &outline.commands {
		let field = format!("/checks/{name}");
		let id = wanted.checks.get(name).ok_or_else(|| Fault::field(&field, "needs a check agent"))?;
		let agent = cx.active_agent(id, &field).await?;
		cx.can_be_chosen(&agent, &field).await?;
	}
	for name in wanted.checks.keys() {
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
	let mut version = doc.version(cx).await?;
	if version.hash != wanted.hash {
		return Err(Fault::field("/hash", "does not match this version"));
	}
	if version.state != VersionState::Built {
		return Err(refuse(ErrorCode::InvalidState, "Only a built version can be approved."));
	}
	assignments(cx, &version.outline, &wanted).await?;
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
	if doc.version(cx).await?.approval.is_some() {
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

	pub(super) fn example() -> BuiltInContract {
		let by = Actor::System;
		let at = "2026-01-01T00:00:00Z";
		let outline = json!({"name":"Example","needs":[],"roles":[],
			"limits":{"steps":1,"at_once":1,"days":1},"steps":[],"states":[],"commands":[]});
		let rust = "fn example() {}";
		let hash = source_hash(&outline.to_string(), rust);
		serde_json::from_value(json!({
			"key":"example","name":"Example",
			"version":{
				"number":1,"hash":hash,"state":"built","published_by":by,"published_at":at,
				"outline":outline,"source":{"outline":outline.to_string(),"rust":rust},
				"promises":[{"id":"ends","text":"The run ends.","proven":true}],"proven":true,
				"build":{"source_sha256":hash,"module_sha256":"cd".repeat(32),
					"compiler":"1","verus":"1","library":"1","built_by":by,"built_at":at},
				"examples":[{"example":"all_good","needs":{},"graph":{
					"contract":{"name":"Example","version":1,"hash":hash},"partial":false,"nodes":[],"edges":[]
				}}]
			}
		}))
		.unwrap()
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
		let id = person.create_workspace(&serde_json::from_value(space).unwrap(), "workspace").await.unwrap().id;
		let catalog = person.list_built_in_contracts().await.unwrap();
		let entry = &catalog.items[0];
		assert!(entry.version.source.is_none());
		let from_key = CreateContract::BuiltIn { built_in: entry.key.clone() };
		let contract = person.create_contract(&id, &from_key, "contract").await.unwrap();
		assert_eq!(contract.built_in.as_ref(), Some(&entry.key));
		let built = person.get_contract_version(&id, &contract.id, 1).await.unwrap();
		assert_eq!(built.state, VersionState::Built);
		let files = built.source.unwrap();
		assert_eq!(built.hash, source_hash(&files.outline, &files.rust));
		assert_eq!(built.build.unwrap().source_sha256, built.hash);
		assert_eq!(built.examples, entry.version.examples);
		assert_eq!(built.promises, entry.version.promises);
		assert!(built.proven);
		let request = ApproveContract { hash: built.hash, roles: Default::default(), checks: Default::default() };
		let approved = person.approve_contract(&id, &contract.id, 1, &request).await.unwrap();
		assert!(approved.approval.is_some());
		server.abort();
	}
}
