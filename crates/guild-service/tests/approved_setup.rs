//! One exact request approved on a page. Two replicas use a stand-in for the identity provider.

mod support;

use guild_client::{
	RequestToConfirm,
	contract::{
		ask::{Answer, AnswerAsk, AskBody, Choice},
		common::*,
		confirmation::body_digest,
		error::ErrorCode,
		inbox::AuditOutcome,
		org::*,
		runtime::*,
		trigger::*,
		work::Decline,
	},
};
use reqwest::{Method, RequestBuilder};
use serde_json::{Value, json};
use support::{nyxid::NyxId, *};

struct Page {
	nyxid: NyxId,
	guild: Guild,
	office: Office,
}

fn entry(operation: &str, path: &str, body: &str, key: &str) -> Value {
	json!({
		"type": "guild_request", "operation": operation, "path": path,
		"body_sha256": body_digest(body.as_bytes()), "confirmed_by": "page", "confirmation_id": key,
	})
}

async fn response(request: RequestBuilder, status: u16, code: &str) -> Outcome<Value> {
	let reply = request.send().await?;
	let received = reply.status().as_u16();
	let value: Value = serde_json::from_slice(&reply.bytes().await?)?;
	assert_eq!(received, status, "expected {code}, got {}", value["code"]);
	if status >= 400 {
		assert_eq!(value["code"], code);
	}
	Ok(value)
}

async fn person_required(request: RequestBuilder, approvable: bool) -> Outcome {
	let problem = response(request, 403, "person_required").await?;
	assert_eq!(problem["approvable_on_page"], approvable);
	Ok(())
}

fn claims(subject: &str, details: &Value) -> Value {
	let mut claims = NyxId::confirmed_claims(subject, json!([details]));
	claims["client_id"] = json!("setup");
	claims
}

impl Page {
	async fn open() -> Outcome<Self> {
		Self::with_agents(1).await
	}

	async fn with_agents(agents: usize) -> Outcome<Self> {
		let nyxid = NyxId::start().await?;
		let mut guild = Guild::serve(&nyxid).await?;
		guild.settings.extend([
			("GUILD_NYXID_CLIENTS", "board,runner,chat,setup".into()),
			("GUILD_NYXID_CONFIRMING_CLIENTS", "chat".into()),
			("GUILD_NYXID_REQUEST_CLIENTS", "setup".into()),
			("GUILD_NYXID_SERVICE_ACCOUNTS", "svc".into()),
		]);
		guild.add().await?;
		guild.add().await?;
		let callers = [client(&guild.url, &nyxid.person("alice")), client(&guild.url, &nyxid.service("svc"))];
		let office = Office::open_as(callers, Delivery::Stream, agents, 9).await?;
		Ok(Self { nyxid, guild, office })
	}

	fn send(&self, method: Method, path: &str, body: &str, key: &str) -> RequestBuilder {
		reqwest::Client::new()
			.request(method, format!("{}{path}", self.guild.url))
			.header("content-type", "application/json")
			.header("idempotency-key", key)
			.body(body.to_owned())
	}

	fn setup(&self, operation: &str, path: &str, revision: Option<Revision>, body: &str) -> RequestBuilder {
		let mut details = entry(operation, path, body, &random());
		if let Some(revision) = revision {
			details["revision"] = json!(revision);
			self.approved(Method::PATCH, &details, body)
		} else {
			self.approved(Method::POST, &details, body)
		}
	}

	async fn twice<T: serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
		&self,
		request: &RequestToConfirm<T>,
	) -> Outcome<T> {
		let key = random();
		let details = json!(request.confirmed(&key));
		let token = self.nyxid.sign(&claims("alice", &details));
		let sender = client(&self.guild.url, &token);
		let first = sender.send_approved(request, &key).await?;
		assert_eq!(sender.send_approved(request, &key).await?, first);
		let id = &self.office.workspace.id;
		let audit = self.office.person.list_audit(id, &Default::default()).await?.items;
		let mut records = audit.iter().filter(|r| r.confirmation.as_ref().is_some_and(|c| c.id == key));
		let record = records.next().ok_or("missing audit record")?;
		assert_eq!(record.outcome, AuditOutcome::Allowed);
		assert_eq!(record.subject, "alice");
		assert_eq!(record.operation, request.operation.id());
		assert_eq!(json!(record.confirmation), json!({"by":"page","id":key}));
		assert!(records.next().is_none());

		let method = if request.revision.is_some() { Method::PATCH } else { Method::POST };
		let send = |body: &str| self.approved(method.clone(), &details, body);
		person_required(send(&format!("{}\n", request.body)), true).await?;
		person_required(send(&request.body).header("acting-as", self.office.agents[0].id.as_str()), true).await?;
		let mut wrong = details.clone();
		if request.revision.is_some() {
			wrong.as_object_mut().unwrap().remove("revision");
		} else {
			wrong["revision"] = json!(1);
		}
		response(self.approved(method, &wrong, &request.body), 401, "unauthenticated").await?;
		let fields = request.body.strip_prefix('{').unwrap().strip_suffix('}').unwrap();
		for body in [format!(r#"{{{fields},"extra":null}}"#), format!("{{{fields},{fields}}}")] {
			let call = self.setup(request.operation.id(), &request.path, request.revision, &body);
			person_required(call, false).await?;
		}
		self.nyxid.revoke_token(&token);
		assert_eq!(sender.send_approved(request, &key).await.unwrap_err().code(), Some(ErrorCode::Unauthenticated));
		Ok(first)
	}

	fn approved(&self, method: Method, details: &Value, body: &str) -> RequestBuilder {
		let path = details["path"].as_str().unwrap();
		let key = details["confirmation_id"].as_str().unwrap();
		let token = self.nyxid.sign(&claims("alice", details));
		let call = self.send(method, path, body, key).bearer_auth(token);
		match details.get("revision") {
			Some(revision) => call.header("if-match", format!("\"{revision}\"")),
			None => call,
		}
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_approves_a_public_runtime_and_the_sender_can_recover_the_secret() -> Outcome {
	let page = Page::open().await?;
	let body = json!({"name":"Shared","visibility":"public","principal":"svc",
        "delivery":{"type":"push","url":"https://example.org/events"}})
	.to_string();
	let first = entry("createRuntime", "/v1/runtimes", &body, "public-1");
	let make = |details| page.approved(Method::POST, details, &body);
	response(make(&first), 403, "forbidden").await?;
	page.nyxid.make_operator("alice");
	let approved = entry("createRuntime", "/v1/runtimes", &body, "public-2");
	let made = response(make(&approved), 201, "").await?;
	assert!(made["signing_secret"]["secret"].is_string());
	let again = response(make(&approved), 201, "").await?;
	assert!(made == again);
	let id = made["runtime"]["id"].as_str().unwrap();
	let path = format!("/v1/runtimes/{id}/rotate-secret");
	let rotate = entry("rotateRuntimeSecret", &path, "{}", "rotate-1");
	let send = || page.approved(Method::POST, &rotate, "{}");
	let changed = response(send(), 200, "").await?;
	assert!(changed["secret"].is_string() && changed["secret"] != made["signing_secret"]["secret"]);
	assert!(response(send(), 200, "").await? == changed);

	let current = page.nyxid.sign(&claims("alice", &approved));
	let replay = || page.send(Method::POST, "/v1/runtimes", &body, "public-2").bearer_auth(&current);
	assert!(response(replay(), 201, "").await? == made);
	page.nyxid.remove_operator("alice");
	response(replay(), 403, "forbidden").await?;
	response(make(&approved), 403, "forbidden").await?;
	let other = entry("createRuntime", "/v1/runtimes", &body, "public-3");
	response(make(&other), 403, "forbidden").await?;
	response(send(), 403, "forbidden").await?;
	let next = entry("rotateRuntimeSecret", &path, "{}", "rotate-2");
	response(page.approved(Method::POST, &next, "{}"), 403, "forbidden").await?;
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_repeats_only_its_first_answer_and_records_the_approval_once() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let path = format!("/v1/workspaces/{id}/runtimes/{}", office.runtime_id);
	let body = json!(PutConnection::new(vec![Scope::WorkPerform])).to_string();
	let details = entry("putConnection", &path, &body, "connect-1");
	let put = || page.approved(Method::PUT, &details, &body);
	let changed = response(put(), 200, "").await?;
	let next = PutConnection::new(vec![Scope::WorkPerform, Scope::AgentsManage]);
	let current = office.person.put_connection(id, &office.runtime_id, &next).await?;
	assert!(changed != json!(current));
	assert_eq!(response(put(), 200, "").await?, changed);
	assert_eq!(office.person.put_connection(id, &office.runtime_id, &next).await?, current);

	let records = office.person.list_audit(id, &Default::default()).await?.items;
	let record = records.iter().find(|r| r.confirmation.is_some()).unwrap();
	assert_eq!(record.subject, "alice");
	assert_eq!(record.operation, "putConnection");
	assert_eq!(json!(record.confirmation), json!({"by":"page","id":"connect-1"}));
	assert_eq!(records.iter().filter(|r| r.confirmation.is_some()).count(), 1);
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn one_page_can_approve_two_requests_each_with_its_own_token() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let path = format!("/v1/workspaces/{}/departments", office.workspace.id);
	let leader = Leader::Agent(office.agents[0].id.clone());
	let requests = [("Support", "page-7-1"), ("Sales", "page-7-2")].map(|(name, key)| {
		let body = json!({"name":name,"leader":leader,"routing":"open"}).to_string();
		let details = entry("createDepartment", &path, &body, key);
		let token = page.nyxid.sign(&claims("alice", &details));
		(body, key, token)
	});
	let send = |body: &str, key: &str, token: &str| page.send(Method::POST, &path, body, key).bearer_auth(token);
	for (i, (body, key, token)) in requests.iter().enumerate() {
		let (other_body, other_key, other_token) = &requests[1 - i];
		response(send(body, key, other_token), 403, "person_required").await?;
		response(send(other_body, key, token), 403, "person_required").await?;
		response(send(body, other_key, token), 403, "person_required").await?;
	}
	let [(first, first_key, first_token), (second, second_key, second_token)] = &requests;
	let support = response(send(first, first_key, first_token), 201, "").await?;
	let sales = response(send(second, second_key, second_token), 201, "").await?;
	assert_ne!(support["id"], sales["id"]);
	assert_eq!(support["name"], "Support");
	assert_eq!(sales["name"], "Sales");
	response(send(first, first_key, second_token), 403, "person_required").await?;
	response(send(second, second_key, first_token), 403, "person_required").await?;
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_can_lower_department_limits_but_only_a_person_can_raise_them() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let path = format!("/v1/workspaces/{id}/departments");
	let mut team = json!({"name":"Desk","leader":Leader::Agent(office.agents[0].id.clone()),"routing":"open",
        "max_concurrent_runs":11,"limits":{"max_depth":3,"max_spend_micros_per_root":160}});
	let create = |body: &str| page.approved(Method::POST, &entry("createDepartment", &path, body, &random()), body);
	response(create(&team.to_string()), 403, "person_required").await?;
	team["max_concurrent_runs"] = json!(6);
	let made = response(create(&team.to_string()), 201, "").await?;
	let path = format!("{path}/{}", made["id"].as_str().unwrap());
	let update = |change: Value, revision: u64| {
		let body = change.to_string();
		let mut details = entry("updateDepartment", &path, &body, &random());
		details["revision"] = revision.into();
		page.approved(Method::PATCH, &details, &body)
	};
	for change in [
		json!({"max_concurrent_runs":7}),
		json!({"limits":{"max_depth":null}}),
		json!({"limits":{"max_depth":4}}),
		json!({"limits":{"max_spend_micros_per_root":161,"max_depth":1}}),
	] {
		person_required(update(change, 1), false).await?;
	}
	let lower = json!({"max_concurrent_runs":4,"limits":{"max_depth":2,"max_runs_per_period":5}});
	let changed = response(update(lower, 1), 200, "").await?;
	assert_eq!(changed["revision"], 2);
	assert_eq!(changed["limits"]["max_depth"], 2);
	let stale = response(update(json!({"name":"Other"}), 1), 412, "revision_mismatch").await?;
	assert_eq!(stale["conflict"]["revision"], changed["revision"]);
	office.person.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	let body = r#"{"name":"Another"}"#;
	let mut details = entry("updateDepartment", &path, body, "bob-1");
	details["revision"] = json!(2);
	let ask = || {
		page.send(Method::PATCH, &path, body, "bob-1")
			.header("if-match", "\"2\"")
			.bearer_auth(page.nyxid.sign(&claims("bob", &details)))
	};
	response(ask(), 200, "").await?;
	office.person.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	response(ask(), 403, "forbidden").await?;
	office.person.remove_member(id, "bob").await?;
	response(ask(), 404, "not_found").await?;
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approval_to_name_a_role_covers_only_that_change() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let leader = Leader::Agent(office.agents[0].id.clone());
	let team = json!({"name":"Desk", "leader":leader, "routing":"open"});
	let made = office.person.create_department(id, &serde_json::from_value(team)?, &random()).await?;
	let path = format!("/v1/workspaces/{id}/departments/{}", made.id);
	let body = json!({"roles":[{"name":"Tester","members":[leader]}]}).to_string();
	let mut approved = entry("updateDepartment", &path, &body, &random());
	approved["revision"] = json!(made.revision);
	let send = |body: &str| page.approved(Method::PATCH, &approved, body);
	response(send(&body.replace("Tester", "Writer")), 403, "person_required").await?;
	let first = response(send(&body), 200, "").await?;
	assert_eq!(first["roles"][0]["name"], "Tester");
	assert_eq!(response(send(&body), 200, "").await?, first);
	approved["confirmation_id"] = json!(random());
	let stale = page.approved(Method::PATCH, &approved, &body);
	let failed = response(stale, 412, "revision_mismatch").await?;
	assert_eq!(failed["conflict"]["revision"], first["revision"]);
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_can_appoint_and_remove_the_coordinator() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let path = format!("/v1/workspaces/{id}");
	let agent = &office.agents[0].id;
	let revision = office.person.get_workspace(id).await?.revision;
	let appoint =
		UpdateWorkspace { coordinator: Some(Some(agent.clone())), coordinator_reads_all: true, ..Default::default() };
	let change = |body: &str| page.setup("updateWorkspace", &path, Some(revision), body);
	for body in [
		json!({}),
		json!({"coordinator_reads_all":true}),
		json!({"coordinator":agent}),
		json!({"coordinator":agent,"coordinator_reads_all":false}),
		json!({"coordinator":null,"name":"New"}),
		json!({"coordinator":null,"limits":{"max_depth":9}}),
		json!({"coordinator":null,"escalation_contact":office.workspace.escalation_contact}),
		json!({"coordinator":null,"questions_to_people":"direct"}),
		json!({"coordinator":null,"organization_access":null}),
		json!({"coordinator":null,"state":"active"}),
		json!({"coordinator":null,"extensions":{}}),
	] {
		person_required(change(&body.to_string()), false).await?;
	}
	let made = page.twice(&RequestToConfirm::update_workspace(id, revision, &appoint)).await?;
	assert_eq!(made.coordinator.as_ref(), Some(agent));
	let stale = response(change(r#"{"coordinator":null}"#), 412, "revision_mismatch").await?;
	assert_eq!(stale["conflict"]["revision"], json!(made.revision));
	let remove = UpdateWorkspace { coordinator: Some(None), ..Default::default() };
	page.twice(&RequestToConfirm::update_workspace(id, made.revision, &remove)).await?;
	assert_eq!(office.person.get_workspace(id).await?.coordinator, None);
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_can_set_keep_and_lower_workspace_limits_with_or_without_a_coordinator() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let agent = &office.agents[0].id;
	let mut before = office.person.get_workspace(id).await?;
	for (depth, runs, appoint) in [(4, 100, true), (4, 100, false), (2, 90, false)] {
		let limits = json!({"max_depth":depth,"max_runs_per_period":runs,"period_seconds":90_000});
		let change = UpdateWorkspace {
			coordinator: appoint.then(|| Some(agent.clone())),
			coordinator_reads_all: appoint,
			limits: Some(serde_json::from_value(limits.clone())?),
			..Default::default()
		};
		let saved = page.twice(&RequestToConfirm::update_workspace(id, before.revision, &change)).await?;
		assert_eq!(json!(saved.limits), limits);
		assert_eq!(saved.coordinator.as_ref(), Some(agent));
		assert_eq!(office.person.get_workspace(id).await?, saved);
		before = saved;
	}
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_cannot_raise_clear_or_mix_workspace_limits_with_other_settings() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let path = format!("/v1/workspaces/{id}");
	let current = office.person.get_workspace(id).await?;
	let initial = serde_json::from_value(json!({"limits":{"max_depth":2,"period_seconds":90_000}}))?;
	let before = office.person.update_workspace(id, current.revision, &initial, &random()).await?;
	for body in [
		r#"{"limits":{"max_children":21}}"#,
		r#"{"limits":{"max_depth":3}}"#,
		r#"{"limits":{"max_depth":null}}"#,
		r#"{"limits":{"max_children":null}}"#,
		r#"{"limits":{"period_seconds":86400}}"#,
		r#"{"limits":{"period_seconds":null}}"#,
		r#"{"limits":{"max_children":10,"max_depth":3}}"#,
		r#"{"limits":{"max_depth":1},"name":"Other"}"#,
		r#"{"limits":{"max_depth":1},"coordinator_reads_all":false}"#,
		r#"{"limits":{"max_depth":1},"coordinator_reads_all":true}"#,
		r#"{"limits":{"unknown":1}}"#,
		r#"{"limits":{"max_depth":1,"other":null}}"#,
		r#"{"limits":{"max_depth":1,"max_depth":2}}"#,
		r#"{"limits":{}}"#,
		r#"{"limits":{},"coordinator":null}"#,
		r#"{"limits":null,"coordinator":null}"#,
	] {
		person_required(page.setup("updateWorkspace", &path, Some(before.revision), body), false).await?;
		assert_eq!(office.person.get_workspace(id).await?, before, "{body}");
	}
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_after_approval_checks_the_revision_before_workspace_limits() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let before = office.person.get_workspace(id).await?;
	let path = format!("/v1/workspaces/{id}");
	let approved = page.setup("updateWorkspace", &path, Some(before.revision), r#"{"limits":{"max_depth":3}}"#);
	let lower = serde_json::from_value(json!({"limits":{"max_depth":2}}))?;
	let changed = office.person.update_workspace(id, before.revision, &lower, &random()).await?;
	let problem = response(approved, 412, "revision_mismatch").await?;
	assert_eq!(problem["conflict"]["revision"], json!(changed.revision));
	assert!(problem.get("approvable_on_page").is_none());
	assert_eq!(office.person.get_workspace(id).await?, changed);
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn workspace_limits_need_the_right_path_and_a_current_admin() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let here = office.person.get_workspace(&office.workspace.id).await?;
	let wanted = serde_json::from_value(json!({"owner":here.owner,"name":"Other","key_prefix":"OT"}))?;
	let other = office.person.create_workspace(&wanted, &random()).await?;
	let there = format!("/v1/workspaces/{}", other.id);
	let body = r#"{"limits":{"max_depth":2}}"#;
	let send = |subject: &str, workspace: &Workspace| {
		let key = random();
		let path = format!("/v1/workspaces/{}", workspace.id);
		let mut details = entry("updateWorkspace", &path, body, &key);
		details["revision"] = json!(workspace.revision);
		page.send(Method::PATCH, &there, body, &key)
			.header("if-match", format!("\"{}\"", workspace.revision.0))
			.bearer_auth(page.nyxid.sign(&claims(subject, &details)))
	};
	person_required(send("alice", &here), true).await?;
	office.person.put_member(&other.id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	response(send("bob", &other), 403, "forbidden").await?;
	office.person.remove_member(&other.id, "bob").await?;
	let missing = response(send("bob", &other), 404, "not_found").await?;
	assert!(missing.get("approvable_on_page").is_none());
	assert_eq!(office.person.get_workspace(&here.id).await?, here);
	assert_eq!(office.person.get_workspace(&other.id).await?, other);
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn without_approval_person_required_says_when_a_page_can_help_with_workspace_limits_and_setup() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let path = format!("/v1/workspaces/{id}");
	let (key, key_id) = page.nyxid.agent_key("alice");
	office.person.put_agent_key(id, &office.agents[0].id, &key_id).await?;
	let before = office.person.get_workspace(id).await?;
	let service = page.nyxid.service("svc");
	for token in [&service, &key] {
		let call = page
			.send(Method::PATCH, &path, r#"{"limits":{"max_depth":2}}"#, &random())
			.header("if-match", format!("\"{}\"", before.revision.0))
			.bearer_auth(token);
		person_required(call, true).await?;
		assert_eq!(office.person.get_workspace(id).await?, before);
	}
	for (method, path, allowed) in [
		(Method::POST, "/v1/workspaces".to_owned(), false),
		(Method::PUT, format!("{path}/members/bob"), false),
		(Method::POST, format!("{path}/departments"), true),
		(Method::POST, format!("{path}/triggers"), true),
	] {
		person_required(page.send(method, &path, "{}", &random()).bearer_auth(&service), allowed).await?;
	}
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeat_never_lowers_workspace_limits_a_person_raised_again() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let before = office.person.get_workspace(id).await?;
	let lower = serde_json::from_value(json!({"limits":{"max_depth":2}}))?;
	let request = RequestToConfirm::update_workspace(id, before.revision, &lower);
	let token = page.nyxid.sign(&claims("alice", &json!(request.confirmed("lower"))));
	let sender = client(&page.guild.url, &token);
	let first = sender.send_approved(&request, "lower").await?;
	assert_eq!(first.limits.ceilings.max_depth, Some(2));
	let raise = serde_json::from_value(json!({"limits":{"max_depth":9}}))?;
	let raised = office.person.update_workspace(id, first.revision, &raise, &random()).await?;
	assert_eq!(raised.limits.ceilings.max_depth, Some(9));
	assert_eq!(sender.send_approved(&request, "lower").await?, first);
	assert_eq!(office.person.get_workspace(id).await?, raised);
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_guide_sets_workspace_limits_a_coordinator_two_departments_and_a_daily_schedule() -> Outcome {
	#[derive(serde::Deserialize)]
	struct Request<'a> {
		operation: &'a str,
		path: &'a str,
		revision: Option<Revision>,
		body: &'a serde_json::value::RawValue,
	}

	let page = Page::with_agents(3).await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let guide = include_str!("../../../spec/security.md");
	let section = guide.split_once("#### Set up a workspace").unwrap().1;
	let example = section
		.split_once("```json\n")
		.unwrap()
		.1
		.split_once("```")
		.unwrap()
		.0
		.replace("wsp_01jgfj0000e8g9q8q8q8q8q8q8", id.as_str())
		.replace("agt_01jgfj0000e8g9q8q8q8q8q8q1", office.agents[0].id.as_str())
		.replace("agt_01jgfj0000e8g9q8q8q8q8q8q2", office.agents[1].id.as_str())
		.replace("agt_01jgfj0000e8g9q8q8q8q8q8q3", office.agents[2].id.as_str());
	let requests: [Request; 4] = serde_json::from_str(&example)?;
	for request in requests {
		let call = page.setup(request.operation, request.path, request.revision, request.body.get());
		response(call, if request.revision.is_some() { 200 } else { 201 }, "").await?;
	}
	let saved = office.person.get_workspace(id).await?;
	assert_eq!(saved.coordinator.as_ref(), Some(&office.agents[0].id));
	assert_eq!(json!(saved.limits), json!({"max_depth":3,"max_runs_per_period":100,"period_seconds":86400}));
	let teams = office.person.list_departments(id, &Default::default()).await?.items;
	assert_eq!(teams.len(), 2);
	for (name, agent) in [("Support", &office.agents[1]), ("Sales", &office.agents[2])] {
		let team = teams.iter().find(|team| team.name == name).unwrap();
		assert_eq!(team.leader, Some(Leader::Agent(agent.id.clone())));
	}
	let triggers = office.person.list_triggers(id, &Default::default()).await?.items;
	assert_eq!(triggers.len(), 1);
	assert!(triggers[0].enabled);
	assert_eq!(
		triggers[0].source,
		TriggerSource::Schedule {
			cron: "0 8 * * *".into(),
			time_zone: "UTC".into(),
			missed: Missed::Skip,
			overlap: Overlap::Skip,
		}
	);
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_can_create_and_change_only_schedules() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let path = format!("/v1/workspaces/{id}/triggers");
	let schedule = json!({"type":"schedule", "cron":"0 8 * * *", "time_zone":"UTC"});
	let template = json!({
		"title":"Report", "goal":"Summarize the week", "limits":{"max_depth":3},
		"review":{"type":"reviewer","reviewer":{"type":"member","id":office.workspace.escalation_contact}}
	});
	let trigger = |source: &Value| json!({"name":"Weekly", "source":source, "template":template});
	let wanted = serde_json::from_value(trigger(&schedule))?;
	let made = page.twice(&RequestToConfirm::create_trigger(id, &wanted)).await?;
	assert!(made.signing_secret.is_none());
	let saved = made.trigger;
	assert_eq!(saved.source, wanted.source);
	assert_eq!(saved.originator, office.workspace.escalation_contact);
	let here = format!("{path}/{}", saved.id);
	let update =
		|path: &str, change: Value| page.setup("updateTrigger", path, Some(saved.revision), &change.to_string());
	for source in
		[json!({"type":"webhook"}), json!({"type":"github","repository":"example/project","events":["issue_opened"]})]
	{
		let other = trigger(&source);
		response(page.setup("createTrigger", &path, None, &other.to_string()), 403, "person_required").await?;
		response(update(&here, json!({"source":source})), 403, "person_required").await?;
		let other = serde_json::from_value(other)?;
		let key = random();
		let signed = office.person.create_trigger(id, &other, &key).await?;
		let request = RequestToConfirm::create_trigger(id, &other);
		let details = json!(request.confirmed(&key));
		response(page.approved(Method::POST, &details, &request.body), 403, "person_required").await?;
		let other = signed.trigger;
		let there = format!("{path}/{}", other.id);
		for patch in [json!({"enabled":false}), json!({"source":schedule})] {
			response(update(&there, patch), 403, "person_required").await?;
		}
		assert_eq!(office.person.get_trigger(id, &other.id).await?, other);
	}
	let mut extra = trigger(&schedule);
	extra["source"]["extra"] = Value::Null;
	response(page.setup("createTrigger", &path, None, &extra.to_string()), 403, "person_required").await?;
	response(update(&here, json!({"source":extra["source"]})), 403, "person_required").await?;
	for limits in [json!({}), json!({"max_depth":4})] {
		let mut raised = template.clone();
		raised["limits"] = limits;
		response(update(&here, json!({"template":raised})), 403, "person_required").await?;
	}
	let mut unreviewed = template;
	unreviewed["review"] = json!({"type":"none"});
	response(update(&here, json!({"template":unreviewed})), 403, "person_required").await?;
	let mut later = schedule;
	later["cron"] = json!("0 9 * * *");
	let patch = UpdateTrigger { source: Some(serde_json::from_value(later)?), ..Default::default() };
	let changed = page.twice(&RequestToConfirm::update_trigger(id, &saved.id, saved.revision, &patch)).await?;
	assert_eq!(Some(changed.source), patch.source);
	let stale = response(update(&here, json!({"enabled":false})), 412, "revision_mismatch").await?;
	assert_eq!(stale["conflict"]["revision"], json!(changed.revision));
	let disable = UpdateTrigger { enabled: Some(false), ..Default::default() };
	let off = page.twice(&RequestToConfirm::update_trigger(id, &saved.id, changed.revision, &disable)).await?;
	assert!(!off.enabled);
	assert_eq!(office.person.list_triggers(id, &Default::default()).await?.items.len(), 3);
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_can_register_only_the_approvers_own_agent_and_one_key() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let path = format!("/v1/workspaces/{id}/agents");
	let owner = NewAgentOwner::Person("alice".into());
	let agent = json!({"name":"Reporter", "owner":owner, "scopes":["work_perform"]});
	let (_, key) = page.nyxid.agent_key("alice");
	let create = |body: &str| page.setup("createAgent", &path, None, body);
	for body in [
		json!({"agent":{"name":"Other","owner":{"type":"workspace"}}, "key_id":key}),
		json!({"agent":{"name":"Other","owner":{"type":"person","id":"other"}}, "key_id":key}),
		json!({"agent":agent}),
		json!({"agent":agent,"key_id":""}),
		json!({"agent":agent,"key_id":key,"key_ids":[key]}),
		json!({"agent":agent,"key_id":key,"runtime_id":office.runtime_id}),
		json!({"agent":{"name":"Other","owner":owner,"calls_by_itself":false},"key_id":key}),
	] {
		response(create(&body.to_string()), 403, "person_required").await?;
	}
	let doubled = format!(r#"{{"agent":{agent},"key_id":"first","key_id":"{key}"}}"#);
	response(create(&doubled), 403, "person_required").await?;
	let extensions = r#"{"sample/entry":[{"flag":true,"fl\u0061g":false}]}"#;
	let doubled = format!(
		r#"{{"agent":{{"name":"Reporter","owner":{},"extensions":{extensions}}},"key_id":"{key}"}}"#,
		json!(owner)
	);
	response(create(&doubled), 403, "person_required").await?;
	let mut wanted = CreateAgent { agent: serde_json::from_value(agent)?, key_id: key.clone() };
	wanted.agent.extensions.0.insert("sample/entry".into(), json!([{"flag":true}, null, -1, 0.5]));
	let made = page.twice(&RequestToConfirm::create_agent(id, &wanted)).await?;
	assert!(made.calls_by_itself);
	assert_eq!(made.owner, AgentOwner::Member(office.workspace.escalation_contact.clone()));
	assert_eq!(made.key_ids, [key]);
	assert_eq!(made.extensions, wanted.agent.extensions);
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeat_still_needs_the_right_to_change_the_schedule_or_grant_the_scope() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let trigger = serde_json::from_value(json!({
		"name":"Report", "source":{"type":"schedule","cron":"0 8 * * *","time_zone":"UTC"},
		"template":{"title":"Report","goal":"Write the report"}
	}))?;
	let saved = office.person.create_trigger(id, &trigger, &random()).await?.trigger;
	let change = UpdateTrigger { name: Some("New".into()), ..Default::default() };
	let update = RequestToConfirm::update_trigger(id, &saved.id, saved.revision, &change);
	let agent = serde_json::from_value(json!({
		"agent":{"name":"Reader","owner":{"type":"person","id":"other"},"scopes":["workspace_read"]},
		"key_id":random()
	}))?;
	let create = RequestToConfirm::create_agent(id, &agent);
	let approved = |details| client(&page.guild.url, &page.nyxid.sign(&claims("other", &details)));
	let editor = approved(json!(update.confirmed("edit")));
	let owner = approved(json!(create.confirmed("create")));
	office.person.put_member(id, "other", &PutMember::new("Other", Role::Admin)).await?;
	editor.send_approved(&update, "edit").await?;
	owner.send_approved(&create, "create").await?;
	office.person.put_member(id, "other", &PutMember::new("Other", Role::Member)).await?;
	assert_eq!(editor.send_approved(&update, "edit").await.unwrap_err().code(), Some(ErrorCode::Forbidden));
	assert_eq!(owner.send_approved(&create, "create").await.unwrap_err().code(), Some(ErrorCode::Forbidden));
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn decisions_workspace_roles_and_membership_still_need_a_person() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let decline = Decline { reason: "Unavailable".into() };
	office.worker(0).decline_work_item(id, &item.id, &decline, &random()).await?;
	let ask = office.person.list_asks(id, &Default::default()).await?.items.pop().unwrap();
	assert!(matches!(ask.body, AskBody::Decision { .. }));
	let decision = AnswerAsk {
		answer: Answer::Decision { choice: Choice::Cancel, assignee: None, note: String::new() },
		usage: None,
	};
	office.person.put_member(id, "other", &PutMember::new("Other", Role::Member)).await?;
	let delegated = client(&page.guild.url, &page.nyxid.access_for("runner", "alice"));
	let role = PutMember::new("Other", Role::Admin);
	let request = RequestToConfirm::update_workspace(
		id,
		office.workspace.revision,
		&UpdateWorkspace { coordinator: Some(None), ..Default::default() },
	);
	let token = page.nyxid.sign(&claims("alice", &json!(request.confirmed("remove"))));
	let approved = client(&page.guild.url, &token);
	let answer = approved.answer_ask(id, &ask.id, &decision, "remove").await.unwrap_err();
	assert_eq!(answer.code(), Some(ErrorCode::Forbidden));
	for error in [
		delegated.answer_ask(id, &ask.id, &decision, &random()).await.unwrap_err(),
		delegated.put_member(id, "other", &role).await.unwrap_err(),
		delegated.remove_member(id, "other").await.unwrap_err(),
		approved.put_member(id, "other", &role).await.unwrap_err(),
		approved.remove_member(id, "other").await.unwrap_err(),
	] {
		assert_eq!(error.code(), Some(ErrorCode::PersonRequired));
	}
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_token_is_good_only_for_the_request_on_the_page() -> Outcome {
	let page = Page::open().await?;
	let path = "/v1/runtimes";
	let body = r#"{"name":"Here","delivery":{"type":"stream"}}"#;
	let key = "one";
	let details = entry("createRuntime", path, body, key);
	let good = claims("alice", &details);
	let send = |token: &str| page.send(Method::POST, path, body, key).bearer_auth(token);
	let token = page.nyxid.sign(&good);
	let other = |path: &str, body: &str, key: &str| page.send(Method::POST, path, body, key).bearer_auth(&token);
	let workspace = &page.office.workspace.id;
	let teams = format!("/v1/workspaces/{workspace}/departments");
	person_required(other("/v1/workspaces", body, key), false).await?;
	for call in [
		other(&teams, body, key),
		other("/v1/runtimes?extra=1", body, key),
		other(path, &format!("{body}\n"), key),
		other(path, body, "two"),
		send(&token).header("acting-as", page.office.runtime_id.as_str()),
		send(&token).header("acting-run", "run"),
		send(&token).header("fencing-token", "1"),
		send(&token).header("idempotency-key", "another"),
		reqwest::Client::new()
			.post(format!("{}{path}", page.guild.url))
			.body(body)
			.header("content-type", "application/json")
			.bearer_auth(&token),
		send(&token).header("if-match", "\"1\""),
	] {
		person_required(call, true).await?;
	}
	let read = page.send(Method::GET, path, "", key).bearer_auth(&token);
	response(read, 403, "forbidden").await?;
	for (field, value) in [
		("client_id", json!("chat")),
		("client_id", json!("runner")),
		("delegated", json!(false)),
		("exp", json!(1)),
		("authorization_details", json!([details, details])),
	] {
		let mut changed = good.clone();
		changed[field] = value;
		response(send(&page.nyxid.sign(&changed)), 401, "unauthenticated").await?;
	}
	for (field, value) in [
		("type", json!("guild_other")),
		("operation", json!("putMember")),
		("unknown", json!(true)),
		("confirmed_by", json!("private_chat")),
		("confirmed_by", json!("other")),
		("revision", json!(1)),
		("revision", Value::Null),
		("confirmation_id", json!("")),
		("confirmation_id", json!("a b")),
		("confirmation_id", json!("a".repeat(129))),
		("body_sha256", json!("other")),
		("body_sha256", json!("A".repeat(64))),
		("path", json!("/v1/workspaces")),
		("path", json!("/v1/runtimes/")),
		("path", json!("/v1/runtimes?extra=1")),
	] {
		let mut changed = details.clone();
		changed[field] = value;
		response(send(&page.nyxid.sign(&claims("alice", &changed))), 401, "unauthenticated").await?;
	}
	let withdrawn = page.nyxid.sign(&claims("alice", &details));
	page.nyxid.revoke_token(&withdrawn);
	response(send(&withdrawn), 401, "unauthenticated").await?;
	let different = entry("createRuntime", path, body, "other");
	for reported in [json!([]), json!([different])] {
		let changed = page.nyxid.sign(&claims("alice", &details));
		page.nyxid.says_details(&changed, reported);
		response(send(&changed), 401, "unauthenticated").await?;
	}
	response(send(&token), 201, "").await?;
	let request = page.approved(Method::POST, &entry("createRuntime", path, body, "fresh"), body);
	page.nyxid.answer_instead(Some((503, "")));
	response(request, 503, "identity_unavailable").await?;
	page.nyxid.answer_instead(None);
	page.nyxid.revoke_token(&token);
	response(send(&token), 401, "unauthenticated").await?;
	page.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_client_list_for_set_up_counts() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.settings.push(("GUILD_NYXID_REQUEST_CLIENTS", "setup".into()));
	assert!(guild.add().await.is_err(), "setup must be in GUILD_NYXID_CLIENTS");
	guild.settings.extend([
		("GUILD_NYXID_CLIENTS", "board,runner,setup".into()),
		("GUILD_NYXID_REQUEST_CLIENTS", String::new()),
		("GUILD_NYXID_CONFIRMING_CLIENTS", "setup".into()),
	]);
	guild.add().await?;
	let path = "/v1/runtimes";
	let body = r#"{"name":"Desk","delivery":{"type":"stream"}}"#;
	let details = entry("createRuntime", path, body, "one");
	let token = nyxid.sign(&claims("alice", &details));
	let call = reqwest::Client::new()
		.post(format!("{}{path}", guild.url))
		.bearer_auth(token)
		.header("content-type", "application/json")
		.header("idempotency-key", "one")
		.body(body);
	response(call, 401, "unauthenticated").await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_binds_the_path_and_the_revision_before_any_replay() -> Outcome {
	let page = Page::open().await?;
	let office = &page.office;
	let id = &office.workspace.id;
	let path = format!("/v1/workspaces/{id}/departments");
	let make = |name| json!({"name":name,"leader":Leader::Agent(office.agents[0].id.clone()),"routing":"open"});
	let one = office.person.create_department(id, &serde_json::from_value(make("First"))?, &random()).await?;
	let two = office.person.create_department(id, &serde_json::from_value(make("Second"))?, &random()).await?;
	let here = format!("{path}/{}", one.id);
	let there = format!("{path}/{}", two.id);
	let body = r#"{"name":"Support"}"#;
	let mut details = entry("updateDepartment", &here, body, "one");
	let send = |request: &Value, target: &str| {
		page.send(Method::PATCH, target, body, "one").bearer_auth(page.nyxid.sign(&claims("alice", request)))
	};
	response(send(&details, &here), 401, "unauthenticated").await?;
	details["revision"] = json!(1);
	response(send(&details, &here), 403, "person_required").await?;
	response(send(&details, &there).header("if-match", "\"1\""), 403, "person_required").await?;
	response(send(&details, &here).header("if-match", "\"2\""), 403, "person_required").await?;
	let correct = || send(&details, &here).header("if-match", "\"1\"");
	let saved = response(correct(), 200, "").await?;
	assert_eq!(response(correct(), 200, "").await?, saved);
	response(send(&details, &here).header("if-match", "\"2\""), 403, "person_required").await?;
	assert_eq!(office.person.get_department(id, &two.id).await?, two);
	page.guild.clean().await
}
