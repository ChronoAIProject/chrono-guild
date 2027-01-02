//! Every operation of the contract, called with what belongs to another workspace and with every kind of
//! credential. A new operation is part of these tests as soon as it is in the contract.

mod support;

use std::collections::{BTreeMap, BTreeSet};

use guild_client::contract::{
	common::PageQuery,
	confirmation::body_digest,
	error::ErrorCode,
	inbox::AuditOutcome,
	operation::{Access, Method, OPERATIONS, Operation, Output, Repeat},
};
use guild_service::http::UNAVAILABLE;
use reqwest::StatusCode;
use serde_json::{Value, json};
use support::{nyxid::NyxId, *};

/// In every text of the first workspace.
const WORD: &str = "zanzibar";

type Ids = BTreeMap<&'static str, String>;

/// A body for each operation that needs one. `{name}` stands for an id.
fn body(operation: &str) -> Option<Value> {
	let task = json!({ "title": WORD, "goal": WORD });
	Some(match operation {
		"createContract" | "publishContractVersion" => json!({
			"outline":json!({
				"name":WORD,"needs":[],"roles":[],"limits":{"steps":1,"at_once":1,"days":1},
				"steps":[],"states":[],"commands":[]
			}).to_string(),
			"source":WORD,
		}),
		"approveContract" => json!({"hash":"ab".repeat(32),"roles":{},"checks":{}}),
		"startContract" => json!({"needs":{}}),
		"moveContractRun" => json!({"to_version":2}),
		"updateInboxEntry" => json!({ "state": "read" }),
		"createWorkspace" => json!({
			"owner": { "type": "person", "id": "mallory" }, "name": "Mine", "key_prefix": "MINE",
		}),
		"updateWorkspace" => json!({ "name": "Taken" }),
		"reportSpend" => json!({ "on": { "type": "run", "id": "{run_id}" }, "payer": "alice", "spend_micros": 1 }),
		"putMember" => json!({ "display_name": "Mallory", "role": "owner" }),
		"createInvitation" => json!({ "role": "member" }),
		"previewInvitation" | "acceptInvitation" => json!({ "token": "x".repeat(43) }),
		"createDepartment" => json!({
			"name": "Taken", "routing": "open", "leader": { "type": "agent", "id": "{agent_id}" },
		}),
		"updateDepartment" => json!({ "leader": { "type": "agent", "id": "{agent_id}" } }),
		"createProject" => json!({ "name": "Taken", "lead": { "type": "member", "id": "{member_id}" } }),
		"updateProject" => json!({ "lead": { "type": "member", "id": "{member_id}" } }),
		"createRuntime" => json!({ "name": "Taken", "delivery": { "type": "stream" } }),
		"clearIdentity" => json!({ "type": "everything" }),
		"findPersonRecords" => json!({ "subject": "alice" }),
		"createErasure" => json!({ "workspace_id": "{workspace_id}", "member": "alice" }),
		"updateRuntime" => json!({ "name": "Taken" }),
		"rotateRuntimeSecret"
		| "rotateTriggerSecret"
		| "claimWorkItem"
		| "heartbeatRun"
		| "releaseRun"
		| "resumeWorkItem" => json!({}),
		"putConnection" => json!({ "scopes": ["workspace_read"] }),
		"seekConnection" => json!({ "acknowledged": "0000000000000000000" }),
		"updateAgent" => json!({ "enabled": false }),
		"createAgent" => json!({
			"agent": { "name": "Taken", "owner": { "type": "person", "id": "{subject}" } }, "key_id": "key-of-nobody",
		}),
		"putAgent" => json!({ "name": "Taken", "owner": { "type": "person", "id": "{subject}" } }),
		"moveAgent" => json!({ "runtime_id": "{runtime_id}", "external_id": "taken" }),
		"createWorkItem" => json!({
			"title": "Mine", "goal": "Mine", "department_id": "{department_id}", "project_id": "{project_id}",
			"assignee": { "type": "agent", "id": "{agent_id}" },
		}),
		"updateWorkItem" => json!({ "title": "Taken", "project_id": "{project_id}" }),
		"assignWorkItem" => json!({ "assignee": { "type": "agent", "id": "{agent_id}" } }),
		"declineWorkItem" => json!({ "reason": "No" }),
		"closeWorkItem" => json!({ "outcome": "canceled" }),
		"submitRun" => json!({ "result": { "summary": "Taken" } }),
		"pauseRun" => json!({ "until": { "type": "children" } }),
		"handOffRun" => json!({ "to": { "type": "agent", "id": "{agent_id}" }, "note": "Taken" }),
		"failRun" => json!({ "failure": { "code": "taken", "message": "Taken" }, "retryable": false }),
		"appendRunLog" => json!({ "entries": [
			{ "number": 1, "at": "2026-01-01T00:00:00Z", "kind": "message", "text": "Taken" },
		] }),
		"sendGuidance" => json!({ "text": "Taken" }),
		"createAsk" => json!({ "to": { "type": "agent", "id": "{agent_id}" }, "text": "Taken" }),
		"askCoordinator" | "createComment" => json!({ "text": "Taken" }),
		"answerAsk" => json!({ "answer": { "kind": "question", "text": "Taken" } }),
		"passAsk" => json!({ "reason": "other" }),
		"createArtifact" => json!({ "name": "Taken", "uri": "https://example.com/taken" }),
		"createTrigger" => json!({ "name": "Taken", "source": { "type": "webhook" }, "template": task }),
		"updateTrigger" => json!({ "enabled": false }),
		"stopWorkspace" => json!({ "reason": WORD }),
		_ => return None,
	})
}

fn fill(text: &str, ids: &Ids) -> String {
	ids.iter().fold(text.replace("{number}", "1"), |text, (name, id)| text.replace(&format!("{{{name}}}"), id))
}

struct Caller {
	name: &'static str,
	token: String,
	acting_as: Option<String>,
}

impl Caller {
	fn new(name: &'static str, token: &str, acting_as: Option<&str>) -> Self {
		Self { name, token: token.into(), acting_as: acting_as.map(Into::into) }
	}
}

fn method(operation: &Operation) -> reqwest::Method {
	match operation.method {
		Method::Get => reqwest::Method::GET,
		Method::Post => reqwest::Method::POST,
		Method::Put => reqwest::Method::PUT,
		Method::Patch => reqwest::Method::PATCH,
		Method::Delete => reqwest::Method::DELETE,
	}
}

/// The status and the text of the answer. A stream gives its status alone, because it does not end.
async fn call(
	url: &str,
	caller: &Caller,
	operation: &Operation,
	ids: &Ids,
	query: &str,
) -> Outcome<(StatusCode, String)> {
	let http = reqwest::Client::new();
	let mut request = http.request(method(operation), format!("{url}{}{query}", fill(operation.path, ids)));
	request = request.header("authorization", format!("Bearer {}", caller.token));
	if let Some(id) = &caller.acting_as {
		request = request.header("acting-as", id);
	}
	if matches!(operation.repeat, Repeat::Key | Repeat::KeyAndRevision) {
		request = request.header("idempotency-key", random());
	}
	request = request.header("if-match", "\"1\"").header("fencing-token", "1");
	if operation.acting_run
		&& let Some(run) = ids.get("own_run_id")
	{
		request = request.header("acting-run", run);
	}
	if let Some(body) = body(operation.id) {
		request = request.header("content-type", "application/json").body(fill(&body.to_string(), ids));
	}
	let answer = request.send().await?;
	let status = answer.status();
	if status.is_success() && matches!(operation.output, Output::Stream(_)) {
		return Ok((status, String::new()));
	}
	Ok((status, answer.text().await?))
}

/// What an answer says when the ids that were asked for and the id of the request are left out.
fn without_ids((status, text): (StatusCode, String), ids: &Ids) -> (StatusCode, Value) {
	let text = ids.values().fold(text, |text, id| text.replace(id, "ID"));
	let mut said: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
	if let Some(said) = said.as_object_mut() {
		said.remove("request_id");
	}
	(status, said)
}

/// The same ids with another end, so nothing has them.
fn missing(ids: &Ids) -> Ids {
	let flip = |id: &String| {
		let end = if id.ends_with('0') { '1' } else { '0' };
		format!("{}{end}", &id[..id.len() - 1])
	};
	ids.iter().map(|(name, id)| (*name, flip(id))).collect()
}

/// A workspace with one of everything. `prefix` tells its people and services from those of another one.
async fn full(guild: &Guild, person: &str, service: &str) -> Outcome<Ids> {
	let (person, service) = (format!("dev-person-{person}"), service.to_owned());
	let mut ids = Ids::new();
	let owner = person.strip_prefix("dev-person-").unwrap().to_owned();
	let http = reqwest::Client::new();
	let post = async |method: reqwest::Method, path: String, acting: Option<(&str, &str)>, body: Value| {
		let token = if acting.is_some() { format!("dev-service-{service}") } else { person.clone() };
		let mut request = http.request(method, format!("{}{path}", guild.url)).bearer_auth(token);
		if let Some((agent, run)) = acting {
			if !agent.is_empty() {
				request = request.header("acting-as", agent);
			}
			if !run.is_empty() {
				request = request.header("acting-run", run).header("fencing-token", "1");
			}
		}
		let request = request.header("idempotency-key", random()).header("if-match", "\"1\"");
		let request = request.header("content-type", "application/json").body(body.to_string());
		let answer: reqwest::Response = request.send().await?;
		let (status, text) = (answer.status(), answer.text().await?);
		if !status.is_success() {
			return Err(format!("{path}: {status} {text}").into());
		}
		Outcome::Ok(serde_json::from_str::<Value>(&text).unwrap_or_default())
	};
	let id = |made: &Value| made["id"].as_str().unwrap().to_owned();
	use reqwest::Method;
	let prefix = random().to_uppercase()[..6].to_owned();
	let wanted =
		json!({ "owner": { "type": "person", "id": owner }, "name": WORD, "key_prefix": format!("T{prefix}") });
	let made = post(Method::POST, "/v1/workspaces".into(), None, wanted).await?;
	let here = format!("/v1/workspaces/{}", id(&made));
	ids.insert("workspace_id", id(&made));
	ids.insert("member_id", made["escalation_contact"].as_str().unwrap().to_owned());
	let contract = post(Method::POST, format!("{here}/contracts"), None, body("createContract").unwrap()).await?;
	ids.insert("contract_id", id(&contract));
	let wanted = json!({ "name": WORD, "principal": service, "delivery": { "type": "stream" } });
	let made = post(Method::POST, "/v1/runtimes".into(), None, wanted).await?;
	let runtime = id(&made["runtime"]);
	let scopes = json!({ "scopes": ["workspace_read", "agents_manage", "work_perform", "work_create"] });
	post(Method::PUT, format!("{here}/runtimes/{runtime}"), None, scopes).await?;
	ids.insert("runtime_id", runtime.clone());
	let agent = json!({ "name": WORD, "owner": { "type": "person", "id": owner }, "max_concurrent_runs": 9 });
	let made = post(Method::PUT, format!("{here}/runtimes/{runtime}/agents/office-one"), Some(("", "")), agent.clone())
		.await?;
	let agent_id = id(&made);
	let second = id(&post(Method::PUT, format!("{here}/runtimes/{runtime}/agents/two"), Some(("", "")), agent).await?);
	ids.insert("agent_id", agent_id.clone());
	ids.insert("participant_id", agent_id.clone());
	post(Method::PUT, format!("{here}/agents/{agent_id}/keys/key-of-{service}"), None, Value::Null).await?;
	let appoint = json!({ "coordinator": second, "coordinator_reads_all": true });
	post(Method::PATCH, here.clone(), None, appoint).await?;
	let project = json!({ "name": WORD });
	ids.insert("project_id", id(&post(Method::POST, format!("{here}/projects"), None, project).await?));
	let own_id = format!("team-of-{service}");
	let leader = json!({ "type": "agent", "id": agent_id });
	let department = json!({ "name": WORD, "external_id": own_id, "routing": "open", "leader": leader });
	ids.insert("department_external_id", own_id);
	ids.insert("department_id", id(&post(Method::POST, format!("{here}/departments"), None, department).await?));
	let task = json!({
		"title": WORD, "goal": WORD, "labels": [WORD], "department_id": ids["department_id"],
		"project_id": ids["project_id"], "assignee": { "type": "agent", "id": agent_id },
	});
	let item = id(&post(Method::POST, format!("{here}/work-items"), None, task.clone()).await?);
	ids.insert("work_item_id", item.clone());
	let mut blocker = task;
	blocker["parent_id"] = item.clone().into();
	ids.insert("blocker_id", id(&post(Method::POST, format!("{here}/work-items"), None, blocker).await?));
	let there = format!("{here}/work-items/{item}");
	let briefing = post(Method::POST, format!("{there}/claim"), Some((&agent_id, "")), json!({})).await?;
	let run = id(&briefing["run"]);
	ids.insert("run_id", run.clone());
	ids.insert("own_run_id", run.clone());
	let holding = Some((&*agent_id, &*run));
	let entries = json!({ "entries": [
		{ "number": 1, "at": "2026-01-01T00:00:00Z", "kind": "message", "text": WORD },
	] });
	post(Method::POST, format!("{here}/runs/{run}/log"), holding, entries).await?;
	let ask = json!({ "to": { "type": "agent", "id": second }, "text": WORD });
	ids.insert("ask_id", id(&post(Method::POST, format!("{there}/asks"), holding, ask).await?));
	let made = post(Method::POST, format!("{there}/comments"), None, json!({ "text": WORD })).await?;
	ids.insert("comment_id", id(&made));
	let file = json!({ "name": WORD, "uri": "https://example.com/zanzibar" });
	post(Method::POST, format!("{there}/artifacts"), holding, file).await?;
	let message = json!({ "text": WORD });
	let made = post(Method::POST, format!("{there}/guidance"), None, message).await?;
	ids.insert("guidance_id", id(&made));
	let news = json!({ "name": WORD, "source": { "type": "webhook" }, "template": { "title": WORD, "goal": WORD } });
	let made = post(Method::POST, format!("{here}/triggers"), None, news).await?;
	ids.insert("trigger_id", id(&made["trigger"]));
	let made = post(Method::POST, format!("{here}/invitations"), None, json!({ "role": "member" })).await?;
	ids.insert("invitation_id", id(&made["invitation"]));
	for (name, value) in
		[("subject", owner), ("external_id", "office-one".into()), ("key_id", format!("key-of-{service}"))]
	{
		ids.insert(name, value);
	}
	Ok(ids)
}

/// The parameters of the path, apart from the workspace, that name something with an id.
fn named(operation: &Operation) -> BTreeSet<&'static str> {
	let names = operation.path.split('/').filter_map(|part| part.strip_prefix('{')?.strip_suffix('}'));
	names.filter(|name| !["workspace_id", "subject", "external_id", "key_id", "number"].contains(name)).collect()
}

fn available() -> impl Iterator<Item = &'static Operation> {
	OPERATIONS.iter().filter(|op| !UNAVAILABLE.contains(&op.id))
}

/// For those who belong to it.
fn in_a_workspace() -> impl Iterator<Item = &'static Operation> {
	let inside = |one: &&Operation| one.path.contains("{workspace_id}") && one.access != Access::Operator;
	available().filter(inside)
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_learns_or_changes_anything_in_another_workspace() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let (theirs, own) = (full(&guild, "alice", "svc").await?, full(&guild, "mallory", "stranger").await?);
	let nowhere = missing(&theirs);
	let kinds = [
		"work_items",
		"agents",
		"members",
		"connections",
		"departments",
		"triggers",
		"contracts",
		"contract_versions",
		"contract_runs",
		"contract_history",
	];
	let before = guild.snapshot(kinds).await?;

	let callers = [
		Caller::new("a person", "dev-person-mallory", None),
		Caller::new("an agent", "dev-service-stranger", Some(&own["agent_id"])),
		Caller::new("a runtime", "dev-service-stranger", Some(&own["runtime_id"])),
		Caller::new("their agent", "dev-service-stranger", Some(&theirs["agent_id"])),
		Caller::new("their runtime", "dev-service-stranger", Some(&theirs["runtime_id"])),
	];
	let mut wrong = vec![];
	let mut checked = 0;
	for operation in in_a_workspace() {
		for caller in &callers {
			// Everything of theirs, against ids that nobody has.
			let (real, none) = (
				call(&guild.url, caller, operation, &theirs, "").await?,
				call(&guild.url, caller, operation, &nowhere, "").await?,
			);
			let tells = real.1.contains(WORD) || real.0.is_success();
			let (real, none) = (without_ids(real, &theirs), without_ids(none, &nowhere));
			if tells || real != none {
				wrong.push(format!("{} by {}: {real:?}, and for nothing {none:?}", operation.id, caller.name));
			}
			checked += 1;
			// Their ids in one's own workspace, in the path and in the body.
			let text = body(operation.id).unwrap_or_default().to_string();
			let refers = theirs.keys().filter(|name| text.contains(&format!("{{{name}}}"))).copied();
			for name in named(operation).into_iter().chain(refers).collect::<BTreeSet<_>>() {
				let with = |from: &Ids| {
					let mut ids = own.clone();
					ids.insert(name, from[name].clone());
					ids
				};
				let (real, none) = (
					call(&guild.url, caller, operation, &with(&theirs), "").await?,
					call(&guild.url, caller, operation, &with(&nowhere), "").await?,
				);
				let shown = real.1.clone();
				let (real, none) = (without_ids(real, &with(&theirs)), without_ids(none, &with(&nowhere)));
				// Taking away what is not there succeeds, and changes nothing.
				let removes =
					["revokeInvitation", "removeBlocker", "removeParticipant", "deleteTrigger"].contains(&operation.id);
				if real != none || (real.0.is_success() && !removes) {
					let place = format!("{} by {} with {name}", operation.id, caller.name);
					wrong.push(format!("{place}: {real:?} {shown}, and for nothing {none:?}"));
				}
				checked += 1;
			}
		}
	}
	assert!(wrong.is_empty(), "{} of {checked}:\n{}", wrong.len(), wrong.join("\n"));
	assert!(checked > 500, "{checked}");
	let after = guild.snapshot(kinds).await?;
	let of_them = |all: &[Vec<Value>]| -> Vec<String> {
		all.iter().flatten().map(Value::to_string).filter(|doc| doc.contains(&theirs["workspace_id"])).collect()
	};
	assert_eq!(of_them(&before), of_them(&after));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_filter_finds_nothing_of_another_workspace() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	// One of the two has the smaller id, whichever of them asks.
	let both = [full(&guild, "alice", "svc").await?, full(&guild, "mallory", "stranger").await?];
	let spec: Value = serde_json::from_str(include_str!("../../../spec/openapi.json"))?;
	let mut checked = BTreeSet::new();
	for (own, theirs, person) in [(&both[0], &both[1], "alice"), (&both[1], &both[0], "mallory")] {
		let nowhere = missing(theirs);
		let service = if person == "alice" { "dev-service-svc" } else { "dev-service-stranger" };
		let callers = [
			Caller::new("a person", &format!("dev-person-{person}"), None),
			Caller::new("a runtime", service, Some(&own["runtime_id"])),
		];
		for operation in in_a_workspace().filter(|operation| operation.query.is_some()) {
			let asked = &spec["paths"][operation.path]["get"]["parameters"];
			let names = asked.as_array().into_iter().flatten().filter(|one| one["in"] == "query");
			for name in names.filter_map(|one| one["name"].as_str()).filter(|name| name.ends_with("id")) {
				let kinds: &[&str] = match name {
					"root_id" | "parent_id" | "work_item_id" => &["work_item_id"],
					"to_id" | "assignee_id" | "involves_id" => &["agent_id", "member_id", "department_id"],
					"id" => &["work_item_id", "agent_id", "department_id"],
					"agent_id" => &["agent_id"],
					"department_id" => &["department_id"],
					"project_id" => &["project_id"],
					"from_comment_id" => &["comment_id"],
					"external_id" => &["department_external_id"],
					other => return Err(format!("{}: say what `{other}` names", operation.id).into()),
				};
				for (kind, caller) in kinds.iter().flat_map(|kind| callers.iter().map(move |caller| (kind, caller))) {
					let by = match *kind {
						_ if name != "id" => "",
						"work_item_id" => "by=root&",
						"agent_id" => "by=agent&",
						_ => "by=department&",
					};
					let query = |ids: &Ids| format!("?{by}{name}={}", ids[kind]);
					let found = |answer| without_ids(answer, theirs);
					let real = found(call(&guild.url, caller, operation, own, &query(theirs)).await?);
					let none = call(&guild.url, caller, operation, own, &query(&nowhere)).await?;
					let none = without_ids(none, &nowhere);
					let place = format!("{}?{name} with {kind} by {}", operation.id, caller.name);
					assert_eq!(real, none, "{place}");
					checked.insert(format!("{}?{name}", operation.id));
				}
			}
		}
	}
	assert!(checked.contains("listEvents?agent_id") && checked.len() > 10, "{checked:?}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_workspace_takes_only_what_the_contract_says() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let ids = full(&guild, "alice", "svc").await?;
	let root = client(&guild.url, "dev-person-root");
	let workspace = ids["workspace_id"].clone().try_into()?;
	let because = serde_json::from_value(json!({ "reason": "Too much" }))?;
	root.stop_workspace(&workspace, &because).await?;
	let callers = [
		Caller::new("a person", "dev-person-alice", None),
		Caller::new("an agent", "dev-service-svc", Some(&ids["agent_id"])),
		Caller::new("a runtime", "dev-service-svc", Some(&ids["runtime_id"])),
	];
	let stranger = Caller::new("a stranger", "dev-person-mallory", None);
	let told = |answer: &(StatusCode, String)| {
		let said: Value = serde_json::from_str(&answer.1).unwrap_or_default();
		(answer.0, &said["code"], &said["conflict"])
			== (StatusCode::CONFLICT, &json!("invalid_state"), &json!({ "stopped": true }))
	};
	let kinds = [
		"work_items",
		"agents",
		"members",
		"connections",
		"departments",
		"asks",
		"runs",
		"triggers",
		"contracts",
		"contract_versions",
		"contract_runs",
		"contract_history",
	];
	let before = until("the queue is held", 20, async || {
		let now = guild.snapshot(kinds).await?;
		let queued = |doc: &&Value| doc["item"]["status"] == "queued";
		let held = now[0].iter().filter(queued).all(|doc| doc["item"]["holds"] == json!(["stopped"]));
		Ok(held.then_some(now))
	})
	.await?;
	let (passes, held): (Vec<_>, Vec<_>) = in_a_workspace().partition(|operation| operation.works_while_stopped());
	let mut silent = BTreeMap::new();
	for operation in &held {
		let mut answers = vec![];
		for caller in &callers {
			let answer = call(&guild.url, caller, operation, &ids, "").await?;
			assert!(!answer.0.is_success(), "{} by {}: {answer:?}", operation.id, caller.name);
			answers.push(answer);
		}
		if !answers.iter().any(told) {
			silent.insert(operation.id, answers);
		}
		let answer = call(&guild.url, &stranger, operation, &ids, "").await?;
		assert!(!told(&answer), "{} tells a stranger of the stop", operation.id);
	}
	// These look at something else first, which is not good here.
	assert!(silent.keys().eq(&["acceptInvitation", "recoverWorkspace"]), "{silent:#?}");
	assert_eq!(before, guild.snapshot(kinds).await?);
	for operation in &passes {
		for caller in &callers {
			let answer = call(&guild.url, caller, operation, &ids, "").await?;
			assert!(!told(&answer), "{} by {}", operation.id, caller.name);
		}
	}
	assert!(held.len() > 40 && passes.len() > 40, "{} are held and {} pass", held.len(), passes.len());
	guild.clean().await
}

/// What the page on security lists. Removing one from the contract's table must be a decision.
const FOR_PEOPLE: [&str; 34] = [
	"acceptInvitation",
	"approveContract",
	"clearIdentity",
	"createAgent",
	"createDepartment",
	"createErasure",
	"createInvitation",
	"createRuntime",
	"createTrigger",
	"createWorkspace",
	"deleteTrigger",
	"findPersonRecords",
	"getMyWorkspaces",
	"moveAgent",
	"moveContractRun",
	"putAgentKey",
	"putConnection",
	"putMember",
	"recoverWorkspace",
	"removeAgentKey",
	"removeConnection",
	"removeMember",
	"restoreAgent",
	"resumeWorkspace",
	"revokeContractApproval",
	"revokeInvitation",
	"rotateRuntimeSecret",
	"rotateTriggerSecret",
	"stopWorkspace",
	"updateAgent",
	"updateDepartment",
	"updateRuntime",
	"updateTrigger",
	"updateWorkspace",
];

type Headers = Vec<(&'static str, String)>;

fn bearer(token: String) -> Headers {
	vec![("authorization", format!("Bearer {token}"))]
}

fn credentials(nyxid: &NyxId, ids: &Ids) -> Vec<(&'static str, Headers)> {
	let (agent, runtime, key, key_id) = (&ids["agent_id"], &ids["runtime_id"], &ids["key"], &ids["key_id"]);
	let marked = |more: Value| {
		let mut claims = NyxId::claims(Some("board"), "alice");
		claims.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
		nyxid.sign(&claims)
	};
	let asserted = |claims: Value| vec![("x-nyxid-identity-token", nyxid.sign(&claims))];
	let app = |client: &str| {
		let mut claims = NyxId::assertion_claims("alice");
		claims["client_id"] = client.into();
		asserted(claims)
	};
	let acting = |id: &str| [bearer(nyxid.service("robot")), vec![("acting-as", id.to_owned())]].concat();
	vec![
		("the runner", bearer(nyxid.access_for("runner", "alice"))),
		("a delegated token", bearer(marked(json!({ "delegated": true })))),
		("someone who acts for her", bearer(marked(json!({ "act": { "sub": "robot" } })))),
		("an assertion", asserted(NyxId::assertion_claims("alice"))),
		("an assertion that names an app", app("shop")),
		("an assertion that names a listed app", app("board")),
		("an agent key", bearer(key.clone())),
		("an agent key through the proxy", asserted(NyxId::key_claims(key_id, "alice"))),
		("a service account", bearer(nyxid.service("robot"))),
		("an agent", acting(agent)),
		("a runtime", acting(runtime)),
	]
}

async fn ask(guild: &Guild, ids: &Ids, operation: &Operation, headers: &[(&str, String)]) -> Outcome<(u16, Value)> {
	let http = reqwest::Client::new();
	let mut request = http.request(method(operation), format!("{}{}", guild.url, fill(operation.path, ids)));
	for (name, value) in headers {
		request = request.header(*name, value);
	}
	request = request.header("idempotency-key", random()).header("if-match", "\"1\"");
	if let Some(body) = body(operation.id) {
		request = request.header("content-type", "application/json").body(fill(&body.to_string(), ids));
	}
	let answer = request.send().await?;
	let status = answer.status().as_u16();
	let said: Value = serde_json::from_str(&answer.text().await?).unwrap_or_default();
	Outcome::Ok((status, said["code"].clone()))
}

#[tokio::test(flavor = "multi_thread")]
async fn unavailable_operations_return_not_found_to_every_caller() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.settings.push(("GUILD_CONTRACTS", "true".into()));
	guild.add().await?;
	let ids = with_nyxid(&nyxid, &guild).await?;
	let mut callers = credentials(&nyxid, &ids);
	callers.extend([
		("a person", bearer(nyxid.person("alice"))),
		("a stranger", bearer(nyxid.person("mallory"))),
		("no sign-in", vec![]),
	]);
	for name in UNAVAILABLE {
		let operation = OPERATIONS.iter().find(|op| op.id == *name).unwrap();
		for (who, headers) in &callers {
			let answer = ask(&guild, &ids, operation, headers).await?;
			assert_eq!(answer, (404, json!("not_found")), "{name} by {who}");
		}
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn what_needs_a_person_is_refused_to_everything_else() -> Outcome {
	let marked: BTreeSet<_> = OPERATIONS.iter().filter(|operation| operation.person).map(|one| one.id).collect();
	assert_eq!(marked, BTreeSet::from(FOR_PEOPLE));

	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.settings.push(("GUILD_CONTRACTS", "true".into()));
	guild.add().await?;
	let ids = with_nyxid(&nyxid, &guild).await?;
	let credentials = credentials(&nyxid, &ids);
	let mut wrong = vec![];
	for operation in available().filter(|operation| operation.person) {
		for (name, headers) in &credentials {
			let answer = ask(&guild, &ids, operation, headers).await?;
			if answer != (403, json!("person_required")) {
				wrong.push(format!("{} by {name}: {answer:?}", operation.id));
			}
		}
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
	// Her own token counts only while NyxID says so.
	nyxid.silence(true);
	for operation in available().filter(|operation| operation.person) {
		let answer = ask(&guild, &ids, operation, &bearer(nyxid.person("alice"))).await?;
		assert_eq!(answer, (503, json!("identity_unavailable")), "{}", operation.id);
	}
	assert_eq!(guild.all("workspaces").await?[0]["workspace"]["name"], "Hers");
	guild.clean().await
}

/// She confirmed one answer in a chat. Whoever has the token for it can do nothing else with it, not even read.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_for_one_answer_is_refused_everywhere_else() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.settings.push(("GUILD_NYXID_CLIENTS", "board, runner, chat".into()));
	guild.settings.push(("GUILD_NYXID_CONFIRMING_CLIENTS", "chat".into()));
	guild.settings.push(("GUILD_CONTRACTS", "true".into()));
	guild.add().await?;
	let mut ids = with_nyxid(&nyxid, &guild).await?;
	ids.insert("ask_id", "ask_01jgfj0000e8g9q8q8q8q8q8q8".into());
	let confirmed = |subject: &str| {
		let answer = fill(&body("answerAsk").unwrap().to_string(), &ids);
		let entry = json!({
			"type": "guild_answer", "workspace_id": ids["workspace_id"], "ask_id": ids["ask_id"], "ask_revision": 1,
			"body_sha256": body_digest(answer.as_bytes()), "confirmed_by": "private_chat", "confirmation_id": "msg-1",
		});
		Caller::new("", &nyxid.sign(&NyxId::confirmed_claims(subject, json!([entry]))), None)
	};
	let ordinary = Caller::new("", &nyxid.sign(&NyxId::confirmed_claims("alice", json!([]))), None);
	let (hers, theirs) = (confirmed("alice"), confirmed("mallory"));
	let said = async |caller: &Caller, operation: &Operation| {
		let (status, text) = call(&guild.url, caller, operation, &ids, "").await?;
		let said: Value = serde_json::from_str(&text).unwrap_or_default();
		Outcome::Ok((status, said["code"].as_str().unwrap_or_default().to_owned()))
	};
	let (mut wrong, mut read) = (vec![], 0);
	for operation in available().filter(|one| !matches!(one.access, Access::Public | Access::Signed)) {
		let expected = match operation.id {
			// Guild goes on to look for the ask, and this one is made up.
			"answerAsk" => ErrorCode::NotFound,
			_ if operation.person => ErrorCode::PersonRequired,
			_ => ErrorCode::Forbidden,
		};
		assert!(operation.all_errors().contains(&expected), "the contract lets {} not say {expected:?}", operation.id);
		// The second time, an answer of NyxID could be remembered.
		for (whose, caller) in [("her", &hers), ("her", &hers), ("the other", &theirs)] {
			let (_, code) = said(caller, operation).await?;
			if code != expected.as_str() {
				wrong.push(format!("{} with {whose} token: {code}", operation.id));
			}
		}
		if operation.method == Method::Get {
			read += usize::from(said(&ordinary, operation).await?.0.is_success());
		}
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
	assert!(read > 15, "a delegated token without details reads only {read} of them");

	// A try of hers to change who may do what is on record. The other person has no place here and leaves nothing.
	let alice = client(&guild.url, &nyxid.person("alice"));
	let id = serde_json::from_value(json!(ids["workspace_id"]))?;
	let denied = alice.list_audit(&id, &PageQuery { limit: Some(200), cursor: None }).await?.items;
	let denied: Vec<_> = denied.into_iter().filter(|one| one.outcome == AuditOutcome::Denied).collect();
	let named = denied.iter().filter(|one| one.confirmation.as_ref().is_some_and(|one| one.id == "msg-1"));
	assert!(named.clone().any(|one| one.operation == "createProject"), "{denied:?}");
	assert_eq!((named.count(), denied.iter().all(|one| one.subject == "alice")), (denied.len(), true), "{denied:?}");
	guild.clean().await
}

/// The workspace of Alice, who signs in with NyxID. The id of everything else that a path can name belongs to nothing.
async fn with_nyxid(nyxid: &NyxId, guild: &Guild) -> Outcome<Ids> {
	nyxid.make_operator("alice");
	let alice = client(&guild.url, &nyxid.person("alice"));
	let wanted = json!({ "owner": { "type": "person", "id": "alice" }, "name": "Hers", "key_prefix": "HERS" });
	let workspace = alice.create_workspace(&serde_json::from_value(wanted)?, &random()).await?;
	let wanted = json!({ "name": "Robot", "principal": "robot", "delivery": { "type": "stream" } });
	let runtime = alice.create_runtime(&serde_json::from_value(wanted)?, &random()).await?.runtime;
	let scopes = json!({ "scopes": ["workspace_read", "agents_manage", "work_perform", "work_create"] });
	alice.put_connection(&workspace.id, &runtime.id, &serde_json::from_value(scopes)?).await?;
	let robot = client(&guild.url, &nyxid.service("robot"));
	let wanted = json!({ "name": "Hers", "owner": { "type": "person", "id": "alice" } });
	let agent = robot.put_agent(&workspace.id, &runtime.id, "office-one", &serde_json::from_value(wanted)?).await?;
	let (key, key_id) = nyxid.agent_key("alice");
	alice.put_agent_key(&workspace.id, &agent.id, &key_id).await?;

	let mut ids: Ids =
		named_anywhere().map(|(name, prefix)| (name, format!("{prefix}_01jgfj0000e8g9q8q8q8q8q8q8"))).collect();
	ids.extend([
		("workspace_id", workspace.id.to_string()),
		("runtime_id", runtime.id.to_string()),
		("agent_id", agent.id.to_string()),
		("subject", "alice".into()),
		("external_id", "office-one".into()),
		("key_id", key_id),
		("key", key),
	]);
	Ok(ids)
}

/// The ids that a path can hold, and how each begins.
fn named_anywhere() -> impl Iterator<Item = (&'static str, &'static str)> {
	[
		("contract_id", "ctr"),
		("department_id", "dep"),
		("invitation_id", "inv"),
		("trigger_id", "trg"),
		("work_item_id", "wrk"),
		("member_id", "mem"),
		("project_id", "prj"),
		("run_id", "run"),
	]
	.into_iter()
}

/// Even a platform administrator's approval counts only for the call it names.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_for_one_request_is_refused_everywhere_else() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.settings.push(("GUILD_NYXID_CLIENTS", "board, runner, chat".into()));
	guild.settings.push(("GUILD_NYXID_REQUEST_CLIENTS", "chat".into()));
	guild.settings.push(("GUILD_CONTRACTS", "true".into()));
	guild.add().await?;
	let ids = with_nyxid(&nyxid, &guild).await?;
	let entry = json!({
		"type":"guild_request","operation":"createRuntime","path":"/v1/runtimes",
		"body_sha256":body_digest(b"{}"),"confirmed_by":"page","confirmation_id":"page-1",
	});
	let token = nyxid.sign(&NyxId::confirmed_claims("alice", json!([entry])));
	let caller = Caller::new("", &token, None);
	for operation in available().filter(|op| !matches!(op.access, Access::Public | Access::Signed)) {
		// Even createRuntime here has other headers and a different body.
		let expected = if operation.person { ErrorCode::PersonRequired } else { ErrorCode::Forbidden };
		let (status, text) = call(&guild.url, &caller, operation, &ids, "").await?;
		assert_eq!(status.as_u16(), 403, "{}", operation.id);
		assert_eq!(serde_json::from_str::<Value>(&text)?["code"], expected.as_str(), "{}", operation.id);
	}
	guild.clean().await
}
