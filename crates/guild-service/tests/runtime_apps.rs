mod support;

use guild_client::{
	Client, Credential, Error,
	contract::{
		common::{Actor, Sequence},
		error::{ErrorCode, Problem},
		ids::{RuntimeId, WorkspaceId},
		inbox::AuditOutcome,
		org::{PutMember, Role, StopWorkspace},
		runtime::*,
	},
};
use guild_service::vault::new_id;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use support::{nyxid::NyxId, *};

const SETTING: &str = "GUILD_NYXID_RUNTIME_APPS";

struct Setup {
	guild: Guild,
	nyxid: NyxId,
	person: Client,
	connection: Connection,
}

impl Setup {
	async fn new() -> Outcome<Self> {
		let nyxid = NyxId::start().await?;
		let mut guild = Guild::serve(&nyxid).await?;
		guild.settings.push(("GUILD_LOG", "warn,guild::settings=info".into()));
		guild.settings.push((SETTING, String::new()));
		guild.add().await?;
		let person = client(&guild.replicas[0].url, &nyxid.person("alice"));
		let connection = personal_runtime(&person).await?;
		Ok(Self { guild, nyxid, person, connection })
	}

	async fn list_app(&mut self) -> Outcome {
		self.guild.settings.push((SETTING, " , shop , , mill, shop, ".into()));
		self.guild.add().await
	}

	async fn another_workspace(&self) -> Outcome<(Client, WorkspaceId)> {
		let owner = client(&self.guild.url, &self.nyxid.person("bob"));
		let other = json!({ "owner": { "type": "person", "id": "bob" }, "name": "Other", "key_prefix": "OTHER" });
		let id = owner.create_workspace(&serde_json::from_value(other)?, &random()).await?.id;
		Ok((owner, id))
	}

	async fn connect_elsewhere(&self) -> Outcome<WorkspaceId> {
		let (owner, id) = self.another_workspace().await?;
		owner.put_member(&id, "alice", &PutMember::new("Alice", Role::Member)).await?;
		owner
			.put_connection(&id, &self.connection.runtime_id, &PutConnection::new(self.connection.scopes.clone()))
			.await?;
		Ok(id)
	}

	fn signed(&self, replica: usize, claims: &Value, bearer: Option<&str>) -> Outcome<Client> {
		let mut headers = reqwest::header::HeaderMap::new();
		if let Some(token) = bearer {
			headers.insert("authorization", format!("Bearer {token}").parse()?);
		}
		let http = reqwest::Client::builder().default_headers(headers).build()?;
		let credential = Credential::Assertion(self.nyxid.sign(claims));
		Ok(Client::new(http, &self.guild.replicas[replica].url, Some(credential)))
	}
}

fn named() -> Value {
	let mut claims = NyxId::assertion_claims("alice");
	claims["client_id"] = "shop".into();
	claims
}

#[track_caller]
fn refused<T>(answer: Result<T, Error>, code: ErrorCode) {
	assert_eq!(answer.err().and_then(|error| error.code()), Some(code));
}

#[track_caller]
fn problem<T: std::fmt::Debug>(answer: Result<T, Error>) -> Problem {
	let Err(Error::Refused(mut error)) = answer else { panic!("{answer:?}") };
	assert_eq!(error.retry_after, None);
	error.problem.request_id.clear();
	error.problem
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_key_never_acts_as_its_owners_runtime() -> Outcome {
	let mut setup = Setup::new().await?;
	setup.list_app().await?;
	let (id, runtime) = (&setup.connection.workspace_id, &setup.connection.runtime_id);
	let own = setup.person.put_agent(id, runtime, "own", &personal_agent()).await?;
	let other = setup.person.put_agent(id, runtime, "other", &personal_agent()).await?;
	let (token, key) = setup.nyxid.agent_key("alice");
	setup.person.put_agent_key(id, &own.id, &key).await?;
	let seek = SeekConnection { acknowledged: setup.connection.acknowledged };
	let mut callers = vec![(client(&setup.guild.url, &token), true), (setup.signed(0, &named(), Some(&token))?, true)];
	for names_app in [false, true] {
		let mut claims = NyxId::key_claims(&key, "alice");
		if names_app {
			claims["client_id"] = "shop".into();
		}
		callers.push((setup.signed(1, &claims, None)?, true));
		claims.as_object_mut().unwrap().remove("api_key_id");
		callers.push((setup.signed(1, &claims, None)?, false));
	}
	for (caller, has_key) in callers {
		if has_key {
			caller.as_agent(&own.id).get_workspace(id).await?;
		}
		let expected = |code| if has_key { code } else { ErrorCode::Unauthenticated };
		let no = expected(ErrorCode::Forbidden);
		refused(caller.as_runtime(runtime).get_workspace(id).await, no);
		refused(caller.as_agent(&other.id).get_workspace(id).await, no);
		refused(caller.put_agent(id, runtime, "other", &personal_agent()).await, expected(ErrorCode::NotFound));
		refused(caller.archive_agent(id, runtime, "other").await, expected(ErrorCode::PersonRequired));
		refused(caller.seek_connection(id, runtime, &seek, &random()).await, no);
		refused(caller.resume_connection(id, runtime, &random()).await, no);
		refused(caller.stream_runtime_events(runtime).await, no);
	}

	let unknown = new_id(jiff::Timestamp::now());
	let missing = problem(setup.person.resume_connection(&unknown, runtime, &random()).await);
	assert_eq!(missing.code, ErrorCode::NotFound);
	let (token, key) = setup.nyxid.agent_key("bob");
	let assertion = setup.signed(0, &NyxId::key_claims(&key, "bob"), None)?;
	for caller in [client(&setup.guild.url, &token), assertion] {
		for workspace in [&unknown, id] {
			let (seek_key, resume_key) = (random(), random());
			for _ in 0..2 {
				assert_eq!(problem(caller.seek_connection(workspace, runtime, &seek, &seek_key).await), missing);
				assert_eq!(problem(caller.resume_connection(workspace, runtime, &resume_key).await), missing);
			}
		}
	}
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn acting_as_takes_an_agent_or_runtime_id() -> Outcome {
	let setup = Setup::new().await?;
	let (id, runtime) = (&setup.connection.workspace_id, &setup.connection.runtime_id);
	let seek = SeekConnection { acknowledged: setup.connection.acknowledged };
	let project = serde_json::from_value(json!({ "name": "Launch" }))?;
	// The second value is not readable as text.
	for value in [HeaderValue::from_static("nobody"), HeaderValue::from_bytes(&[0xe9])?] {
		let headers = HeaderMap::from_iter([(HeaderName::from_static("acting-as"), value)]);
		let http = reqwest::Client::builder().default_headers(headers).build()?;
		let caller = Client::new(http, &setup.guild.url, Some(Credential::Bearer(setup.nyxid.person("bob"))));
		let principal = caller.with(Credential::Bearer(setup.nyxid.person("alice")));
		let invalid = problem(caller.get_workspace(id).await);
		assert_eq!((invalid.status, invalid.code), (400, ErrorCode::InvalidRequest));
		let unknown = new_id(jiff::Timestamp::now());
		for workspace in [id, &unknown] {
			assert_eq!(problem(caller.get_workspace(workspace).await), invalid);
			assert_eq!(problem(caller.create_project(workspace, &project, &random()).await), invalid);
			assert_eq!(problem(caller.seek_connection(workspace, runtime, &seek, &random()).await), invalid);
			assert_eq!(problem(caller.resume_connection(workspace, runtime, &random()).await), invalid);
			assert_eq!(problem(caller.remove_member(workspace, "bob").await), invalid);
		}
		assert_eq!(problem(principal.seek_connection(id, runtime, &seek, &random()).await), invalid);
		assert_eq!(problem(principal.resume_connection(id, runtime, &random()).await), invalid);
		principal.put_agent(id, runtime, "worker", &personal_agent()).await?;
	}
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unlisted_app_cannot_run_agents() -> Outcome {
	check_unlisted(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_persons_token_beside_an_unlisted_app_does_not_make_it_a_runtime() -> Outcome {
	check_unlisted(true).await
}

async fn check_unlisted(with_token: bool) -> Outcome {
	let setup = Setup::new().await?;
	let (id, runtime) = (&setup.connection.workspace_id, &setup.connection.runtime_id);
	let token = with_token.then(|| setup.nyxid.person("alice"));
	let caller = setup.signed(0, &named(), token.as_deref())?;
	let worker = setup.person.put_agent(id, runtime, "worker", &personal_agent()).await?;
	let stream = setup.person.stream_runtime_events(runtime).await?;
	let stream_id = stream.stream_id().unwrap().clone();
	let ack = Acknowledge { workspace_id: id.clone(), through: setup.connection.acknowledged, stream_id };
	let calls = [
		("getWorkspace", caller.as_runtime(runtime).get_workspace(id).await.map(drop)),
		("getWorkspace", caller.as_agent(&worker.id).get_workspace(id).await.map(drop)),
		("putAgent", caller.put_agent(id, runtime, "second", &personal_agent()).await.map(drop)),
		("archiveAgent", caller.archive_agent(id, runtime, "worker").await),
		("confirmStream", caller.confirm_stream(runtime, &ack.stream_id).await),
		("acknowledgeEvents", caller.acknowledge_events(runtime, &ack).await.map(drop)),
		("streamRuntimeEvents", caller.stream_runtime_events(runtime).await.map(drop)),
	];
	let log = setup.guild.log();
	for (operation, result) in calls {
		let Err(Error::Refused(error)) = result else { panic!("{operation}: expected forbidden, got {result:?}") };
		let problem = error.problem;
		assert_eq!(problem.code, ErrorCode::Forbidden, "{operation}");
		assert!(problem.detail.contains("app") && !problem.detail.contains(SETTING), "{problem:?}");
		let lines: Vec<_> =
			log.iter().filter(|line| line.contains(SETTING) && line.contains(&problem.request_id)).collect();
		assert_eq!(lines.len(), 1, "{operation}");
		let logged: Value = serde_json::from_str(lines[0])?;
		assert_eq!(logged["app"], "shop");
		assert_eq!(logged["operation"], operation);
	}
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_assertion_alone_cannot_manage_delivery_as_an_admin() -> Outcome {
	let setup = Setup::new().await?;
	let (id, runtime) = (&setup.connection.workspace_id, &setup.connection.runtime_id);
	let caller = setup.signed(0, &named(), None)?;
	let seek = SeekConnection { acknowledged: setup.connection.acknowledged };
	let answers = [
		caller.seek_connection(id, runtime, &seek, &random()).await,
		caller.resume_connection(id, runtime, &random()).await,
	];
	assert_eq!(answers.map(|r| r.err().and_then(|e| e.code())), [Some(ErrorCode::PersonRequired); 2]);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_runtime_refusal_is_logged_even_when_an_admin_manages_delivery() -> Outcome {
	let setup = Setup::new().await?;
	let (id, runtime) = (&setup.connection.workspace_id, &setup.connection.runtime_id);
	let caller = setup.signed(0, &named(), Some(&setup.nyxid.person("alice")))?;
	let seek = SeekConnection { acknowledged: setup.connection.acknowledged };
	caller.seek_connection(id, runtime, &seek, &random()).await?;
	caller.resume_connection(id, runtime, &random()).await?;
	let audit = setup.person.list_audit(id, &Default::default()).await?;
	for operation in ["seekConnection", "resumeConnection"] {
		let record = audit.items.iter().find(|r| r.operation == operation).ok_or("no audit record")?;
		let lines: Vec<_> =
			setup.guild.log().into_iter().filter(|line| line.contains(SETTING) && line.contains(operation)).collect();
		assert_eq!(lines.len(), 1, "{operation}");
		assert_eq!(serde_json::from_str::<Value>(&lines[0])?["app"], "shop");
		assert!(matches!(record.actor, Some(Actor::Member(_))), "{operation}");
	}
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_workspace_records_the_app_it_refuses() -> Outcome {
	let setup = Setup::new().await?;
	let (id, runtime) = (&setup.connection.workspace_id, &setup.connection.runtime_id);
	let caller = setup.signed(0, &named(), None)?;
	let answer = caller.put_agent(id, runtime, "worker", &personal_agent()).await.unwrap_err();
	assert_eq!(answer.code(), Some(ErrorCode::Forbidden));
	let audit = setup.person.list_audit(id, &Default::default()).await?;
	let record = audit.items.iter().find(|r| Some(&*r.request_id) == answer.request_id()).ok_or("no audit record")?;
	assert_eq!(
		(&*record.operation, record.outcome, record.app.as_deref()),
		("putAgent", AuditOutcome::Denied, Some("shop"))
	);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unlisted_app_can_still_read_as_the_person() -> Outcome {
	let setup = Setup::new().await?;
	let (id, runtime) = (&setup.connection.workspace_id, &setup.connection.runtime_id);
	let caller = setup.signed(0, &named(), None)?;
	assert_eq!(caller.get_me().await?.runtimes, std::slice::from_ref(runtime));
	assert_eq!(caller.list_runtimes(&Default::default()).await?.items, [caller.get_runtime(runtime).await?]);
	assert_eq!(
		caller.list_runtime_connections(runtime, &Default::default()).await?.items,
		std::slice::from_ref(&setup.connection)
	);
	assert_eq!(caller.get_workspace(id).await?.id, *id);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_listed_app_can_run_agents() -> Outcome {
	let mut setup = Setup::new().await?;
	setup.list_app().await?;
	let caller = setup.signed(1, &named(), None)?;
	run_agents(&caller, &setup.connection).await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caller_without_an_app_can_run_agents() -> Outcome {
	let setup = Setup::new().await?;
	let caller = setup.signed(0, &NyxId::assertion_claims("alice"), None)?;
	run_agents(&caller, &setup.connection).await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_listed_apps_stream_adds_a_workspace_when_checked_again() -> Outcome {
	let mut setup = Setup::new().await?;
	setup.list_app().await?;
	let caller = setup.signed(1, &named(), None)?;
	let mut stream = caller.stream_runtime_events(&setup.connection.runtime_id).await?;
	let first = next(&mut stream, 10).await?.ok_or("the stream ended")?;
	assert_eq!(first.workspaceid, setup.connection.workspace_id);
	let id = setup.connect_elsewhere().await?;
	let second = next(&mut stream, 20).await?.ok_or("the stream ended on recheck")?;
	assert_eq!(second.workspaceid, id);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_counts_distinct_runtime_apps_without_naming_them() -> Outcome {
	let mut setup = Setup::new().await?;
	setup.list_app().await?;
	for (replica, count) in setup.guild.replicas.iter().zip([0, 2]) {
		let log = replica.log.lock().unwrap();
		let lines: Vec<_> = log.iter().filter(|line| line.contains(SETTING)).collect();
		assert_eq!(lines.len(), 1);
		assert_eq!(serde_json::from_str::<Value>(lines[0])?["count"], count);
		assert!(!lines[0].contains("shop") && !lines[0].contains("mill"));
	}
	let mut claims = named();
	claims["client_id"] = "board".into();
	let caller = setup.signed(1, &claims, None)?;
	refused(caller.stream_runtime_events(&setup.connection.runtime_id).await, ErrorCode::Forbidden);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_can_repeat_a_runtime_call_on_a_replica_that_lists_it() -> Outcome {
	let mut setup = Setup::new().await?;
	setup.list_app().await?;
	let (id, runtime) = (&setup.connection.workspace_id, &setup.connection.runtime_id);
	let first = setup.signed(0, &named(), None)?.as_runtime(runtime);
	let second = setup.signed(1, &named(), None)?.as_runtime(runtime);
	let task = serde_json::from_value(
		json!({ "title": "Job", "goal": "Do the work", "originator_subject": "alice", "start": false }),
	)?;
	let key = random();
	refused(first.create_work_item(id, &task, &key).await, ErrorCode::Forbidden);
	let created = second.create_work_item(id, &task, &key).await?;
	assert_eq!(second.create_work_item(id, &task, &key).await?.id, created.id);
	refused(first.create_work_item(id, &task, &key).await, ErrorCode::Forbidden);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_can_repeat_a_seek_on_a_replica_that_lists_the_app() -> Outcome {
	let mut setup = Setup::new().await?;
	setup.list_app().await?;
	let id = setup.connect_elsewhere().await?;
	let runtime = &setup.connection.runtime_id;
	let first = setup.signed(0, &named(), None)?;
	let second = setup.signed(1, &named(), None)?;
	let seek = SeekConnection { acknowledged: setup.connection.acknowledged };
	let key = random();
	refused(first.seek_connection(&id, runtime, &seek, &key).await, ErrorCode::Forbidden);
	assert_eq!(second.seek_connection(&id, runtime, &seek, &key).await?.acknowledged, seek.acknowledged);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_after_admin_access_is_kept() -> Outcome {
	let setup = Setup::new().await?;
	let (id, runtime) = (&setup.connection.workspace_id, &setup.connection.runtime_id);
	let caller = setup.signed(0, &named(), Some(&setup.nyxid.person("alice")))?;
	let key = random();
	let future = SeekConnection { acknowledged: Sequence::new(999).unwrap() };
	refused(caller.seek_connection(id, runtime, &future, &key).await, ErrorCode::InvalidRequest);
	refused(caller.resume_connection(id, runtime, &key).await, ErrorCode::IdempotencyConflict);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn workspace_requests_give_consistent_answers() -> Outcome {
	let setup = Setup::new().await?;
	let (owner, workspace) = setup.another_workspace().await?;
	owner.put_member(&workspace, "carol", &PutMember::new("Carol", Role::Member)).await?;
	let member = client(&setup.guild.url, &setup.nyxid.person("carol"));
	setup.nyxid.make_operator("root");
	let root = client(&setup.guild.url, &setup.nyxid.person("root"));
	root.stop_workspace(&workspace, &StopWorkspace { reason: "Maintenance".into() }).await?;

	let caller = setup.signed(0, &named(), None)?;
	let runtime = &setup.connection.runtime_id;
	let seek = SeekConnection { acknowledged: setup.connection.acknowledged };
	let project = serde_json::from_value(json!({ "name": "Launch" }))?;
	let other = serde_json::from_value(json!({ "name": "Travel" }))?;
	let answers = async |id: &WorkspaceId| {
		let key = random();
		let project_key = random();
		let delivery = [
			problem(caller.seek_connection(id, runtime, &seek, &key).await),
			problem(caller.seek_connection(id, runtime, &seek, &key).await),
			problem(caller.resume_connection(id, runtime, &key).await),
		];
		let projects = [
			problem(caller.create_project(id, &project, &project_key).await),
			problem(caller.create_project(id, &project, &project_key).await),
			problem(caller.create_project(id, &other, &project_key).await),
		];
		[delivery, projects]
	};
	let expected = answers(&new_id(jiff::Timestamp::now())).await;
	for [first, same, changed] in &expected {
		assert_eq!(first.code, ErrorCode::NotFound);
		assert_eq!(same, first);
		assert_eq!(changed.code, ErrorCode::IdempotencyConflict);
	}
	assert_eq!(answers(&workspace).await, expected);

	let key = random();
	let held = problem(member.create_project(&workspace, &project, &key).await);
	assert_eq!(held.code, ErrorCode::InvalidState);
	assert!(held.conflict.unwrap().stopped);
	root.resume_workspace(&workspace).await?;
	member.create_project(&workspace, &project, &key).await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn delivery_requires_a_connection_for_members_and_admins() -> Outcome {
	let setup = Setup::new().await?;
	let (owner, id) = setup.another_workspace().await?;
	for name in ["alice", "carol"] {
		owner.put_member(&id, name, &PutMember::new(name, Role::Member)).await?;
	}
	let runtime = &setup.connection.runtime_id;
	let scopes = PutConnection::new(setup.connection.scopes.clone());
	let connection = owner.put_connection(&id, runtime, &scopes).await?;
	let seek = SeekConnection { acknowledged: connection.acknowledged };
	let mut admin = NyxId::assertion_claims("bob");
	let assertion = setup.signed(0, &admin, None)?;
	admin["client_id"] = "shop".into();
	let callers = [
		(setup.signed(0, &named(), None)?, Some(ErrorCode::Forbidden)),
		(client(&setup.guild.url, &setup.nyxid.person("carol")), Some(ErrorCode::Forbidden)),
		(assertion, Some(ErrorCode::PersonRequired)),
		(setup.signed(0, &admin, None)?, Some(ErrorCode::PersonRequired)),
		(owner.clone(), None),
		(setup.person.clone(), None),
	];
	let manage = async |caller: &Client, runtime: &RuntimeId| {
		[
			caller.seek_connection(&id, runtime, &seek, &random()).await,
			caller.resume_connection(&id, runtime, &random()).await,
		]
	};
	for (caller, expected) in &callers {
		for answer in manage(caller, runtime).await {
			match expected {
				Some(code) => refused(answer, *code),
				None => assert_eq!(answer?.runtime_id, *runtime),
			}
		}
	}
	owner.remove_connection(&id, runtime).await?;
	let missing = problem(owner.resume_connection(&new_id(jiff::Timestamp::now()), runtime, &random()).await);
	assert_eq!(missing.code, ErrorCode::NotFound);
	let unknown = new_id(jiff::Timestamp::now());
	let mut requests = vec![];
	for (caller, _) in &callers {
		for target in [runtime, &unknown] {
			for answer in manage(caller, target).await {
				requests.push(answer.as_ref().unwrap_err().request_id().unwrap().to_owned());
				assert_eq!(problem(answer), missing);
			}
		}
	}
	let audit = owner.list_audit(&id, &Default::default()).await?;
	for request in requests {
		assert!(audit.items.iter().any(|r| r.request_id == request && r.outcome == AuditOutcome::Denied));
	}
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_gets_the_same_not_found_and_leaves_no_audit_record() -> Outcome {
	let setup = Setup::new().await?;
	let (owner, workspace) = setup.another_workspace().await?;
	let wanted = CreateRuntime {
		name: "Remote".into(),
		principal: Some("alice".into()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let disconnected = owner.create_runtime(&wanted, &random()).await?.runtime.id;
	let scopes = PutConnection::new(setup.connection.scopes.clone());
	owner.put_connection(&workspace, &disconnected, &scopes).await?;
	owner.remove_connection(&workspace, &disconnected).await?;
	let unknown_workspace = new_id(jiff::Timestamp::now());
	let unknown_runtime = new_id(jiff::Timestamp::now());
	let app = setup.signed(0, &named(), None)?;
	let seek = SeekConnection { acknowledged: setup.connection.acknowledged };
	let before = owner.list_audit(&workspace, &Default::default()).await?;
	let mut problems = vec![];
	for (caller, id, runtime) in [
		(&app, &unknown_workspace, &setup.connection.runtime_id),
		(&app, &workspace, &unknown_runtime),
		(&app, &workspace, &setup.connection.runtime_id),
		(&app, &workspace, &disconnected),
		(&setup.person, &workspace, &disconnected),
	] {
		let key = random();
		let acting = caller.as_runtime(runtime);
		let answers = [
			acting.get_workspace(id).await.map(drop),
			caller.put_agent(id, runtime, "worker", &personal_agent()).await.map(drop),
			caller.archive_agent(id, runtime, "worker").await,
			caller.seek_connection(id, runtime, &seek, &key).await.map(drop),
			caller.resume_connection(id, runtime, &random()).await.map(drop),
		];
		for answer in answers {
			let problem = problem(answer);
			assert_eq!(problem.status, 404);
			assert_eq!(problem.code, ErrorCode::NotFound);
			problems.push(problem);
		}
		refused(caller.resume_connection(id, runtime, &key).await, ErrorCode::IdempotencyConflict);
	}
	for problem in &problems[1..] {
		assert_eq!(problem, &problems[0]);
	}
	let after = owner.list_audit(&workspace, &Default::default()).await?;
	assert_eq!(after.items, before.items);
	setup.guild.clean().await
}
