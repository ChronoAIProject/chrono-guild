mod support;

use guild_client::contract::{
	common::PageQuery,
	contracts::{ContractQuery, CreateContract, VersionState},
	error::ErrorCode,
	org::Lifecycle,
	runtime::Delivery,
};
use serde_json::json;
use support::*;

fn files(name: &str, rust: &str) -> CreateContract {
	let outline = json!({
		"name":name, "needs":[], "roles":[], "limits":{"steps":1,"at_once":1,"days":1},
		"steps":[], "states":[], "commands":[]
	});
	CreateContract::Source { outline: outline.to_string(), source: rust.into() }
}

#[tokio::test(flavor = "multi_thread")]
async fn submitted_files_replay_and_only_the_version_read_returns_source() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	assert!(person.list_built_in_contracts().await?.items.is_empty());
	let malformed = CreateContract::Source { outline: "{}".into(), source: "text".into() };
	let oversized = files("Test", &"字".repeat(32 * 1024));
	for (request, expected) in [(malformed, ErrorCode::InvalidRequest), (oversized, ErrorCode::PayloadTooLarge)] {
		let error = person.create_contract(id, &request, &random()).await.unwrap_err();
		assert_eq!(error.code(), Some(expected));
	}
	let first = files("Check code", "fn check() {}");
	let other = CreateContract::Source {
		outline: concat!(
			r#"{"name":"Test","needs":[],"roles":[],"limits":{"steps":1,"at_once":1,"days":1},"#,
			r#""steps":[],"states":[],"commands":[]}"#
		)
		.into(),
		source: "fn test() {}\n".into(),
	};
	let key = random();
	let contract = person.create_contract(id, &first, &key).await?;
	let cid = &contract.id;
	assert_eq!(contract.name, "Check code");
	assert_eq!(contract.newest_version, 1);
	assert_eq!(person.create_contract(id, &first, &key).await?, contract);
	let error = person.create_contract(id, &other, &key).await.unwrap_err();
	assert_eq!(error.code(), Some(ErrorCode::IdempotencyConflict));
	let key = random();
	let next = person.publish_contract_version(id, cid, &other, &key).await?;
	assert_eq!(next.state, VersionState::Submitted);
	assert_eq!(next.number, 2);
	assert!(!next.proven && next.source.is_none() && next.build.is_none());
	assert_eq!(person.publish_contract_version(id, cid, &other, &key).await?, next);
	let error = person.publish_contract_version(id, cid, &first, &key).await.unwrap_err();
	assert_eq!(error.code(), Some(ErrorCode::IdempotencyConflict));
	let newest = person.get_contract(id, cid).await?;
	assert_eq!(newest.newest_version, 2);
	let versions = person.list_contract_versions(id, cid, &PageQuery::default()).await?.items;
	assert_eq!(versions.len(), 2);
	assert!(versions.iter().all(|v| v.source.is_none()));
	let mut read = person.get_contract_version(id, cid, 2).await?;
	assert_eq!(read.hash, "fa54d06fa733aa8ad697895ec37f79511874fc2a7b22addf1b4022af8673c3de");
	let source = read.source.take().unwrap();
	assert_eq!(CreateContract::Source { outline: source.outline, source: source.rust }, other);
	assert_eq!(read, next);
	let second = person.create_contract(id, &files("Test code", "other"), &random()).await?;
	person.create_contract(id, &files("Unrelated", "text"), &random()).await?;
	let mut query =
		ContractQuery { state: Some(Lifecycle::Active), q: Some("CODE".into()), limit: Some(1), cursor: None };
	let page = person.list_contracts(id, &query).await?;
	assert_eq!(page.items, [newest]);
	query.cursor = Some(page.next_cursor.ok_or("missing cursor")?);
	assert_eq!(person.list_contracts(id, &query).await?.items, [second]);
	query.state = Some(Lifecycle::Archived);
	query.cursor = None;
	assert!(person.list_contracts(id, &query).await?.items.is_empty());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_need_a_person_and_both_replicas_agree_on_the_result() -> Outcome {
	use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
	use guild_client::{
		RequestToConfirm,
		contract::{
			common::Assignee,
			contracts::ApproveContract,
			event::EventBody,
			org::{PutMember, Role, UpdateWorkspace},
		},
	};
	let guild = Guild::with(2, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 2, 1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let bob = person.put_member(id, "bob", &PutMember::new("Member", Role::Member)).await?;
	let outline = json!({
		"name":"Review", "needs":[], "limits":{"steps":1,"at_once":1,"days":1},
		"roles":[
			{"name":"writer","about":"Make a change","person":false},
			{"name":"review_id","about":"Review","never":["writer"],"apart":"owners"},
			{"name":"decider","about":"Decide","person":true}
		],
		"steps":[], "states":[], "commands":["lint"]
	});
	let files_to_build = CreateContract::Source { outline: outline.to_string(), source: "fn lint() {}".into() };
	let contract = person.create_contract(id, &files_to_build, &random()).await?;
	let cid = &contract.id;
	let mut wanted = ApproveContract {
		hash: person.get_contract_version(id, cid, 1).await?.hash,
		roles: Default::default(),
		checks: Default::default(),
	};
	let invalid = person.approve_contract(id, cid, 1, &wanted).await.unwrap_err();
	assert_eq!(invalid.code(), Some(ErrorCode::InvalidState));
	// The server has no builder. Supply a build in the test database for both replicas.
	let key = format!("{id}/{cid}/0000000001");
	guild
		.edit("contract_versions", &key, |doc| {
			let version = &mut doc["version"];
			version["state"] = json!("built");
			version["build"] = json!({
				"source_sha256":version["hash"],"module_sha256":"cd".repeat(32),
				"compiler":"1","verus":"1","library":"1","built_by":{"type":"system"},"built_at":version["published_at"]
			});
		})
		.await?;
	let (one, two) = (&office.agents[0].id, &office.agents[1].id);
	let check = async |request: &ApproveContract, field: &str| {
		let result = person.approve_contract(id, cid, 1, request).await;
		let Err(guild_client::Error::Refused(error)) = result else { panic!("{result:?}") };
		assert_eq!(error.problem.errors[0].field, field);
	};
	let mut wrong = wanted.clone();
	wrong.hash = "aa".repeat(32);
	check(&wrong, "/hash").await;
	check(&wanted, "/roles/writer").await;
	wanted.roles.insert("writer".into(), Assignee::Agent(one.clone()));
	wanted.roles.insert("review_id".into(), Assignee::Agent(two.clone()));
	wanted.roles.insert("decider".into(), Assignee::Agent(one.clone()));
	check(&wanted, "/roles/decider").await;
	wanted.roles.insert("decider".into(), Assignee::Member(bob.id.clone()));
	check(&wanted, "/roles/review_id").await;
	wanted.roles.insert("review_id".into(), Assignee::Agent(one.clone()));
	check(&wanted, "/roles/review_id").await;
	let team = json!({"name":"Checks","leader":{"type":"agent","id":two},"routing":"open"});
	let team = person.create_department(id, &serde_json::from_value(team)?, &random()).await?;
	let missing = Assignee::Department { id: team.id, role: Some("missing".into()) };
	wanted.roles.insert("review_id".into(), missing);
	check(&wanted, "/roles/review_id").await;
	wanted.roles.insert("review_id".into(), Assignee::Member(bob.id));
	check(&wanted, "/checks/lint").await;
	wanted.checks.insert("lint".into(), two.clone());
	let mut extra = serde_json::to_value(&wanted)?;
	extra["roles"]["writer"]["extra"] = json!(null);
	let url = format!("{}/v1/workspaces/{id}/contracts/{cid}/versions/1/approval", guild.url);
	let reply = reqwest::Client::new()
		.put(url)
		.bearer_auth("dev-person-alice")
		.header("content-type", "application/json")
		.body(extra.to_string())
		.send()
		.await?;
	assert_eq!(reply.status(), 400);
	let problem: guild_client::contract::error::Problem = serde_json::from_slice(&reply.bytes().await?)?;
	assert_eq!(problem.errors[0].field, "/roles/writer/extra");
	let update =
		UpdateWorkspace { coordinator: Some(Some(one.clone())), coordinator_reads_all: true, ..Default::default() };
	let setup = RequestToConfirm::update_workspace(id, office.workspace.revision, &update);
	let entry = serde_json::to_vec(&setup.confirmed(random()))?;
	let page = client(&guild.url, &format!("dev-request-{}.alice", BASE64_URL_SAFE_NO_PAD.encode(entry)));
	for (caller, code) in [
		(office.worker(0), ErrorCode::PersonRequired),
		(client(&guild.url, "dev-person-bob"), ErrorCode::Forbidden),
		(page, ErrorCode::PersonRequired),
	] {
		assert_eq!(caller.approve_contract(id, cid, 1, &wanted).await.unwrap_err().code(), Some(code));
		assert_eq!(caller.revoke_contract_approval(id, cid, 1).await.unwrap_err().code(), Some(code));
	}
	let approved = person.approve_contract(id, cid, 1, &wanted).await?;
	assert!(approved.source.is_none());
	assert_eq!(approved.approval.as_ref().unwrap().hash, wanted.hash);
	assert_eq!(person.approve_contract(id, cid, 1, &wanted).await?, approved);
	let next = person.publish_contract_version(id, cid, &files("New", "next"), &random()).await?;
	assert_eq!(next.number, 2);
	person.revoke_contract_approval(id, cid, 2).await?;
	let listed = person.list_contract_versions(id, cid, &PageQuery::default()).await?;
	assert_eq!(listed.items, [approved.clone(), next]);
	person.revoke_contract_approval(id, cid, 1).await?;
	person.revoke_contract_approval(id, cid, 1).await?;
	assert!(person.get_contract_version(id, cid, 1).await?.approval.is_none());
	let audit = person.list_audit(id, &PageQuery::default()).await?.items;
	for operation in ["approveContract", "revokeContractApproval"] {
		let record =
			audit.iter().find(|r| r.operation == operation && !r.fields.is_empty()).ok_or("no audit record")?;
		assert_eq!(record.target, cid.as_str());
	}
	let events = person.list_events(id, &Default::default()).await?;
	let changes: Vec<_> = events
		.items
		.iter()
		.filter_map(|e| match &e.body {
			EventBody::ContractChanged(c) => {
				assert_eq!(e.subject, cid.as_str());
				Some((c.change.revision.0, c.newest_version, c.approved_version))
			}
			_ => None,
		})
		.collect();
	assert_eq!(changes, [(1, 1, None), (2, 1, Some(1)), (3, 2, Some(1)), (4, 2, None)]);
	let hidden = office.worker(0).list_events(id, &Default::default()).await?;
	assert_eq!(events.through, hidden.through);
	assert!(!hidden.items.iter().any(|e| matches!(e.body, EventBody::ContractChanged(_))));
	let a = client(&guild.replicas[0].url, "dev-person-alice");
	let b = client(&guild.replicas[1].url, "dev-person-alice");
	let (yes, ()) = tokio::try_join!(a.approve_contract(id, cid, 1, &wanted), b.revoke_contract_approval(id, cid, 1))?;
	let stored = a.get_contract(id, cid).await?;
	let version = b.get_contract_version(id, cid, 1).await?;
	if stored.approved_version == Some(1) {
		assert_eq!(version.approval, yes.approval);
		assert_eq!(stored.revision.0, 5);
	} else {
		assert!(stored.approved_version.is_none() && version.approval.is_none());
		assert_eq!(stored.revision.0, 6);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_authors_can_publish_and_the_indexes_can_be_rebuilt_without_plain_text() -> Outcome {
	use guild_client::contract::{
		org::{PutMember, Role},
		runtime::{PutConnection, Scope},
	};
	use mongodb::bson::{Document, doc};

	let mut guild =
		Guild::with(1, vec![("GUILD_CONTRACTS", "true".into()), ("GUILD_SEAL_TEXT", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let (id, owner, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let name = "Unlisted phrase";
	let source = files(name, "fn verify() {}");
	owner.put_member(id, "reader", &PutMember::new("Reader", Role::Viewer)).await?;
	let reader = client(&guild.url, "dev-person-reader");
	for who in [&reader, &worker] {
		assert_eq!(who.create_contract(id, &source, &random()).await.unwrap_err().code(), Some(ErrorCode::Forbidden));
	}
	let scopes = PutConnection::new(vec![Scope::WorkPerform, Scope::AgentsManage, Scope::WorkCreate]);
	owner.put_connection(id, &office.runtime_id, &scopes).await?;
	let contract = worker.create_contract(id, &source, &random()).await?;
	let cid = &contract.id;
	assert_eq!(reader.get_contract(id, cid).await?, contract);
	assert_eq!(worker.get_contract_version(id, cid, 1).await.unwrap_err().code(), Some(ErrorCode::Forbidden));
	let key = random();
	worker.publish_contract_version(id, cid, &source, &key).await?;
	let scopes = PutConnection::new(vec![Scope::WorkPerform, Scope::AgentsManage]);
	owner.put_connection(id, &office.runtime_id, &scopes).await?;
	for who in [&reader, &worker] {
		let denied = who.publish_contract_version(id, cid, &source, &key).await.unwrap_err();
		assert_eq!(denied.code(), Some(ErrorCode::Forbidden));
	}
	let data = guild.data().await?;
	for (kind, field) in [("contracts", "i.state"), ("contract_versions", "i.contract")] {
		let table = data.collection::<Document>(kind);
		let row = table.find_one(doc! {}).await?.ok_or("missing record")?;
		assert!(row.contains_key("s") && !row.contains_key("b"));
		assert!(!row.get_document("i")?.to_string().contains(name));
		table.update_many(doc! {}, doc! { "$unset": { field: "", "i.v": "" } }).await?;
	}
	guild.add().await?;
	let query = ContractQuery { state: Some(Lifecycle::Active), q: Some("phrase".into()), ..Default::default() };
	until("both contract indexes return", 10, async || {
		let matches = reader.list_contracts(id, &query).await?.items;
		let versions = reader.list_contract_versions(id, cid, &PageQuery::default()).await?.items;
		Ok((matches.len() == 1 && versions.len() == 2).then_some(()))
	})
	.await?;
	guild.clean().await
}
