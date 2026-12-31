//! Agents that call Guild themselves, with a key of their own and without a runtime.

mod support;

use std::time::Duration;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::{AskQuery, PassReason},
		common::*,
		error::ErrorCode,
		event::EventBody,
		ids::*,
		lifecycle::Status,
		operation::StreamQuery,
		org::*,
		runtime::*,
		signing::{ID_HEADER, SIGNATURE_HEADER, Secret, TIMESTAMP_HEADER},
		trigger::{CreateTrigger, Firing},
		work::*,
	},
};
use serde_json::json;
use support::{nyxid::NyxId, *};

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn wanted(owner: NewAgentOwner, key_id: &str) -> CreateAgent {
	let agent = json!({ "name": "Session", "owner": owner });
	CreateAgent { agent: serde_json::from_value(agent).unwrap(), key_id: key_id.into() }
}

fn of(person: &str) -> NewAgentOwner {
	NewAgentOwner::Person(person.into())
}

async fn served(nyxid: &NyxId, replicas: usize) -> Outcome<Guild> {
	let mut guild = Guild::serve(nyxid).await?;
	for _ in 0..replicas {
		guild.add().await?;
	}
	Ok(guild)
}

/// Alice's workspace with Bob as a member and Carol as an admin.
struct Setup {
	nyxid: NyxId,
	guild: Guild,
	alice: Client,
	bob: Client,
	carol: Client,
	id: WorkspaceId,
}

impl Setup {
	async fn new(replicas: usize) -> Outcome<Self> {
		let nyxid = NyxId::start().await?;
		let guild = served(&nyxid, replicas).await?;
		let [alice, bob, carol] = ["alice", "bob", "carol"].map(|who| client(&guild.url, &nyxid.person(who)));
		let prefix = format!("T{}", &random().to_uppercase()[..8]);
		let wanted = json!({ "name": "Test", "key_prefix": prefix, "owner": { "type": "person", "id": "alice" } });
		let id = alice.create_workspace(&serde_json::from_value(wanted)?, &random()).await?.id;
		for (who, role) in [("bob", Role::Member), ("carol", Role::Admin)] {
			alice.put_member(&id, who, &PutMember::new(who, role)).await?;
		}
		Ok(Self { nyxid, guild, alice, bob, carol, id })
	}

	/// An agent of Bob, its key's id, and the agent itself at each replica.
	async fn session(&self) -> Outcome<(Agent, String, Vec<Client>)> {
		let (key, key_id) = self.nyxid.agent_key("bob");
		let agent = self.bob.create_agent(&self.id, &wanted(of("bob"), &key_id), &random()).await?;
		let own = self.guild.replicas.iter().map(|replica| client(&replica.url, &key)).collect();
		Ok((agent, key_id, own))
	}

	fn task(&self, agent: &Agent) -> CreateWorkItem {
		let assignee = Assignee::Agent(agent.id.clone());
		serde_json::from_value(json!({ "title": "Test", "goal": "Do", "start": true, "assignee": assignee })).unwrap()
	}

	/// What is in the way of new work for this agent, and whether Guild refuses it for that.
	async fn obstacles(&self, agent: &AgentId) -> Outcome<(Vec<StartObstacle>, bool)> {
		let query = AgentQuery { may_start_for: Some(StartFor::New), ..Default::default() };
		let may = self.bob.get_agent(&self.id, agent, &query).await?.may_start.ok_or("no `may_start`")?;
		Ok((may.obstacles, !may.allowed))
	}

	async fn key(&self, agent: &AgentId, key_id: &str) -> Outcome<Option<KeyStatus>> {
		let keys = self.bob.get_agent(&self.id, agent, &Default::default()).await?.keys;
		Ok(keys.into_iter().find(|key| key.id == key_id))
	}

	async fn key_becomes(&self, agent: &AgentId, key_id: &str, state: KeyState, reason: Option<KeyRefusal>) -> Outcome {
		let told = async || {
			let key = self.key(agent, key_id).await?;
			Ok(key.is_some_and(|key| (key.state, key.reason) == (state, reason)).then_some(()))
		};
		until(&format!("the key is {state:?} {reason:?}"), 10, told).await
	}

	/// Moves the last use of a key of this agent into the past. Each replica counts as a use by everyone when it
	/// starts, so that goes back too.
	async fn was_there(&self, agent: &AgentId, seconds_ago: u64) -> Outcome {
		for (of, seconds) in [("everyone".to_owned(), 900), (format!("{}/{agent}", self.id), seconds_ago)] {
			let at = (jiff::Timestamp::now() - Duration::from_secs(seconds)).to_string();
			self.guild.edit("key_uses", &of, |doc| doc["at"] = at.into()).await?;
		}
		Ok(())
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_registers_an_agent_and_its_key_in_one_step() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, bob) = (&setup.id, &setup.bob);
	let (key_id, once) = (random(), random());
	let agent = bob.create_agent(id, &wanted(of("bob"), &key_id), &once).await?;
	assert_eq!(bob.create_agent(id, &wanted(of("bob"), &key_id), &once).await?, agent, "it can be sent again");
	let number = agent.id.as_str().trim_start_matches("agt_");
	assert_eq!((agent.runtime_id.as_str(), &*agent.external_id), (&*format!("rtm_{number}"), agent.id.as_str()));
	assert!(agent.calls_by_itself && agent.takes_work && agent.enabled);
	assert_eq!((&agent.scopes, &agent.key_ids), (&vec![Scope::WorkPerform], &vec![key_id.clone()]));
	let [key] = &agent.keys[..] else { panic!("{agent:?}") };
	assert_eq!((&key.id, key.state, key.reason), (&key_id, KeyState::Unused, None));
	// Nothing looks like a machine that is down.
	assert!(bob.list_runtimes(&Default::default()).await?.items.is_empty());
	assert!(setup.alice.list_connections(id, &PageQuery::default()).await?.items.is_empty());
	let team = setup.alice.get_team(id, &Default::default()).await?;
	assert!(team.agents[0].calls_by_itself && team.agents[0].connected && team.agents[0].runtime_name.is_empty());
	// Who has nothing to do with it does not see the key.
	let dave = client(&setup.guild.url, &setup.nyxid.person("dave"));
	setup.alice.put_member(id, "dave", &PutMember::new("Dave", Role::Member)).await?;
	let seen = dave.get_agent(id, &agent.id, &Default::default()).await?;
	assert!(seen.calls_by_itself && seen.keys.is_empty() && seen.key_ids.is_empty());

	assert_eq!(
		code(bob.create_agent(id, &wanted(of("bob"), &key_id), &random()).await),
		Some(ErrorCode::AlreadyExists)
	);
	let (secret, _) = setup.nyxid.agent_key("bob");
	assert_eq!(
		code(bob.create_agent(id, &wanted(of("bob"), &secret), &random()).await),
		Some(ErrorCode::InvalidRequest)
	);
	let own = client(&setup.guild.url, &setup.nyxid.agent_key("bob").0);
	assert_eq!(code(own.create_agent(id, &wanted(of("bob"), "k"), &random()).await), Some(ErrorCode::PersonRequired));
	// Each person registers their own, and an admin also those of the workspace.
	for (who, owner, allowed) in [
		(bob, of("carol"), false),
		(&setup.carol, of("bob"), false),
		(&setup.alice, of("bob"), false),
		(bob, NewAgentOwner::Workspace, false),
		(&setup.carol, NewAgentOwner::Workspace, true),
	] {
		let made = who.create_agent(id, &wanted(owner.clone(), &random()), &random()).await;
		assert_eq!(made.as_ref().err().and_then(Error::code), (!allowed).then_some(ErrorCode::Forbidden), "{owner:?}");
	}
	// More than `work_perform` comes from an admin, as with a runtime.
	for (who, name, scopes, refused) in [
		(bob, "bob", vec![Scope::WorkCreate], Some(ErrorCode::Forbidden)),
		(bob, "bob", vec![Scope::WorkPerform], None),
		(&setup.carol, "carol", vec![Scope::WorkspaceRead, Scope::WorkCreate], None),
		(&setup.carol, "carol", vec![Scope::AgentsManage], Some(ErrorCode::InvalidRequest)),
	] {
		let mut body = wanted(of(name), &random());
		body.agent.scopes = Some(scopes.clone());
		let made = who.create_agent(id, &body, &random()).await;
		assert_eq!(made.as_ref().err().and_then(Error::code), refused, "{scopes:?}");
	}
	check_records(&setup.guild).await?;
	setup.guild.clean().await
}

/// Issue #286. The session has its key and the id of the workspace, and nobody tells it anything else.
#[tokio::test(flavor = "multi_thread")]
async fn it_finds_itself_and_its_owner_among_the_agents() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, alice) = (&setup.id, &setup.alice);
	let new = async |owner: &str, by: &Client| {
		by.create_agent(id, &wanted(of(owner), &setup.nyxid.agent_key(owner).1), &random()).await
	};
	new("alice", alice).await?;
	new("bob", &setup.bob).await?;
	let (agent, key_id, own) = setup.session().await?;
	new("bob", &setup.bob).await?;

	let mut page = AgentQuery { limit: Some(3), ..Default::default() };
	let mut agents = vec![];
	loop {
		let found = own[0].list_agents(id, &page).await?;
		agents.extend(found.items);
		page.cursor = found.next_cursor;
		if page.cursor.is_none() {
			break;
		}
	}
	assert_eq!(agents.len(), 4);
	agents.retain(|agent| !agent.key_ids.is_empty());
	let [me] = &agents[..] else { panic!("{agents:?}") };
	assert_eq!((&me.id, &me.key_ids, &me.owner), (&agent.id, &vec![key_id], &agent.owner));
	let AgentOwner::Member(owner) = &me.owner else { panic!("{me:?}") };
	let members = own[0].list_members(id, &PageQuery::default()).await?.items;
	assert_eq!(members.iter().find(|member| member.id == *owner).map(|member| &*member.subject), Some("bob"));
	assert_eq!(own[0].get_agent(id, &me.id, &Default::default()).await?.owner, me.owner);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopping_replica_remembers_the_first_use_of_a_key() -> Outcome {
	let mut setup = Setup::new(2).await?;
	let (agent, key_id, own) = setup.session().await?;
	setup.guild.replicas[0].stop().await?;
	tokio::time::sleep(Duration::from_secs(6)).await;
	own[0].get_workspace(&setup.id).await?;
	until("the replica stops", 20, async || Ok(setup.guild.replicas[0].ended().then_some(()))).await?;
	assert_eq!(setup.key(&agent.id, &key_id).await?.unwrap().state, KeyState::Works);
	assert_eq!(setup.obstacles(&agent.id).await?, (vec![], false));
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn it_gets_work_once_something_comes_with_its_key() -> Outcome {
	let setup = Setup::new(2).await?;
	let (id, bob) = (&setup.id, &setup.bob);
	let (agent, key_id, own) = setup.session().await?;
	let (task, nobody) = (setup.task(&agent), (vec![StartObstacle::NotListening], true));
	assert_eq!(setup.obstacles(&agent.id).await?, nobody);
	assert_eq!(code(bob.create_work_item(id, &task, &random()).await), Some(ErrorCode::InvalidState));
	let mine = bob.create_work_item(id, &CreateWorkItem { assignee: None, ..task.clone() }, &random()).await?;
	let to_it = Assign { assignee: task.assignee.clone(), note: String::new() };
	assert_eq!(code(bob.assign_work_item(id, &mine.id, &to_it, &random()).await), Some(ErrorCode::InvalidState));

	// The first call says at once that the key works, and that somebody is there.
	let mut events = bob.stream_events(id, &StreamQuery::default()).await?;
	own[0].get_workspace(id).await?;
	loop {
		let event = next(&mut events, 10).await?.ok_or("the stream ended")?;
		if let EventBody::AgentUpdated(changed) = event.body {
			assert_eq!((&changed.change.id, &changed.change.fields[..]), (&agent.id, &["keys".to_owned()][..]));
			break;
		}
	}
	setup.key_becomes(&agent.id, &key_id, KeyState::Works, None).await?;
	let there = async || Ok((setup.obstacles(&agent.id).await? == (vec![], false)).then_some(()));
	until("work can go to it", 10, there).await?;
	let since = setup.key(&agent.id, &key_id).await?;
	let item = bob.create_work_item(id, &task, &random()).await?;
	let held = Held::from(&own[1].claim_work_item(id, &item.id, &claim(None), &random()).await?);
	bob.assign_work_item(id, &mine.id, &to_it, &random()).await?;

	// Nothing came for longer than a stream needs to come back.
	setup.was_there(&agent.id, 200).await?;
	assert_eq!(setup.obstacles(&agent.id).await?, nobody);
	assert_eq!(code(bob.create_work_item(id, &task, &random()).await), Some(ErrorCode::InvalidState));
	// A question can wait for it. So can what it has already.
	let question = json!({ "text": "How far is it?", "to": { "type": "agent", "id": agent.id } });
	bob.create_ask(id, &mine.id, &serde_json::from_value(question)?, &random()).await?;
	assert_eq!(bob.get_work_item(id, item.id.as_str()).await?.status, Status::Working);
	setup.was_there(&agent.id, 150).await?;
	assert_eq!(setup.obstacles(&agent.id).await?, (vec![], false));

	// It gives work to itself, although nobody else could at that moment.
	setup.was_there(&agent.id, 200).await?;
	let part = CreateWorkItem { parent_id: Some(item.id.clone()), ..task.clone() };
	own[1].during(&held).create_work_item(id, &part, &random()).await?;
	until("it is there again", 90, there).await?;
	assert_eq!(setup.key(&agent.id, &key_id).await?, since, "one that works goes on doing so");
	check_records(&setup.guild).await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_chooses_while_the_leader_does_not_listen() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, alice) = (&setup.id, &setup.alice);
	let (key, key_id) = setup.nyxid.agent_key("bob");
	let mut leader = wanted(of("bob"), &key_id);
	leader.agent.access = Some(AgentAccess::Workspace);
	let leader = Party::Agent(setup.bob.create_agent(id, &leader, &random()).await?.id);
	let team = json!({ "name": "Test", "leader": leader, "members": [leader], "routing": "leader" });
	let team = alice.create_department(id, &serde_json::from_value(team)?, &random()).await?.id;
	let task = json!({ "title": "Test", "goal": "Do", "start": true, "assignee": Assignee::from(team) });
	let asked = async || {
		let item = alice.create_work_item(id, &serde_json::from_value(task.clone())?, &random()).await?;
		let query = AskQuery { work_item_id: Some(item.id), ..Default::default() };
		let ask = alice.list_asks(id, &query).await?.items.pop().ok_or("nobody is asked")?;
		Outcome::Ok((ask.to == leader, ask.pass_reason))
	};
	assert_eq!(asked().await?, (false, Some(PassReason::Disconnected)));
	client(&setup.guild.url, &key).get_workspace(id).await?;
	until("the leader is asked", 10, async || Ok((asked().await? == (true, None)).then_some(()))).await?;
	check_records(&setup.guild).await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_says_what_became_of_each_key() -> Outcome {
	let setup = Setup::new(2).await?;
	let (id, bob) = (&setup.id, &setup.bob);
	let (agent, key_id, own) = setup.session().await?;
	own[0].get_workspace(id).await?;
	setup.key_becomes(&agent.id, &key_id, KeyState::Works, None).await?;

	// Somebody tied a key that belongs to someone else.
	let (hers, hers_id) = setup.nyxid.agent_key("carol");
	let tied = bob.put_agent_key(id, &agent.id, &hers_id).await?;
	assert_eq!(tied.keys.iter().map(|key| key.state).collect::<Vec<_>>(), [KeyState::Works, KeyState::Unused]);
	let hers = client(&setup.guild.replicas[1].url, &hers);
	assert_eq!(code(hers.get_workspace(id).await), Some(ErrorCode::Unauthenticated));
	setup.key_becomes(&agent.id, &hers_id, KeyState::Refused, Some(KeyRefusal::OtherOwner)).await?;
	bob.remove_agent_key(id, &agent.id, &hers_id).await?;
	assert_eq!(setup.key(&agent.id, &hers_id).await?, None);
	// It does not come back for a key that nobody ties any more.
	assert_eq!(code(hers.get_workspace(id).await), Some(ErrorCode::Unauthenticated));

	// NyxID says that a key has ended, and whose it was.
	let revision = bob.get_agent(id, &agent.id, &Default::default()).await?.revision;
	let told = |user: &str| json!({ "user_id": user, "key_id": key_id });
	let url = &setup.guild.replicas[1].url;
	setup.nyxid.revoke_token(&setup.nyxid.key_of(&key_id));
	assert_eq!(setup.nyxid.tell(url, "agent_key.revoked", told("bob")).await?, 204);
	setup.key_becomes(&agent.id, &key_id, KeyState::Refused, Some(KeyRefusal::Ended)).await?;
	let ended = bob.get_agent(id, &agent.id, &Default::default()).await?;
	assert!(ended.revision > revision);
	// Once is enough, and nothing changes it.
	assert_eq!(setup.nyxid.tell(url, "agent_key.rotated", told("bob")).await?, 204);
	assert_eq!(code(own[0].get_workspace(id).await), Some(ErrorCode::Unauthenticated));
	tokio::time::sleep(Duration::from_secs(3)).await;
	assert_eq!(bob.get_agent(id, &agent.id, &Default::default()).await?, ended);
	check_records(&setup.guild).await?;
	setup.guild.clean().await
}

/// For an agent of the workspace, the key belongs to whoever owns the workspace. An agent with a runtime can have a key
/// too, and one from before says nothing about it until it is used.
#[tokio::test(flavor = "multi_thread")]
async fn every_agent_with_a_key_says_it() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, alice) = (&setup.id, &setup.alice);
	let (key, key_id) = setup.nyxid.agent_key("alice");
	let shared = setup.carol.create_agent(id, &wanted(NewAgentOwner::Workspace, &key_id), &random()).await?;
	client(&setup.guild.url, &key).get_workspace(id).await?;
	let state = async |agent: &AgentId| -> Outcome<Vec<(KeyState, Option<KeyRefusal>)>> {
		let keys = alice.get_agent(id, agent, &Default::default()).await?.keys;
		Ok(keys.into_iter().map(|key| (key.state, key.reason)).collect())
	};
	let works = async |agent: &AgentId| {
		let told = async || Ok((state(agent).await? == [(KeyState::Works, None)]).then_some(()));
		until("the key works", 10, told).await
	};
	works(&shared.id).await?;
	let told = json!({ "user_id": "alice", "key_id": key_id });
	assert_eq!(setup.nyxid.tell(&setup.guild.url, "agent_key.revoked", told).await?, 204);
	let ended = async || Ok((state(&shared.id).await?[0].1 == Some(KeyRefusal::Ended)).then_some(()));
	until("the key has ended", 10, ended).await?;

	let robot = client(&setup.guild.url, &setup.nyxid.service("robot"));
	let laptop = json!({ "name": "Laptop", "principal": "robot", "delivery": { "type": "stream" } });
	let laptop = alice.create_runtime(&serde_json::from_value(laptop)?, &random()).await?.runtime.id;
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform];
	alice.put_connection(id, &laptop, &PutConnection::new(scopes)).await?;
	let agent = robot.put_agent(id, &laptop, "first", &wanted(of("alice"), "").agent).await?;
	assert!(!agent.calls_by_itself && agent.scopes.is_empty());
	let asks_for_more = PutAgent { scopes: Some(vec![Scope::WorkCreate]), ..wanted(of("alice"), "").agent };
	let refused = robot.put_agent(id, &laptop, "first", &asks_for_more).await;
	assert_eq!(code(refused), Some(ErrorCode::InvalidRequest));
	let (key, key_id) = setup.nyxid.agent_key("alice");
	alice.put_agent_key(id, &agent.id, &key_id).await?;
	let forget = |doc: &mut serde_json::Value| drop(doc["agent"].as_object_mut().unwrap().remove("keys"));
	setup.guild.edit("agents", &format!("{id}/{}", agent.id), forget).await?;
	assert_eq!(state(&agent.id).await?, []);
	client(&setup.guild.url, &key).get_workspace(id).await?;
	works(&agent.id).await?;
	check_records(&setup.guild).await?;
	setup.guild.clean().await
}

/// The key of an agent of the workspace belongs to the organization then, which is nobody's member anywhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_of_an_organization_says_it_too() -> Outcome {
	let nyxid = NyxId::start().await?;
	nyxid.allow_roles(true);
	nyxid.set_role("org", "ann", Some("admin"));
	let guild = served(&nyxid, 1).await?;
	let ann = client(&guild.url, &nyxid.person("ann"));
	let wanted_workspace = json!({ "name": "Org", "key_prefix": format!("O{}", &random().to_uppercase()[..8]),
		"owner": { "type": "organization", "id": "org" } });
	let wanted_workspace: CreateWorkspace = serde_json::from_value(wanted_workspace)?;
	// A replica finds out soon after its start that NyxID answers.
	let made = async || Ok(ann.create_workspace(&wanted_workspace, &random()).await.ok());
	let id = until("Ann creates the workspace", 30, made).await?.id;
	let (key, key_id) = nyxid.agent_key("org");
	let agent = ann.create_agent(&id, &wanted(NewAgentOwner::Workspace, &key_id), &random()).await?.id;
	client(&guild.url, &key).get_workspace(&id).await?;
	let becomes = async |state: KeyState| {
		let told = async || {
			let keys = ann.get_agent(&id, &agent, &Default::default()).await?.keys;
			Ok((keys[0].state == state).then_some(()))
		};
		until(&format!("the key is {state:?}"), 10, told).await
	};
	becomes(KeyState::Works).await?;
	let told = json!({ "user_id": "org", "key_id": key_id });
	assert_eq!(nyxid.tell(&guild.url, "agent_key.revoked", told).await?, 204);
	becomes(KeyState::Refused).await?;
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn its_owner_or_an_admin_changes_and_withdraws_it() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, bob, carol) = (&setup.id, &setup.bob, &setup.carol);
	let (agent, _, own) = setup.session().await?;
	let robot = client(&setup.guild.url, &setup.nyxid.service("robot"));
	let put = async |who: &Client, change: serde_json::Value| {
		let mut body = json!({ "name": "Session", "owner": of("bob") });
		body.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
		who.put_agent(id, &agent.runtime_id, &agent.external_id, &serde_json::from_value(body).unwrap()).await
	};
	let renamed = put(bob, json!({ "name": "Desk", "access": "workspace" })).await?;
	assert_eq!((&renamed.id, &*renamed.name, renamed.access), (&agent.id, "Desk", AgentAccess::Workspace));
	assert!(renamed.calls_by_itself && renamed.key_ids == agent.key_ids && renamed.keys == agent.keys);
	// It has no more rights than an admin gave it, and it keeps those when it asks for them again.
	let more = json!({ "scopes": ["workspace_read"] });
	assert_eq!(code(put(bob, more.clone()).await), Some(ErrorCode::Forbidden));
	let both = [Scope::WorkPerform, Scope::WorkspaceRead];
	assert_eq!(put(carol, more.clone()).await?.scopes, both);
	assert_eq!(put(bob, more).await?.scopes, both);
	own[0].list_events(id, &Default::default()).await?;
	assert_eq!(put(bob, json!({})).await?.scopes, [Scope::WorkPerform]);
	assert_eq!(code(put(carol, json!({ "owner": of("carol") })).await), Some(ErrorCode::InvalidRequest));
	let dave = client(&setup.guild.url, &setup.nyxid.person("dave"));
	setup.alice.put_member(id, "dave", &PutMember::new("Dave", Role::Member)).await?;
	for (who, refused) in [(&dave, ErrorCode::Forbidden), (&own[0], ErrorCode::PersonRequired)] {
		assert_eq!(code(put(who, json!({})).await), Some(refused));
		assert_eq!(code(who.archive_agent(id, &agent.runtime_id, &agent.external_id).await), Some(refused));
	}
	assert_eq!(code(put(&robot, json!({})).await), Some(ErrorCode::NotFound));

	bob.archive_agent(id, &agent.runtime_id, &agent.external_id).await?;
	assert_eq!(code(own[0].get_workspace(id).await), Some(ErrorCode::Forbidden));
	let removed = put(bob, json!({})).await?;
	assert_eq!(removed.state, AgentState::Archived);
	assert_eq!(code(own[0].get_workspace(id).await), Some(ErrorCode::Forbidden));
	carol.restore_agent(id, &agent.id, removed.revision, &random()).await?;
	own[0].get_workspace(id).await?;

	// A person can also archive one that calls by itself by changing its registration.
	let archived = put(bob, json!({"state":"archived"})).await?;
	assert!(archived.removed.is_some());
	let again = put(bob, json!({})).await?;
	assert_eq!(again.state, AgentState::Archived);
	carol.restore_agent(id, &agent.id, again.revision, &random()).await?;

	// With a runtime it is an agent like any other, and stays the same one.
	let laptop = json!({ "name": "Laptop", "principal": "robot", "delivery": { "type": "stream" } });
	let laptop = bob.create_runtime(&serde_json::from_value(laptop)?, &random()).await?.runtime.id;
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform];
	carol.put_connection(id, &laptop, &PutConnection::new(scopes)).await?;
	let there = MoveAgent { runtime_id: laptop.clone(), external_id: "desk".into() };
	let moved = bob.move_agent(id, &agent.id, &there, &random()).await?;
	assert_eq!((&moved.id, &moved.runtime_id, moved.calls_by_itself), (&agent.id, &laptop, false));
	assert!(moved.scopes.is_empty() && moved.key_ids == agent.key_ids);
	assert_eq!(code(put(bob, json!({})).await), Some(ErrorCode::NotFound));
	assert_eq!(setup.obstacles(&agent.id).await?, (vec![], false), "work can wait for its runtime");
	own[0].get_workspace(id).await?;
	let back = MoveAgent { runtime_id: agent.runtime_id.clone(), external_id: agent.external_id.clone() };
	assert_eq!(code(bob.move_agent(id, &agent.id, &back, &random()).await), Some(ErrorCode::InvalidRequest));
	check_records(&setup.guild).await?;
	setup.guild.clean().await
}

/// A trigger cannot be refused. Its work goes the way of work whose assignee is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_trigger_finds_somebody_else_while_nothing_listens() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, bob) = (&setup.id, &setup.bob);
	let (agent, _, own) = setup.session().await?;
	let template = json!({ "title": "Daily", "goal": "Look", "assignee": { "type": "agent", "id": agent.id } });
	let wanted = json!({ "name": "Now", "source": { "type": "webhook" }, "template": template });
	let wanted: CreateTrigger = serde_json::from_value(wanted)?;
	let made = bob.create_trigger(id, &wanted, &random()).await?;
	let secret = Secret::parse(&made.signing_secret.ok_or("a webhook has a secret")?.secret)?;
	let fire = async || -> Outcome<WorkItem> {
		let (message, at) = (random(), jiff::Timestamp::now().as_second());
		let request = reqwest::Client::new()
			.post(format!("{}/v1/hooks/{}", setup.guild.url, made.trigger.id))
			.header("content-type", "application/json")
			.header(ID_HEADER, &message)
			.header(TIMESTAMP_HEADER, at.to_string())
			.header(SIGNATURE_HEADER, secret.sign(&message, at, b"{}"))
			.body("{}");
		let fired: Firing = serde_json::from_slice(&request.send().await?.error_for_status()?.bytes().await?)?;
		let item = fired.work_item_id.ok_or("it made no work")?;
		Ok(bob.get_work_item(id, item.as_str()).await?)
	};
	assert_eq!(fire().await?.assignee, None);
	own[0].get_workspace(id).await?;
	let there = async || Ok((setup.obstacles(&agent.id).await? == (vec![], false)).then_some(()));
	until("work can go to it", 10, there).await?;
	assert_eq!(fire().await?.assignee, Some(Assignee::Agent(agent.id.clone())));
	check_records(&setup.guild).await?;
	setup.guild.clean().await
}

/// An older version leaves out what it does not know when it changes the agent.
#[tokio::test(flavor = "multi_thread")]
async fn it_is_still_the_same_after_an_older_version_changed_it() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, bob) = (&setup.id, &setup.bob);
	let (agent, key_id, own) = setup.session().await?;
	let forget = |doc: &mut serde_json::Value| {
		let agent = doc["agent"].as_object_mut().unwrap();
		for field in ["calls_by_itself", "scopes", "keys"] {
			agent.remove(field);
		}
	};
	setup.guild.edit("agents", &format!("{id}/{}", agent.id), forget).await?;
	let now = bob.get_agent(id, &agent.id, &Default::default()).await?;
	assert_eq!(now, Agent { keys: vec![], ..agent.clone() });
	own[0].get_workspace(id).await?;
	setup.key_becomes(&agent.id, &key_id, KeyState::Works, None).await?;
	check_records(&setup.guild).await?;
	setup.guild.clean().await
}
