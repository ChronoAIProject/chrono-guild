use super::support::*;
use base64::{Engine, prelude::BASE64_STANDARD};
use guild_client::contract::{
	common::{Assignee, PageQuery},
	confirmation::body_digest,
	contracts::*,
	ids::*,
	work::*,
};
use serde_json::{Value, json};

pub const GUEST: &[u8] = include_bytes!("guest.wasm");

pub fn outline() -> Value {
	json!({
		"name":"Publish a note", "needs":[{"name":"part","type":"number","required":true},
			{"name":"topic","type":"text","required":false}],
		"roles":[{"name":"writer","about":"Write a note"}],
		"limits":{"steps":8,"at_once":3,"days":1},
		"steps":[{"number":1,"kind":"work","name":"Draft","role":"writer",
			"gives":[{"name":"note","type":"text","required":true}]}],
		"states":[{"number":1,"name":"Drafting","steps":[1],"next":[]}], "commands":[]
	})
}

pub async fn build(guild: &Guild, office: &Office, outline: Value) -> Outcome<(ContractId, ApproveContract)> {
	assert_eq!(body_digest(GUEST), &include_str!("guest.sha256")[..64]);
	build_module(guild, office, outline, include_str!("guest.rs"), GUEST).await
}

pub async fn build_module(
	guild: &Guild,
	office: &Office,
	outline: Value,
	source: &str,
	module: &[u8],
) -> Outcome<(ContractId, ApproveContract)> {
	let (id, person) = (&office.workspace.id, &office.person);
	let files = CreateContract::Source { outline: outline.to_string(), source: source.into() };
	let cid = person.create_contract(id, &files, &random()).await?.id;
	let hash = person.get_contract_version(id, &cid, 1).await?.hash;
	guild
		.edit("contract_versions", &format!("{id}/{cid}/0000000001"), |doc| {
			doc["module"] = json!(BASE64_STANDARD.encode(module));
			doc["image_id"] = json!("a".repeat(40));
			let version = &mut doc["version"];
			version["state"] = json!("built");
			version["build"] = json!({
				"source_sha256":hash, "logic_sha256":"1".repeat(64),"module_sha256":body_digest(module), "compiler":"1","verus":"1","library":"1",
				"built_by":{"type":"system"},"built_at":version["published_at"]
			});
		})
		.await?;
	let member = person.list_members(id, &PageQuery::default()).await?.items.remove(0);
	let roles = [("writer".into(), Assignee::Member(member.id))].into();
	Ok((cid, ApproveContract { hash, roles, checks: Default::default() }))
}

pub fn start(part: i64) -> StartContract {
	serde_json::from_value(json!({"needs":{"part":part,"topic":"A private subject"}})).unwrap()
}

pub async fn children(office: &Office, root: &WorkItemId) -> Outcome<Vec<WorkItem>> {
	let query = WorkItemQuery { parent_id: Some(root.clone()), ..Default::default() };
	let mut items = office.person.list_work_items(&office.workspace.id, &query).await?.items;
	items.sort_by_key(|item| item.step.as_ref().unwrap().number);
	Ok(items)
}

pub fn steps() -> Value {
	let mut spec = outline();
	spec["roles"] = json!([{"name":"writer","about":"Draft"},{"name":"reader","about":"Review","never":["writer"]},{"name":"owner","about":"Choose","person":true}]);
	spec["commands"] = json!(["validate"]);
	spec["steps"] = json!([
		{"number":1,"kind":"work","name":"Draft","role":"writer",
			"gives":[{"name":"note","type":"text","required":true},{"name":"revision","type":"commit","required":true},
				{"name":"branch","type":"text","required":true}]},
		{"number":2,"kind":"check","name":"Check","run":"validate"},
		{"number":3,"kind":"review","name":"Review","role":"reader"},
		{"number":4,"kind":"decide","name":"Publish?","role":"owner","options":["Publish","Stop"],"release":"Publish"}
	]);
	spec["states"] = json!([
		{"number":1,"name":"Draft","steps":[1],"next":[{"to":2},{"to":3},{"to":4}]},
		{"number":2,"name":"Check","steps":[2,3],"next":[{"to":5},{"to":6}]},
		{"number":3,"name":"Choose","steps":[4],"next":[{"to":4}]},
		{"number":4,"name":"End","steps":[],"next":[]},
		{"number":5,"name":"Waiting","steps":[],"next":[{"to":1},{"to":3}]},
		{"number":6,"name":"Changes","steps":[],"next":[{"to":1}]}
	]);
	spec
}

pub async fn reporting(guild: &Guild, office: &Office) -> Outcome<(ContractId, ApproveContract)> {
	use guild_client::contract::org::{PutMember, Role};

	let mut spec = steps();
	spec["steps"][1]["report"] = json!(true);
	let (cid, mut approval) = build(guild, office, spec).await?;
	let reader = office.person.put_member(&office.workspace.id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	approval.roles.insert("owner".into(), approval.roles["writer"].clone());
	approval.roles.insert("reader".into(), Assignee::Member(reader.id));
	approval.checks.insert("validate".into(), office.agents[0].id.clone());
	Ok((cid, approval))
}

pub async fn to_check(office: &Office, cid: &ContractId, commit: &str) -> Outcome<(WorkItem, WorkItem)> {
	let (id, p) = (&office.workspace.id, &office.person);
	let root = p.start_contract(id, cid, &start(1), &random()).await?;
	let work = children(office, &root.id).await?.remove(0);
	let run = p.claim_work_item(id, &work.id, &claim(None), &random()).await?;
	let answer = serde_json::from_value(json!({"result":{"summary":"Ready","output":{"values":{
		"note":"Read this note","branch":"draft","revision":commit
	}}}}))?;
	p.submit_run(&guild_client::Held::from(&run), &answer, &random()).await?;
	let mut items = children(office, &root.id).await?;
	Ok((items.remove(1), items.remove(1)))
}
