mod support;

use guild_client::contract::{
	common::{Assignee, PageQuery},
	contracts::{ApproveContract, ContractQuery, CreateContract, VersionState},
	error::ErrorCode,
	ids::ContractId,
	org::{Lifecycle, PutMember, Role},
	runtime::{Delivery, RuntimeVisibility, UpdateRuntime},
};
use serde_json::{Value, json};
use support::*;

fn files(name: &str, rust: &str) -> CreateContract {
	let outline = json!({
		"name":name, "needs":[], "roles":[], "limits":{"steps":1,"at_once":1,"days":1},
		"steps":[], "states":[], "commands":[]
	});
	CreateContract::Source { outline: outline.to_string(), source: rust.into() }
}

async fn phase_submission(states: Value, valid: bool) -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 0, 1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let CreateContract::Source { outline, source } = files("Example", "fn test() {}") else { unreachable!() };
	let mut outline: Value = serde_json::from_str(&outline)?;
	outline["states"] = states;
	for (i, state) in outline["states"].as_array_mut().unwrap().iter_mut().enumerate() {
		state["number"] = json!(i + 1);
		state["steps"] = json!([]);
		state["next"] = json!([]);
	}
	let text = serde_json::to_string_pretty(&outline)?;
	let request = CreateContract::Source { outline: text.clone(), source };
	let result = person.create_contract(id, &request, &random()).await;
	if valid {
		let version = person.get_contract_version(id, &result?.id, 1).await?;
		assert_eq!(version.source.unwrap().outline, text);
		assert_eq!(serde_json::to_value(version.outline.states)?, outline["states"]);
	} else {
		let Err(guild_client::Error::Refused(error)) = result else { panic!("expected an outline refusal") };
		assert_eq!(error.problem.code, ErrorCode::InvalidRequest);
		assert_eq!(error.problem.errors[0].field, "/outline");
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn null_phase_is_not_an_omitted_phase() -> Outcome {
	phase_submission(json!([{"name":"Building","phase":null}]), false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_phase_is_refused() -> Outcome {
	phase_submission(json!([{"name":"Writing","phase":""}]), false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn blank_phase_is_refused() -> Outcome {
	phase_submission(json!([{"name":"Writing","phase":" \u{2003}"}]), false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_phase_is_refused() -> Outcome {
	phase_submission(json!([{"name":"Writing","phase":"Drafting"}]), false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_states_cannot_use_the_same_phase() -> Outcome {
	phase_submission(json!([{"name":"Writing","phase":"Building"},{"name":"Editing","phase":"Building"}]), false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_state_name_can_claim_a_phase() -> Outcome {
	phase_submission(json!([{"name":"Building"},{"name":"Writing","phase":"Building"}]), false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phase_does_not_replace_a_blank_state_name() -> Outcome {
	phase_submission(json!([{"name":" \u{2003}","phase":"Building"}]), false).await?;
	phase_submission(json!([{"name":"\u{200b}","phase":"Building"}]), false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_needs_a_visible_name() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 0, 1).await?;
	let CreateContract::Source { outline, source } = files("Example", "fn test() {}") else { unreachable!() };
	let mut outline: Value = serde_json::from_str(&outline)?;
	outline["roles"] = json!([{"name":"writer","about":"Writes"}]);
	for (name, visible) in [("Write", true), ("\u{200b}", false), ("Write\nthe text", false)] {
		outline["steps"] = json!([{"number":1,"kind":"work","name":name,"role":"writer"}]);
		let request = CreateContract::Source { outline: outline.to_string(), source: source.clone() };
		let result = office.person.create_contract(&office.workspace.id, &request, &random()).await;
		if visible {
			result?;
			continue;
		}
		let Err(guild_client::Error::Refused(error)) = result else { panic!("expected an outline refusal") };
		assert_eq!(error.problem.errors[0].field, "/outline");
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_state_name_is_one_line() -> Outcome {
	phase_submission(json!([{"name":"Writing\nDone","phase":"Building"}]), false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn outlines_with_and_without_phase_are_preserved() -> Outcome {
	phase_submission(
		json!([
			{"name":"Writing","phase":"Building"}, {"name":"Testing","phase":"Confirming"},
			{"name":"Considering","phase":"Weighing"}
		]),
		true,
	)
	.await?;
	phase_submission(json!([{"name":"Building"},{"name":"Editing"}]), true).await
}

#[tokio::test(flavor = "multi_thread")]
async fn submitted_files_replay_and_only_the_version_read_returns_source() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	assert!(
		person
			.list_built_in_contracts()
			.await?
			.items
			.iter()
			.all(|c| c.version.source.is_none() && c.version.state == VersionState::Built)
	);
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
	let start = serde_json::from_value(json!({"needs":{}}))?;
	let Err(guild_client::Error::Refused(refusal)) = person.start_contract(id, cid, &start, &random()).await else {
		panic!("submitted source ran")
	};
	assert!(refusal.problem.detail.contains("does not run submitted source"));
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
		contract::{event::EventBody, org::UpdateWorkspace},
	};
	let guild = Guild::with(2, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 2, 1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let bob = person.put_member(id, "bob", &PutMember::new("Member", Role::Member)).await?;
	let outline = json!({
		"name":"Review", "needs":[], "limits":{"steps":1,"at_once":1,"days":1},
		"roles":[
			{"name":"writer","about":"Make a change","person":false,"never":["review_id"]},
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
	guild.build_contract(id, cid).await?;
	let (one, two) = (&office.agents[0].id, &office.agents[1].id);
	let check = async |request: &ApproveContract, field: &str| {
		let result = person.approve_contract(id, cid, 1, request).await;
		let Err(guild_client::Error::Refused(error)) = result else { panic!("{result:?}") };
		assert_eq!(error.problem.errors[0].field, field);
		error.problem.code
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
	assert_eq!(check(&wanted, "/roles/review_id").await, ErrorCode::NotIndependent);
	wanted.roles.insert("review_id".into(), Assignee::Agent(one.clone()));
	assert_eq!(check(&wanted, "/roles/writer").await, ErrorCode::NotIndependent);
	let team = json!({"name":"Checks","leader":{"type":"agent","id":two},"routing":"open"});
	let team = person.create_department(id, &serde_json::from_value(team)?, &random()).await?;
	let missing = Assignee::Department { id: team.id, role: Some("missing".into()) };
	wanted.roles.insert("review_id".into(), missing);
	check(&wanted, "/roles/review_id").await;
	wanted.roles.insert("review_id".into(), Assignee::Member(bob.id));
	check(&wanted, "/checks/lint").await;
	wanted.checks.insert("lint".into(), two.clone());
	let mut unknown = wanted.clone();
	unknown.roles.insert("other".into(), Assignee::Agent(one.clone()));
	check(&unknown, "/roles/other").await;
	unknown = wanted.clone();
	unknown.checks.insert("other".into(), two.clone());
	check(&unknown, "/checks/other").await;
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
	use guild_client::contract::runtime::{PutConnection, Scope};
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
	let runtime = office.runtime.as_runtime(&office.runtime_id);
	assert_eq!(runtime.create_contract(id, &source, &random()).await.unwrap_err().code(), Some(ErrorCode::Forbidden));
	let contract = worker.create_contract(id, &source, &random()).await?;
	let cid = &contract.id;
	assert_eq!(reader.get_contract(id, cid).await?, contract);
	assert_eq!(worker.get_contract_version(id, cid, 1).await.unwrap_err().code(), Some(ErrorCode::Forbidden));
	let denied = runtime.publish_contract_version(id, cid, &source, &random()).await.unwrap_err();
	assert_eq!(denied.code(), Some(ErrorCode::Forbidden));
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

#[tokio::test(flavor = "multi_thread")]
async fn file_limits_and_hash_count_original_utf8_bytes() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 0, 1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let CreateContract::Source { outline, .. } = files("Test", "") else { unreachable!() };
	let outline = format!("{outline:<32768}");
	let mut source = "// 字\r\n".to_owned();
	source.push_str(&" ".repeat(65536 - source.len()));
	let pair = CreateContract::Source { outline: outline.clone(), source: source.clone() };
	let contract = person.create_contract(id, &pair, &random()).await?;
	let read = person.get_contract_version(id, &contract.id, 1).await?;
	assert_eq!(read.hash, "0c5ce4ff5aa5872932018a1bcdaacdfbf9e48826123f0346e7bfe65c5416acde");
	for (outline, source) in
		[(outline.clone(), format!("{source} ")), (format!("{outline} "), "x".into()), (outline, "x".repeat(98305))]
	{
		let pair = CreateContract::Source { outline, source };
		let error = person.publish_contract_version(id, &contract.id, &pair, &random()).await.unwrap_err();
		assert_eq!(error.status(), Some(reqwest::StatusCode::PAYLOAD_TOO_LARGE));
		assert_eq!(error.code(), Some(ErrorCode::PayloadTooLarge));
	}
	guild.clean().await
}

async fn independent_roles() -> Outcome<(Guild, Office, ContractId, ApproveContract)> {
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 2, 1).await?;
	let id = &office.workspace.id;
	let runtime = office.person.get_runtime(&office.runtime_id).await?;
	let public = UpdateRuntime { visibility: Some(RuntimeVisibility::Public), ..Default::default() };
	office.person.update_runtime(&runtime.id, runtime.revision, &public, &random()).await?;
	let outline = json!({
		"name":"Review", "needs":[], "limits":{"steps":1,"at_once":1,"days":1},
		"roles":[{"name":"writer","about":"Write"},{"name":"review","about":"Review","never":["writer"],"apart":"owners"}],
		"steps":[], "states":[], "commands":[]
	});
	let source = CreateContract::Source { outline: outline.to_string(), source: "fn check() {}".into() };
	let cid = office.person.create_contract(id, &source, &random()).await?.id;
	guild.build_contract(id, &cid).await?;
	let wanted = ApproveContract {
		hash: office.person.get_contract_version(id, &cid, 1).await?.hash,
		roles: [
			("writer".into(), Assignee::Agent(office.agents[0].id.clone())),
			("review".into(), Assignee::Agent(office.agents[1].id.clone())),
		]
		.into(),
		checks: Default::default(),
	};
	Ok((guild, office, cid, wanted))
}

#[tokio::test(flavor = "multi_thread")]
async fn repeat_approval_checks_the_current_owners() -> Outcome {
	let (guild, office, cid, wanted) = independent_roles().await?;
	let (id, person) = (&office.workspace.id, &office.person);
	person.put_member(id, "bob", &PutMember::new("Member", Role::Member)).await?;
	let change_owner = async |name: &str| {
		let change = json!({"name":"Review","owner":{"type":"person","id":name},"access":"workspace"});
		let agent = office.runtime.put_agent(id, &office.runtime_id, "w1", &serde_json::from_value(change)?).await?;
		assert_eq!(agent.id, office.agents[1].id);
		Outcome::Ok(())
	};
	change_owner("bob").await?;
	person.approve_contract(id, &cid, 1, &wanted).await?;
	change_owner("alice").await?;
	let result = person.approve_contract(id, &cid, 1, &wanted).await;
	assert_eq!(result.err().and_then(|e| e.code()), Some(ErrorCode::NotIndependent));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_of_a_personal_workspace_has_the_same_owner() -> Outcome {
	let (guild, office, cid, mut wanted) = independent_roles().await?;
	let id = &office.workspace.id;
	let change = json!({"name":"Review","owner":{"type":"workspace"}});
	office.runtime.put_agent(id, &office.runtime_id, "w1", &serde_json::from_value(change)?).await?;
	for writer in
		[Assignee::Member(office.workspace.escalation_contact.clone()), Assignee::Agent(office.agents[0].id.clone())]
	{
		wanted.roles.insert("writer".into(), writer);
		let result = office.person.approve_contract(id, &cid, 1, &wanted).await;
		assert_eq!(result.err().and_then(|e| e.code()), Some(ErrorCode::NotIndependent));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_refuses_an_unknown_independence_rule() -> Outcome {
	let (guild, office, cid, wanted) = independent_roles().await?;
	let id = &office.workspace.id;
	guild
		.edit("contract_versions", &format!("{id}/{cid}/0000000001"), |doc| {
			doc["version"]["outline"]["roles"][1]["apart"] = json!("new_rule");
		})
		.await?;
	let result = office.person.approve_contract(id, &cid, 1, &wanted).await;
	let Err(guild_client::Error::Refused(error)) = result else { panic!("expected a refusal") };
	assert_eq!(error.problem.errors[0].field, "/roles/review");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run a closed-builder service and set GUILD_TEST_BUILDER_{URL,CA,CERT,KEY}"]
async fn closed_builder_can_build_an_authored_workflow() -> Outcome {
	let mut guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let o = Office::open_as(callers, Delivery::Stream, 0, 1).await?;
	guild.settings.push(("GUILD_CONTRACT_BUILDS", "true".into()));
	for name in ["GUILD_BUILDER_URL", "GUILD_BUILDER_CA", "GUILD_BUILDER_CERT", "GUILD_BUILDER_KEY"] {
		guild.settings.push((name, std::env::var(name.replace("GUILD_", "GUILD_TEST_"))?));
	}
	guild.add().await?;
	let id = &o.workspace.id;
	let request = CreateContract::Source {
		outline: include_str!("../../../contracts/builder/tests/small/outline.json").into(),
		source: include_str!("../../../contracts/builder/tests/small/contract.rs").into(),
	};
	let cid = o.person.create_contract(id, &request, &random()).await?.id;
	let version = until("closed builder result", 140, async || {
		let v = o.person.get_contract_version(id, &cid, 1).await?;
		Ok((v.state != VersionState::Submitted || !v.problems.is_empty()).then_some(v))
	})
	.await?;
	assert_eq!(version.state, VersionState::Built);
	assert!(!version.promises.is_empty() && !version.examples.is_empty());
	let reader = o.person.put_member(id, "bob", &PutMember::new("Reviewer", Role::Member)).await?;
	let roles = [
		("writer".into(), Assignee::Member(o.workspace.escalation_contact.clone())),
		("reader".into(), Assignee::Member(reader.id)),
	]
	.into();
	let approval = ApproveContract { hash: version.hash, roles, checks: Default::default() };
	o.person.approve_contract(id, &cid, 1, &approval).await?;
	let start = serde_json::from_value(json!({"needs":{"draft":"A short note"}}))?;
	let root = o.person.start_contract(id, &cid, &start, &random()).await?;
	assert!(o.person.verify_contract_run(id, &root.id).await?.ok);
	guild.clean().await
}
