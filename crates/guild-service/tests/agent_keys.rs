//! An agent that signs in with a key of its own.

mod support;

use std::time::{Duration, Instant};

use guild_client::{
	Client, Credential, Error,
	contract::{
		CONTRACT_VERSION,
		ask::StopReason,
		common::*,
		error::ErrorCode,
		event::EventBody,
		ids::WorkspaceId,
		operation::{EventQuery, StreamQuery},
		org::*,
		runtime::*,
		work::*,
	},
};
use serde_json::json;
use support::{nyxid::NyxId, *};

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn new_workspace() -> CreateWorkspace {
	CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Person("alice".into()),
		name: "Test".into(),
		key_prefix: format!("T{}", &random().to_uppercase()[..8]),
		spend_unit: None,
		limits: WorkspaceLimits::default(),
		external_id: None,
		extensions: Default::default(),
	}
}

fn agent_of(owner: &str) -> PutAgent {
	serde_json::from_value(json!({ "name": owner, "owner": { "type": "person", "id": owner } })).unwrap()
}

struct Setup {
	nyxid: NyxId,
	guild: Guild,
	alice: Client,
	robot: Client,
	workspace: Workspace,
	runtime: Runtime,
	agent: Agent,
}

impl Setup {
	/// Alice's workspace and runtime, with one agent of hers.
	async fn new(replicas: usize) -> Outcome<Self> {
		let nyxid = NyxId::start().await?;
		let mut guild = Guild::serve(&nyxid).await?;
		for _ in 0..replicas {
			guild.add().await?;
		}
		let alice = client(&guild.url, &nyxid.person("alice"));
		let robot = client(&guild.url, &nyxid.service("robot"));
		let workspace = alice.create_workspace(&new_workspace(), &random()).await?;
		let wanted = CreateRuntime {
			name: "Laptop".into(),
			principal: Some("robot".into()),
			visibility: None,
			delivery: Delivery::Stream,
			external_id: None,
		};
		let runtime = alice.create_runtime(&wanted, &random()).await?.runtime;
		let scopes = vec![Scope::AgentsManage, Scope::WorkPerform];
		alice.put_connection(&workspace.id, &runtime.id, &PutConnection::new(scopes)).await?;
		let agent = robot.put_agent(&workspace.id, &runtime.id, "first", &agent_of("alice")).await?;
		Ok(Self { nyxid, guild, alice, robot, workspace, runtime, agent })
	}

	/// Signs in with this key through each replica.
	fn with(&self, key: &str) -> Vec<Client> {
		self.guild.replicas.iter().map(|replica| client(&replica.url, key)).collect()
	}

	async fn assign(&self) -> Outcome<WorkItem> {
		let assignee = Assignee::Agent(self.agent.id.clone());
		let task = json!({ "title": "Test", "goal": "Hold", "start": true, "assignee": assignee });
		let task: CreateWorkItem = serde_json::from_value(task)?;
		Ok(self.alice.create_work_item(&self.workspace.id, &task, &random()).await?)
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_acts_as_its_agent_and_as_nobody_else() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, agent) = (&setup.workspace.id, &setup.agent.id);
	let (key, key_id) = setup.nyxid.agent_key("alice");
	let own = setup.with(&key).remove(0);
	let item = setup.assign().await?;
	assert_eq!(code(own.get_work_item(id, item.id.as_str()).await), Some(ErrorCode::Unauthenticated), "it is not tied");

	let tied = setup.alice.put_agent_key(id, agent, &key_id).await?;
	assert_eq!(tied.key_ids, std::slice::from_ref(&key_id));
	assert_eq!(setup.alice.put_agent_key(id, agent, &key_id).await?, tied, "it can be repeated");
	let run = own.claim_work_item(id, &item.id, &claim(None), &random()).await?.run;
	assert_eq!(run.holder, Party::Agent(agent.clone()));
	own.as_agent(agent).get_work_item(id, item.id.as_str()).await?;

	// Alice can do all of this, and her agent's key cannot.
	let second = setup.robot.put_agent(id, &setup.runtime.id, "second", &agent_of("alice")).await?;
	assert_eq!(code(own.as_agent(&second.id).get_work_item(id, item.id.as_str()).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(own.get_me().await), Some(ErrorCode::Forbidden));
	assert_eq!(code(own.get_runtime(&setup.runtime.id).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(own.stream_runtime_events(&setup.runtime.id).await.map(drop)), Some(ErrorCode::Forbidden));
	assert_eq!(code(own.put_agent_key(id, &second.id, "other").await), Some(ErrorCode::PersonRequired));
	assert_eq!(code(own.create_workspace(&new_workspace(), &random()).await), Some(ErrorCode::PersonRequired));
	assert!(own.put_agent(id, &setup.runtime.id, "third", &agent_of("alice")).await.is_err());
	let hidden = own.get_agent(id, &second.id, &Default::default()).await?;
	assert_eq!(hidden.key_ids, Vec::<String>::new());

	// It learns nothing about another workspace of its owner, not even that it exists.
	let other = setup.alice.create_workspace(&new_workspace(), &random()).await?;
	let there = own.get_workspace(&other.id).await.unwrap_err();
	let nowhere = own.get_workspace(&guild_service::vault::new_id(jiff::Timestamp::now())).await.unwrap_err();
	assert_eq!((there.code(), there.to_string()), (Some(ErrorCode::Unauthenticated), nowhere.to_string()));

	// A key for another service does not count here, whatever else is right about it.
	let (stray, stray_id) = setup.nyxid.agent_key("alice");
	setup.alice.put_agent_key(id, agent, &stray_id).await?;
	let stray = setup.with(&stray).remove(0);
	let said = json!({ "active": true, "token_type": "api_key", "sub": "alice", "jti": stray_id, "aud": "other" });
	setup.nyxid.answer_instead(Some((200, &said.to_string())));
	let refused = stray.get_work_item(id, item.id.as_str()).await.unwrap_err();
	assert_eq!(refused.code(), Some(ErrorCode::Unauthenticated));
	assert!(refused.to_string().contains("its owner must have signed in to Guild once"), "{refused}");
	setup.nyxid.answer_instead(None);
	// Guild asks again at once if NyxID says that something changed.
	let told = json!({ "user_id": "alice" });
	assert!(setup.nyxid.tell(&setup.guild.url, "user.sessions_revoked", told).await?.is_success());
	until("the key counts", 10, async || Ok(stray.get_work_item(id, item.id.as_str()).await.ok())).await?;

	check_records(&setup.guild).await?;
	// Without the scope, the key gives nothing either.
	let none = PutConnection::new(vec![Scope::AgentsManage]);
	setup.alice.put_connection(id, &setup.runtime.id, &none).await?;
	assert_eq!(code(own.get_work_item(id, item.id.as_str()).await), Some(ErrorCode::Forbidden));
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_outlives_its_key() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, agent) = (&setup.workspace.id, &setup.agent.id);
	let ((old, old_id), (new, new_id)) = (setup.nyxid.agent_key("alice"), setup.nyxid.agent_key("alice"));
	let [old, new] = [old, new].map(|key| setup.with(&key).remove(0));
	setup.alice.put_agent_key(id, agent, &old_id).await?;
	let mut events = old.stream_events(id, &StreamQuery::default()).await?;
	let item = setup.assign().await?;
	// It hears of its work without the runtime.
	loop {
		let event = next(&mut events, 20).await?.ok_or("the stream ended")?;
		if matches!(event.body, EventBody::WorkItemOffered(_)) && event.subject == item.id.as_str() {
			break;
		}
	}
	let held = guild_client::Held::from(&old.claim_work_item(id, &item.id, &claim(None), &random()).await?);

	setup.alice.put_agent_key(id, agent, &new_id).await?;
	new.heartbeat_run(&held, &Heartbeat::default()).await?;
	setup.alice.remove_agent_key(id, agent, &old_id).await?;
	setup.alice.remove_agent_key(id, agent, &old_id).await?;
	assert_eq!(code(old.heartbeat_run(&held, &Heartbeat::default()).await), Some(ErrorCode::Unauthenticated));
	new.heartbeat_run(&held, &Heartbeat::default()).await?;
	assert_eq!(setup.alice.get_agent(id, agent, &Default::default()).await?.key_ids, [new_id]);
	check_records(&setup.guild).await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_key_of_the_agents_owner_counts() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, agent) = (&setup.workspace.id, &setup.agent.id);
	let (key, key_id) = setup.nyxid.agent_key("bob");
	let own = setup.with(&key).remove(0);
	setup.alice.put_agent_key(id, agent, &key_id).await?;
	assert_eq!(code(own.get_workspace(id).await), Some(ErrorCode::Unauthenticated));

	// One key is one agent here, and only its owner or an admin says which.
	let second = setup.robot.put_agent(id, &setup.runtime.id, "second", &agent_of("alice")).await?;
	assert_eq!(code(setup.alice.put_agent_key(id, &second.id, &key_id).await), Some(ErrorCode::AlreadyExists));
	let member = PutMember::new("Bob", Role::Member);
	setup.alice.put_member(id, "bob", &member).await?;
	let bob = client(&setup.guild.url, &setup.nyxid.person("bob"));
	assert_eq!(code(bob.put_agent_key(id, &second.id, "another").await), Some(ErrorCode::Forbidden));
	assert_eq!(code(bob.remove_agent_key(id, agent, &key_id).await), Some(ErrorCode::Forbidden));

	// Someone may send the key instead of its id. Nothing keeps it.
	assert_eq!(code(setup.alice.put_agent_key(id, &second.id, &key).await), Some(ErrorCode::InvalidRequest));
	for name in setup.guild.data().await?.list_collection_names().await? {
		assert!(!format!("{:?}", setup.guild.all(&name).await?).contains(&key), "{name} holds the key");
	}
	for n in 1..10 {
		setup.alice.put_agent_key(id, agent, &format!("key-{n}")).await?;
	}
	full(setup.alice.put_agent_key(id, agent, "key-10").await, StopReason::KeysPerAgent);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawn_key_stops_on_every_replica() -> Outcome {
	let setup = Setup::new(2).await?;
	let id = &setup.workspace.id;
	let (key, key_id) = setup.nyxid.agent_key("alice");
	setup.alice.put_agent_key(id, &setup.agent.id, &key_id).await?;
	let own = setup.with(&key);
	// Each replica learns whose key it is, and then they share the answer.
	for own in own.iter().chain(&own) {
		own.get_workspace(id).await?;
	}
	let before = setup.nyxid.questions();
	for _ in 0..5 {
		for own in &own {
			own.get_workspace(id).await?;
		}
	}
	assert_eq!(setup.nyxid.questions(), before, "it remembers the answer");

	setup.nyxid.revoke_token(&key);
	let data = json!({ "user_id": "alice", "key_id": key_id });
	assert_eq!(setup.nyxid.tell(&setup.guild.replicas[0].url, "agent_key.revoked", data).await?, 204);
	for own in &own {
		let refused = async || Ok(own.get_workspace(id).await.err());
		let refused = until("the key is refused", 5, refused).await?;
		assert_eq!(refused.code(), Some(ErrorCode::Unauthenticated));
	}
	tokio::time::sleep(Duration::from_secs(1)).await;
	for own in &own {
		assert_eq!(code(own.get_workspace(id).await), Some(ErrorCode::Unauthenticated));
	}
	setup.guild.clean().await
}

/// Calls the way that NyxID's proxy passes them on, with what it says of the caller.
fn through_proxy(setup: &Setup, claims: &serde_json::Value) -> Client {
	let assertion = Credential::Assertion(setup.nyxid.sign(claims));
	Client::new(reqwest::Client::new(), &setup.guild.url, Some(assertion))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_acts_as_its_agent_through_the_proxy_too() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, agent) = (&setup.workspace.id, &setup.agent.id);
	let (key, key_id) = setup.nyxid.agent_key("alice");
	let claims = NyxId::key_claims(&key_id, "alice");
	let own = through_proxy(&setup, &claims);
	let item = setup.assign().await?;
	// Alice owns the key and the workspace, and it is not hers that counts.
	assert_eq!(code(own.get_workspace(id).await), Some(ErrorCode::Unauthenticated), "it is not tied");

	setup.alice.put_agent_key(id, agent, &key_id).await?;
	let questions = setup.nyxid.questions();
	let run = own.claim_work_item(id, &item.id, &claim(None), &random()).await?.run;
	assert_eq!(run.holder, Party::Agent(agent.clone()));
	assert_eq!(setup.nyxid.questions(), questions, "the assertion says enough");
	let second = setup.robot.put_agent(id, &setup.runtime.id, "second", &agent_of("alice")).await?;
	assert_eq!(code(own.as_agent(&second.id).get_work_item(id, item.id.as_str()).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(own.get_me().await), Some(ErrorCode::Forbidden));
	assert_eq!(code(own.create_workspace(&new_workspace(), &random()).await), Some(ErrorCode::PersonRequired));
	assert_eq!(code(own.put_agent_key(id, &second.id, "other").await), Some(ErrorCode::PersonRequired));

	// An agent of an organization can have a key that belongs to another subject than its caller's.
	let mut other = claims.clone();
	other["owner_sub"] = "bob".into();
	assert_eq!(code(through_proxy(&setup, &other).get_workspace(id).await), Some(ErrorCode::Unauthenticated));

	// Whoever lacks the evidence is refused, and never counts as the owner.
	for (what, changes) in [
		("no key", json!({ "api_key_id": null })),
		("an empty key", json!({ "api_key_id": "" })),
		("no owner", json!({ "owner_sub": null })),
		("no kind", json!({ "principal_kind": null })),
		("a person with a key", json!({ "principal_kind": "person" })),
		("a new kind", json!({ "principal_kind": "robot" })),
		("a new kind and no key", json!({ "principal_kind": "robot", "api_key_id": null, "owner_sub": null })),
	] {
		let mut claims = claims.clone();
		claims.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
		let refused = through_proxy(&setup, &claims).get_workspace(id).await;
		assert_eq!(code(refused), Some(ErrorCode::Unauthenticated), "{what}");
	}
	// NyxID says nothing about the kind until it is told to. An agent's call would look like one of its owner.
	let mut unstated = NyxId::assertion_claims("alice");
	unstated.as_object_mut().unwrap().remove("principal_kind");
	let refused = through_proxy(&setup, &unstated).get_workspace(id).await.unwrap_err();
	assert_eq!(refused.code(), Some(ErrorCode::Unauthenticated));
	assert!(refused.to_string().contains("identity_include_principal"), "{refused}");
	// These name a subject.
	for kind in ["person", "service_account"] {
		let mut claims = NyxId::assertion_claims("alice");
		claims["principal_kind"] = kind.into();
		let caller = through_proxy(&setup, &claims);
		caller.get_workspace(id).await?;
		assert_eq!(code(caller.create_workspace(&new_workspace(), &random()).await), Some(ErrorCode::PersonRequired));
	}

	// A second token never gives the agent more.
	let read = async |token: &str, claims: &serde_json::Value| -> Outcome<u16> {
		let request = reqwest::Client::new().get(format!("{}/v1/workspaces/{id}", setup.guild.url)).bearer_auth(token);
		Ok(request.header("x-nyxid-identity-token", setup.nyxid.sign(claims)).send().await?.status().as_u16())
	};
	let (stranger, stranger_id) = setup.nyxid.agent_key("alice");
	setup.alice.put_agent_key(id, &second.id, &stranger_id).await?;
	assert_eq!(read(&setup.nyxid.person("alice"), &claims).await?, 401, "a person's token beside the agent");
	assert_eq!(read(&stranger, &claims).await?, 401, "another agent's key");
	assert_eq!(read(&key, &claims).await?, 200, "the same key");

	setup.alice.remove_agent_key(id, agent, &key_id).await?;
	assert_eq!(code(own.get_workspace(id).await), Some(ErrorCode::Unauthenticated), "the tie is gone");
	setup.guild.clean().await
}

/// The proxy passes on few headers, so the version stands in the answers too.
#[tokio::test(flavor = "multi_thread")]
async fn every_caller_finds_the_version_in_an_answer() -> Outcome {
	let setup = Setup::new(1).await?;
	let (key, key_id) = setup.nyxid.agent_key("alice");
	setup.alice.put_agent_key(&setup.workspace.id, &setup.agent.id, &key_id).await?;
	let served = Some(CONTRACT_VERSION.to_owned());
	let (direct, proxied) =
		(client(&setup.guild.url, &key), through_proxy(&setup, &NyxId::key_claims(&key_id, "alice")));
	for own in [&direct, &proxied] {
		assert_eq!(own.get_readiness().await?.version, served);
		assert_eq!(code(own.get_me().await), Some(ErrorCode::Forbidden), "so a key looks at `/readyz`");
	}
	let person = through_proxy(&setup, &NyxId::assertion_claims("alice"));
	for caller in [&setup.alice, &setup.robot, &person] {
		assert_eq!(caller.get_me().await?.version, served);
	}
	let answer = reqwest::get(format!("{}/readyz", setup.guild.url)).await?;
	let header = answer.headers()["x-guild-version"].to_str()?.to_owned();
	assert_eq!(header.split(' ').next(), Some(CONTRACT_VERSION), "the header has the commit too");
	setup.guild.clean().await
}

/// The proxy names NyxID as each service wants it, so the name can change while a key is in use.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_is_the_same_agent_under_each_name_of_nyxid() -> Outcome {
	const NEW: &str = "https://new.nyxid.test";
	let mut setup = Setup::new(1).await?;
	setup.guild.settings.push(("GUILD_NYXID_ISSUER", format!("{},{NEW}", support::nyxid::ISSUER)));
	setup.guild.add().await?;
	let (id, agent, both) = (&setup.workspace.id, &setup.agent.id, &setup.guild.replicas[1].url);
	let (key, key_id) = setup.nyxid.agent_key("alice");
	setup.alice.put_agent_key(id, agent, &key_id).await?;
	let through_proxy = |name: Option<&str>| {
		let mut claims = NyxId::key_claims(&key_id, "alice");
		if let Some(name) = name {
			claims["iss"] = name.into();
		}
		let assertion = Credential::Assertion(setup.nyxid.sign(&claims));
		Client::new(reqwest::Client::new(), both, Some(assertion))
	};
	let item = setup.assign().await?;
	let briefing = through_proxy(None).claim_work_item(id, &item.id, &claim(None), &random()).await?;
	assert_eq!(briefing.run.holder, Party::Agent(agent.clone()));
	for caller in [through_proxy(Some(NEW)), client(both, &key)] {
		caller.heartbeat_run(&guild_client::Held::from(&briefing), &Heartbeat::default()).await?;
	}
	let refused = through_proxy(Some("https://other.test")).get_workspace(id).await;
	assert_eq!(code(refused), Some(ErrorCode::Unauthenticated));
	setup.guild.clean().await
}

/// The run of a person has no lease. A program that forgot the header would hold the work for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_claims_only_for_an_agent_that_it_names() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let hers = Assignee::Member(setup.alice.get_me().await?.memberships.remove(0).member_id);
	let task = json!({ "title": "Test", "goal": "Hold", "start": true, "assignee": hers });
	let item = setup.alice.create_work_item(id, &serde_json::from_value(task)?, &random()).await?;
	for kind in ["person", "service_account"] {
		let mut claims = NyxId::assertion_claims("alice");
		claims["principal_kind"] = kind.into();
		let program = through_proxy(&setup, &claims);
		let refused = program.claim_work_item(id, &item.id, &claim(None), &random()).await.unwrap_err();
		assert_eq!(refused.code(), Some(ErrorCode::PersonRequired), "{kind}");
		assert!(refused.to_string().contains("Name your agent with `Acting-As`"), "{refused}");
	}
	let mine = setup.assign().await?;
	let itself = setup.robot.as_runtime(&setup.runtime.id);
	let refused = itself.claim_work_item(id, &mine.id, &claim(None), &random()).await.unwrap_err();
	assert_eq!(refused.code(), Some(ErrorCode::Forbidden));
	assert!(refused.to_string().contains("Name your agent with `Acting-As`"), "{refused}");
	// A service account is no member. It hears what to do, and nothing about the workspace.
	let nowhere: WorkspaceId = "wsp_01kd2yq6v8w3x5z7a9b1c2d3e4".to_owned().try_into()?;
	for place in [id, &nowhere] {
		let refused = setup.robot.claim_work_item(place, &item.id, &claim(None), &random()).await;
		let Err(Error::Refused(refusal)) = refused else { panic!("{refused:?}") };
		let expected = "Nothing you can see has this id. A runtime names itself or its agent with `Acting-As`.";
		assert_eq!((refusal.problem.code, refusal.problem.detail.as_str()), (ErrorCode::NotFound, expected));
	}
	assert_eq!(setup.alice.get_work_item(id, item.id.as_str()).await?.revision, item.revision, "nothing happened");

	let run = setup.robot.as_agent(&setup.agent.id).claim_work_item(id, &mine.id, &claim(None), &random()).await?.run;
	assert_eq!(run.holder, Party::Agent(setup.agent.id.clone()));
	let run = setup.alice.claim_work_item(id, &item.id, &claim(None), &random()).await?.run;
	assert!(matches!(run.holder, Party::Member(_)), "she is there herself");
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn who_leaves_takes_their_private_runtimes_along() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let member = PutMember::new("Bob", Role::Member);
	setup.alice.put_member(id, "bob", &member).await?;
	let bob = client(&setup.guild.url, &setup.nyxid.person("bob"));
	let robot = &setup.robot;
	let wanted = json!({ "name": "Laptop", "principal": "robot", "delivery": { "type": "stream" } });
	let runtime = bob.create_runtime(&serde_json::from_value(wanted)?, &random()).await?.runtime;
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkspaceRead];
	setup.alice.put_connection(id, &runtime.id, &PutConnection::new(scopes)).await?;
	let agent = robot.put_agent(id, &runtime.id, "helper", &agent_of("bob")).await?;
	let (key, key_id) = setup.nyxid.agent_key("bob");
	bob.put_agent_key(id, &agent.id, &key_id).await?;
	let (own, reader) = (setup.with(&key).remove(0), robot.as_runtime(&runtime.id));
	own.get_workspace(id).await?;
	assert!(!reader.list_events(id, &EventQuery::default()).await?.items.is_empty());
	let mut events = reader.stream_events(id, &StreamQuery::default()).await?;

	setup.alice.remove_member(id, "bob").await?;
	assert_eq!(code(reader.list_events(id, &EventQuery::default()).await), Some(ErrorCode::NotFound));
	assert_eq!(code(robot.put_agent(id, &runtime.id, "other", &agent_of("alice")).await), Some(ErrorCode::NotFound));
	assert!(own.get_workspace(id).await.is_err(), "the agent's key still works");
	let left = setup.alice.list_connections(id, &PageQuery::default()).await?.items;
	assert_eq!(left.iter().map(|one| &one.runtime_id).collect::<Vec<_>>(), [&setup.runtime.id]);
	// Nothing that happens from now on reaches a stream that was open.
	let item = setup.assign().await?;
	while let Ok(Ok(Some(event))) = tokio::time::timeout(Duration::from_secs(5), next(&mut events, 5)).await {
		assert_ne!(event.subject, item.id.as_str());
	}
	check_records(&setup.guild).await?;

	// Who comes back starts without them.
	setup.alice.put_member(id, "bob", &member).await?;
	assert_eq!(code(reader.get_workspace(id).await), Some(ErrorCode::NotFound));
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archived_agent_acts_no_more() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, agent) = (&setup.workspace.id, &setup.agent.id);
	let (key, key_id) = setup.nyxid.agent_key("alice");
	setup.alice.put_agent_key(id, agent, &key_id).await?;
	let item = setup.assign().await?;
	let own = setup.with(&key).remove(0);
	let held = guild_client::Held::from(&own.claim_work_item(id, &item.id, &claim(None), &random()).await?);
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate];
	setup.alice.put_connection(id, &setup.runtime.id, &PutConnection::new(scopes)).await?;

	let put = async |state| {
		let wanted = PutAgent { state: Some(state), ..agent_of("alice") };
		setup.robot.put_agent(id, &setup.runtime.id, "first", &wanted).await
	};
	put(AgentState::Archived).await?;
	let task: CreateWorkItem = serde_json::from_value(json!({ "title": "More", "goal": "Hold", "start": true }))?;
	for caller in [&own, &setup.robot.as_agent(agent)] {
		assert_eq!(code(caller.create_work_item(id, &task, &random()).await), Some(ErrorCode::Forbidden));
		assert_eq!(code(caller.get_work_item(id, item.id.as_str()).await), Some(ErrorCode::Forbidden));
		assert_eq!(code(caller.list_events(id, &EventQuery::default()).await), Some(ErrorCode::Forbidden));
		// Its worker still learns that the run is over.
		let late = caller.heartbeat_run(&held, &Heartbeat::default()).await.unwrap_err();
		assert_eq!((late.code(), late.ends_run()), (Some(ErrorCode::StaleFence), true));
		let child = CreateWorkItem { parent_id: Some(item.id.clone()), ..task.clone() };
		let late = caller.during(&held).create_work_item(id, &child, &random()).await.unwrap_err();
		assert_eq!((late.code(), late.ends_run()), (Some(ErrorCode::StaleFence), true));
	}
	put(AgentState::Active).await?;
	own.create_work_item(id, &task, &random()).await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_that_guesses_keys_has_to_wait() -> Outcome {
	let mut setup = Setup::new(1).await?;
	setup.guild.settings.push(("GUILD_ADDRESS_POSITION", "1".into()));
	setup.guild.add().await?;
	let http = reqwest::Client::new();
	let ask = async |replica: usize, from: &str, key: &str| -> Outcome<(u16, Option<u64>)> {
		let url = format!("{}/v1/workspaces/{}", setup.guild.replicas[replica].url, setup.workspace.id);
		// Only the last address is from the proxy. The caller can write the others.
		let from = format!("{}, {from}", random());
		let request = http.get(url).bearer_auth(key).header("x-forwarded-for", from);
		let answer = request.send().await?;
		let wait = answer.headers().get("retry-after").and_then(|value| value.to_str().ok()?.parse().ok());
		Ok((answer.status().as_u16(), wait))
	};
	let tied = async || -> Outcome<String> {
		let (key, id) = setup.nyxid.agent_key("alice");
		setup.alice.put_agent_key(&setup.workspace.id, &setup.agent.id, &id).await?;
		Ok(key)
	};
	let (known, other) = (tied().await?, tied().await?);
	let guess = || format!("nyxid_ag_{}", random());
	let [here, there] = ["203.0.113.9", "203.0.113.10"];

	for _ in 0..80 {
		assert_eq!(ask(0, here, &guess()).await?, (401, None), "this replica does not know the addresses");
	}
	// A key that counts takes no room.
	for _ in 0..80 {
		assert_eq!(ask(1, here, &known).await?, (200, None));
	}
	let started = Instant::now();
	let mut guesses = 0;
	let wait = loop {
		match ask(1, here, &guess()).await? {
			(401, None) if guesses < 200 => guesses += 1,
			(429, wait) => break wait,
			answer => return Err(format!("{answer:?}").into()),
		}
	};
	assert_eq!(wait, Some(1));
	let most = 61 + started.elapsed().as_secs();
	assert!((60..=most).contains(&guesses), "{guesses} guesses, and at most {most} have room");

	assert_eq!(ask(1, there, &guess()).await?, (401, None));
	assert_eq!(ask(1, there, &other).await?, (200, None));
	assert_eq!(ask(1, here, &known).await?, (200, None));
	assert_eq!(ask(1, here, &setup.nyxid.person("alice")).await?, (200, None));
	setup.guild.clean().await
}

/// Whatever keys someone uses, they can have 100 streams on a replica.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_keys_of_a_person_share_their_streams() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let member = PutMember::new("Bob", Role::Member);
	setup.alice.put_member(id, "bob", &member).await?;
	let mut keys = vec![];
	for name in ["one", "two"] {
		let agent = setup.robot.put_agent(id, &setup.runtime.id, name, &agent_of("alice")).await?;
		let (key, key_id) = setup.nyxid.agent_key("alice");
		setup.alice.put_agent_key(id, &agent.id, &key_id).await?;
		keys.push(client(&setup.guild.url, &key));
	}
	let open = async |caller: &Client, count: usize| -> Outcome<Vec<guild_client::Events>> {
		Ok(few_at_a_time((0..count).map(async |_| caller.stream_events(id, &StreamQuery::default()).await)).await?)
	};
	let full = async |caller: &Client| match caller.stream_events(id, &StreamQuery::default()).await {
		Err(Error::Refused(refusal)) => refusal.problem.limit,
		_ => None,
	};
	let mut hers = open(&setup.alice, 50).await?;
	hers.extend(open(&keys[0], 30).await?);
	let last = open(&keys[1], 20).await?;
	for caller in [&setup.alice, &keys[0], &keys[1]] {
		assert_eq!(full(caller).await, Some(StopReason::OpenStreams));
	}
	let bobs = open(&client(&setup.guild.url, &setup.nyxid.person("bob")), 1).await?;
	drop(last);
	until("she has room again", 20, async || {
		let more = futures_util::future::join_all([&setup.alice, &keys[0]].map(|caller| open(caller, 1))).await;
		let more: Vec<_> = more.into_iter().filter_map(Result::ok).flatten().collect();
		Ok((more.len() == 2).then_some(()))
	})
	.await?;
	drop((hers, bobs));

	// A product acts for many people, so each of its keys has as many.
	setup.nyxid.make_operator("alice");
	let member = PutMember::new("Robot", Role::Member);
	setup.alice.put_member(id, "robot", &member).await?;
	let wanted = CreateRuntime {
		name: "Cloud".into(),
		principal: Some("robot".into()),
		visibility: Some(RuntimeVisibility::Public),
		delivery: Delivery::Stream,
		external_id: None,
	};
	let runtime = setup.alice.create_runtime(&wanted, &random()).await?.runtime;
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform];
	setup.alice.put_connection(id, &runtime.id, &PutConnection::new(scopes)).await?;
	let mut theirs = vec![];
	for name in ["one", "two"] {
		let agent = setup.robot.put_agent(id, &runtime.id, name, &agent_of("robot")).await?;
		let (key, key_id) = setup.nyxid.agent_key("robot");
		setup.alice.put_agent_key(id, &agent.id, &key_id).await?;
		theirs.extend(open(&client(&setup.guild.url, &key), 60).await?);
	}
	assert_eq!(theirs.len(), 120);
	drop(theirs);
	setup.guild.clean().await
}

/// Leaving is for the person who is there. Nothing that acts for them can do it, whoever it says it is.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_that_acts_for_a_person_can_take_them_out() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, alice, robot) = (&setup.workspace.id, &setup.alice, &setup.robot);
	let member = |name: &str, role| PutMember::new(name, role);
	// The runtime of this product signs in as a member, and it holds an agent of Bob.
	for (subject, role) in [("bob", Role::Member), ("robot", Role::Member), ("eve", Role::Owner)] {
		alice.put_member(id, subject, &member(subject, role)).await?;
	}
	let bob = client(&setup.guild.url, &setup.nyxid.person("bob"));
	let wanted = json!({ "name": "Laptop", "principal": "bob", "delivery": { "type": "stream" } });
	let laptop = bob.create_runtime(&serde_json::from_value(wanted)?, &random()).await?.runtime.id;
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkspaceRead];
	alice.put_connection(id, &laptop, &PutConnection::new(scopes)).await?;
	let agent = bob.put_agent(id, &laptop, "helper", &agent_of("bob")).await?.id;
	let (key, key_id) = setup.nyxid.agent_key("bob");
	bob.put_agent_key(id, &agent, &key_id).await?;

	let proxied = through_proxy(&setup, &NyxId::assertion_claims("bob"));
	let runner = client(&setup.guild.url, &setup.nyxid.access_for("runner", "bob"));
	for (what, caller, subject) in [
		("the agent's key", setup.with(&key).remove(0), "bob"),
		("a service account", robot.clone(), "robot"),
		("a runtime", robot.as_runtime(&setup.runtime.id), "robot"),
		("an agent", robot.as_agent(&setup.agent.id), "robot"),
		("an assertion that names the person", proxied, "bob"),
		("the runner's sign-in", runner, "bob"),
	] {
		caller.get_workspace(id).await?;
		assert_eq!(code(caller.remove_member(id, subject).await), Some(ErrorCode::PersonRequired), "{what}");
	}
	// Bob is there and speaks for the runtime or the agent.
	for caller in [bob.as_runtime(&laptop), bob.as_agent(&agent)] {
		assert_eq!(code(caller.remove_member(id, "bob").await), Some(ErrorCode::Forbidden));
	}
	let members = alice.list_members(id, &PageQuery::default()).await?.items;
	assert!(members.len() == 4 && members.iter().all(|one| one.active), "{members:?}");
	bob.remove_member(id, "bob").await?;
	assert_eq!(code(bob.as_agent(&agent).remove_member(id, "bob").await), Some(ErrorCode::NotFound));
	setup.guild.clean().await
}

/// Both agents have a key and the same runtime, and nobody opens the stream of the runtime.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_is_offline_if_nothing_comes_with_its_key_either() -> Outcome {
	let mut setup = Setup::new(1).await?;
	// Each replica stores once that it has started. That has to be over before this test changes the time.
	let mut since = jiff::Timestamp::UNIX_EPOCH;
	loop {
		let started = async || {
			let found = setup.guild.all("key_uses").await?;
			let at = found.iter().find(|doc| doc["of"] == "everyone").and_then(|doc| doc["at"].as_str());
			Ok(at.is_some_and(|at| at.parse::<jiff::Timestamp>().unwrap() > since).then_some(()))
		};
		until("a replica has stored its start", 20, started).await?;
		if setup.guild.replicas.len() == 2 {
			break;
		}
		since = jiff::Timestamp::now();
		setup.guild.add().await?;
	}
	let (guild, id) = (&setup.guild, &setup.workspace.id);
	let silent = setup.robot.put_agent(id, &setup.runtime.id, "second", &agent_of("alice")).await?;
	let ((key, key_id), (_, unused)) = (setup.nyxid.agent_key("alice"), setup.nyxid.agent_key("alice"));
	setup.alice.put_agent_key(id, &setup.agent.id, &key_id).await?;
	setup.alice.put_agent_key(id, &silent.id, &unused).await?;
	let before = |seconds| jiff::Timestamp::now() - Duration::from_secs(seconds);
	let set = async |kind: &str, of: &str, seconds| {
		let at = before(seconds).to_string();
		let field = if kind == "connections" { "/connection/created_at" } else { "/at" };
		guild.edit(kind, of, |doc| *doc.pointer_mut(field).unwrap() = at.into()).await
	};
	set("connections", &format!("{id}/{}", setup.runtime.id), 400).await?;
	set("key_uses", "everyone", 400).await?;

	// What each replica says about the two, and when the first one was last seen.
	let everywhere = setup.with(&setup.nyxid.person("alice"));
	let told = AgentQuery { may_start_for: Some(StartFor::New), limit: Some(50), ..Default::default() };
	let look = async || -> Outcome<Vec<([bool; 2], Option<Timestamp>)>> {
		let mut said = vec![];
		for alice in &everywhere {
			let agents = alice.list_agents(id, &told).await?.items;
			let both = [&setup.agent, &silent].map(|agent| agents.iter().find(|found| found.id == agent.id).unwrap());
			let offline = both.map(|agent| {
				let may = agent.may_start.as_ref().unwrap();
				assert!(may.allowed, "the work would wait: {may:?}");
				may.obstacles == [StartObstacle::Offline]
			});
			said.push((offline, both[0].last_seen_at));
		}
		Ok(said)
	};
	let says = async |offline: [bool; 2]| {
		let said = look().await?;
		assert!(said.iter().all(|(one, _)| *one == offline), "{said:?}");
		Outcome::Ok(())
	};
	// The replicas are asked one after the other, so a time that was stored in between can reach only the last.
	let becomes = async |offline: [bool; 2], seconds| {
		let recent = |at: Option<Timestamp>| at.is_some_and(|at| at.0 > before(30));
		let there = async || Ok(look().await?.iter().all(|(one, at)| *one == offline && recent(*at)).then_some(()));
		until("every replica knows who is there", seconds, there).await
	};
	says([true, true]).await?;

	let own = setup.with(&key);
	let of = format!("{id}/{}", setup.agent.id);
	let stream = own[0].stream_events(id, &StreamQuery::default()).await?;
	becomes([false, true], 20).await?;
	// While the stream is open, its time is stored about once a minute.
	set("key_uses", &of, 200).await?;
	says([true, true]).await?;
	becomes([false, true], 90).await?;
	drop(stream);

	// A stream that has just closed may only be on its way to another replica.
	set("key_uses", &of, 150).await?;
	says([false, true]).await?;
	set("key_uses", &of, 200).await?;
	says([true, true]).await?;
	// A call says it too, also one that is refused.
	assert_eq!(code(own[1].get_work_item(id, "none").await), Some(ErrorCode::NotFound));
	becomes([false, true], 20).await?;

	// The stream of the runtime speaks for both, whether they use their keys or not.
	set("key_uses", &of, 200).await?;
	let _stream = setup.robot.stream_runtime_events(&setup.runtime.id).await?;
	becomes([false, false], 20).await?;
	setup.guild.clean().await
}
