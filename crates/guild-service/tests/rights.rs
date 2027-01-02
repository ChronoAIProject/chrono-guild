//! Who the workspace belongs to, who appoints admins, who switches things on again, and what each caller may see.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*, common::*, erasure::*, error::ErrorCode, event::*, ids::*, inbox::*, lifecycle::Status,
		operation::EventQuery, org::*, runtime::*, trigger::*, usage::*, work::*,
	},
};
use serde_json::{Value, json};
use support::*;

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

/// The field that an answer complains about.
fn wrong<T: std::fmt::Debug>(outcome: Result<T, Error>) -> String {
	match outcome {
		Err(Error::Refused(refusal)) => refusal.problem.errors.first().map_or(String::new(), |e| e.field.clone()),
		other => panic!("{other:?}"),
	}
}

fn role(role: Role) -> PutMember {
	PutMember::new("someone", role)
}

fn hands_to(role: Role, new_owner: &str) -> PutMember {
	PutMember { new_owner: Some(new_owner.into()), ..PutMember::new("someone", role) }
}

fn agent(owner: NewAgentOwner) -> PutAgent {
	let mut agent = json!({ "name": "helper", "access": "workspace" });
	agent["owner"] = json!(owner);
	serde_json::from_value(agent).unwrap()
}

struct Setup {
	guild: Guild,
	/// Alice made it, and it is hers.
	id: WorkspaceId,
	runtime: Client,
	runtime_id: RuntimeId,
}

impl Setup {
	/// The people get these roles beside Alice. A public runtime brings the agents of everyone.
	async fn new(people: &[(&str, Role)]) -> Outcome<Self> {
		let guild = Guild::start(2).await?;
		let alice = client(&guild.url, "dev-person-alice");
		let wanted = json!({ "owner": { "type": "person", "id": "alice" }, "name": "Home", "key_prefix": "HOME" });
		let id = alice.create_workspace(&serde_json::from_value(wanted)?, &random()).await?.id;
		for (name, held) in people {
			alice.put_member(&id, name, &role(*held)).await?;
		}
		let wanted = CreateRuntime {
			name: "Robots".into(),
			principal: Some("svc".into()),
			visibility: Some(RuntimeVisibility::Public),
			delivery: Delivery::Stream,
			external_id: None,
		};
		let runtime_id = alice.create_runtime(&wanted, &random()).await?.runtime.id;
		let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
		alice.put_connection(&id, &runtime_id, &scopes).await?;
		let runtime = client(&guild.url, "dev-service-svc").as_runtime(&runtime_id);
		Ok(Self { guild, id, runtime, runtime_id })
	}

	fn person(&self, name: &str) -> Client {
		client(&self.guild.url, &format!("dev-person-{name}"))
	}

	async fn agent(&self, name: &str, owner: NewAgentOwner) -> Outcome<Agent> {
		Ok(self.runtime.put_agent(&self.id, &self.runtime_id, name, &agent(owner)).await?)
	}

	async fn agent_of(&self, person: &str) -> Outcome<Agent> {
		self.agent(person, NewAgentOwner::Person(person.into())).await
	}

	async fn look(&self, agent: &Agent) -> Outcome<Agent> {
		Ok(self.runtime.get_agent(&self.id, &agent.id, &AgentQuery::default()).await?)
	}

	async fn switch(&self, who: &str, agent: &Agent, enabled: bool) -> Result<Agent, Error> {
		let now = self.runtime.get_agent(&self.id, &agent.id, &AgentQuery::default()).await?.revision;
		self.person(who).update_agent(&self.id, &agent.id, now, &UpdateAgent { enabled }, &random()).await
	}

	async fn member(&self, seen_by: &str, name: &str) -> Outcome<Member> {
		let all = self.person(seen_by).list_members(&self.id, &PageQuery::default()).await?.items;
		Ok(all.into_iter().find(|member| member.subject == name).ok_or("no such member")?)
	}

	async fn belongs_to(&self, name: &str) -> Outcome {
		assert_eq!(self.person(name).get_workspace(&self.id).await?.owner, Owner::Person(name.into()));
		Ok(())
	}

	async fn done(self) -> Outcome {
		check_records(&self.guild).await?;
		self.guild.clean().await
	}
}

fn why(off: Option<&SwitchedOff>) -> Option<(OffReason, Option<&MemberId>)> {
	off.map(|off| match &off.by {
		Some(Actor::Member(id)) => (off.reason, Some(id)),
		None | Some(Actor::System) => (off.reason, None),
		Some(other) => panic!("{other:?} did it"),
	})
}

fn off(agent: &Agent) -> Option<(OffReason, Option<&MemberId>)> {
	assert_eq!(agent.enabled, agent.switched_off.is_none(), "{agent:?}");
	why(agent.switched_off.as_ref())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_only_other_owner_gets_the_workspace_and_switches_its_agents_on() -> Outcome {
	let people = [("bob", Role::Owner), ("cara", Role::Admin), ("dan", Role::Member)];
	let setup = Setup::new(&people).await?;
	let (id, alice, bob) = (&setup.id, setup.person("alice"), setup.person("bob"));
	let house = setup.agent("house", NewAgentOwner::Workspace).await?;
	let second = setup.agent("second", NewAgentOwner::Workspace).await?;
	let (hers, his) = (setup.agent_of("alice").await?, setup.agent_of("bob").await?);
	setup.switch("alice", &second, false).await?;
	let first = setup.member("bob", "alice").await?.id;

	alice.remove_member(id, "alice").await?;
	setup.belongs_to("bob").await?;
	let (now, then) = (setup.look(&house).await?, setup.look(&second).await?);
	assert_eq!(off(&now), Some((OffReason::NewOwner, Some(&first))));
	assert_eq!(off(&then), Some((OffReason::NewOwner, Some(&first))), "it was off before, and waits for Bob too");
	assert_eq!(setup.look(&his).await?, his, "it belongs to a person");
	assert_eq!(setup.look(&hers).await?.state, AgentState::Archived);

	// Only the one who pays says yes. Nobody gets around it.
	bob.put_member(id, "eve", &role(Role::Owner)).await?;
	for name in ["cara", "eve", "dan"] {
		assert_eq!(code(setup.switch(name, &house, true).await), Some(ErrorCode::Forbidden), "{name}");
	}
	setup.switch("cara", &house, false).await?;
	setup.agent("house", NewAgentOwner::Workspace).await?;
	assert_eq!(off(&setup.look(&house).await?), Some((OffReason::NewOwner, Some(&first))));
	assert_eq!(off(&setup.switch("bob", &house, true).await?), None);
	// From here on it is an agent like any other.
	setup.switch("cara", &house, false).await?;
	setup.switch("eve", &house, true).await?;

	let events = bob.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	let told = |of: &str, field: &str| {
		events.iter().any(|event| match &event.body {
			EventBody::WorkspaceUpdated(it) => {
				it.change.id.as_str() == of && it.change.fields.iter().any(|f| f == field)
			}
			EventBody::AgentUpdated(it) => it.change.id.as_str() == of && it.change.fields.iter().any(|f| f == field),
			_ => false,
		})
	};
	assert!(told(id.as_str(), "owner"));
	assert!(told(house.id.as_str(), "enabled") && told(house.id.as_str(), "switched_off"));
	assert!(told(second.id.as_str(), "switched_off"));
	let audit = bob.list_audit(id, &PageQuery::default()).await?.items;
	let left = audit.iter().find(|record| record.operation == "removeMember").ok_or("it is not on record")?;
	assert!(left.fields.iter().any(|field| field == "owner"), "{left:?}");
	let said = audit.iter().find(|record| record.operation == "updateAgent").ok_or("it is not on record")?;
	assert_eq!(said.fields, ["enabled", "switched_off"]);
	setup.done().await
}

/// Nobody pays for what they have not agreed to, and nobody pays twice.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_agents_of_the_workspace_do_ends_with_its_owner() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Owner), ("cara", Role::Admin), ("dan", Role::Member)]).await?;
	let [alice, bob, dan] = ["alice", "bob", "dan"].map(|name| setup.person(name));
	let id = &setup.id;
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform];
	let billed = PutConnection { spend_reporter: Some(Some("costs".into())), ..PutConnection::new(scopes) };
	alice.put_connection(id, &setup.runtime_id, &billed).await?;
	let costs = client(&setup.guild.url, "dev-service-costs");
	let report = async |run: &Held, payer: &str, spend_micros: u64| {
		let on = SpendOn::Run(run.run_id.clone());
		costs.report_spend(id, &ReportSpend { on, payer: payer.into(), spend_micros }).await
	};
	let house = setup.agent("house", NewAgentOwner::Workspace).await?;
	let old = setup.agent("old", NewAgentOwner::Workspace).await?;
	setup.runtime.archive_agent(id, &setup.runtime_id, "old").await?;
	let now = alice.get_workspace(id).await?.revision;
	let coordinator = Some(Some(house.id.clone()));
	let appoint = UpdateWorkspace { coordinator, coordinator_reads_all: true, ..Default::default() };
	alice.update_workspace(id, now, &appoint, &random()).await?;
	let task = json!({ "title": "T", "goal": "G", "start": true, "assignee": { "type": "agent", "id": house.id } });
	let task: CreateWorkItem = serde_json::from_value(task)?;
	let worker = setup.runtime.as_agent(&house.id);
	let (first, second) =
		(bob.create_work_item(id, &task, &random()).await?, bob.create_work_item(id, &task, &random()).await?);
	let run = Held::from(&worker.claim_work_item(id, &first.id, &claim(None), &random()).await?);
	let question = dan
		.ask_coordinator(
			id,
			&AskCoordinator { text: "How is it going?".into(), extensions: Default::default() },
			&random(),
		)
		.await?;
	assert_eq!(question.to, Party::Agent(house.id.clone()));

	alice.remove_member(id, "alice").await?;
	assert!(worker.heartbeat_run(&run, &Heartbeat::default()).await.is_err(), "the run is over");
	let held = bob.get_work_item(id, first.id.as_str()).await?;
	assert_eq!((held.status, held.attempts), (Status::Queued, 0), "it was no attempt");
	assert!(held.holds.contains(&Hold::Capacity), "{held:?}");
	assert_eq!(bob.get_work_item(id, second.id.as_str()).await?.holds, [Hold::Capacity]);
	assert!(worker.claim_work_item(id, &second.id, &claim(None), &random()).await.is_err());
	let his = setup.member("bob", "bob").await?.id;
	let moved = dan.get_ask(id, &question.id).await?;
	assert_eq!((moved.to, moved.pass_reason), (Party::Member(his), Some(PassReason::AgentStopped)));
	// The last costs arrive after that. They are still hers.
	assert_eq!(code(report(&run, "bob", 40).await), Some(ErrorCode::NotFound));
	assert_eq!(report(&run, "alice", 50).await?.spend_micros, 50);

	// It was in the archive, so nobody has switched it off yet. It waits for Bob all the same.
	assert_eq!(code(setup.switch("cara", &old, true).await), Some(ErrorCode::Forbidden));
	setup.agent("old", NewAgentOwner::Workspace).await?;
	assert_eq!(off(&setup.look(&old).await?), Some((OffReason::NewOwner, None)));
	assert_eq!(code(setup.switch("cara", &old, true).await), Some(ErrorCode::Forbidden));
	setup.switch("bob", &old, true).await?;
	setup.runtime.archive_agent(id, &setup.runtime_id, "old").await?;
	setup.agent("old", NewAgentOwner::Workspace).await?;
	assert_eq!(off(&setup.look(&old).await?), None, "he said yes before");

	setup.switch("bob", &house, true).await?;
	let run = Held::from(&worker.claim_work_item(id, &second.id, &claim(None), &random()).await?);
	assert_eq!(code(report(&run, "alice", 60).await), Some(ErrorCode::NotFound));
	assert_eq!(report(&run, "bob", 70).await?.spend_micros, 70);
	setup.done().await
}

/// Bob does nothing at first, so nothing that begins now may cost him anything.
#[tokio::test(flavor = "multi_thread")]
async fn what_comes_after_the_change_waits_for_the_new_owner_too() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Owner), ("cara", Role::Admin), ("dan", Role::Member)]).await?;
	let [alice, bob, dan] = ["alice", "bob", "dan"].map(|name| setup.person(name));
	let id = &setup.id;
	let house = setup.agent("house", NewAgentOwner::Workspace).await?;
	let kept = setup.agent("kept", NewAgentOwner::Workspace).await?;
	setup.switch("cara", &kept, false).await?;
	setup.runtime.archive_agent(id, &setup.runtime_id, "kept").await?;
	setup.agent_of("dan").await?;
	let his = setup.member("alice", "dan").await?.id;
	let task = json!({
		"title": "T", "goal": "G", "start": true, "assignee": { "type": "member", "id": his },
		"review": { "type": "reviewer", "reviewer": { "type": "agent", "id": house.id } },
	});
	let item = bob.create_work_item(id, &serde_json::from_value(task)?, &random()).await?.id;
	alice.remove_member(id, "alice").await?;

	let waits = async |agent: Agent| -> Outcome {
		assert_eq!(off(&agent), Some((OffReason::NewOwner, None)), "{}", agent.external_id);
		assert_eq!(code(setup.switch("cara", &agent, true).await), Some(ErrorCode::Forbidden));
		Ok(())
	};
	waits(setup.agent("new", NewAgentOwner::Workspace).await?).await?;
	waits(setup.agent("dan", NewAgentOwner::Workspace).await?).await?;
	waits(setup.agent("kept", NewAgentOwner::Workspace).await?).await?;
	let archived = PutAgent { state: Some(AgentState::Archived), ..agent(NewAgentOwner::Workspace) };
	setup.runtime.put_agent(id, &setup.runtime_id, "late", &archived).await?;
	waits(setup.agent("late", NewAgentOwner::Workspace).await?).await?;

	let to_house = CreateAsk {
		to: Party::Agent(house.id.clone()),
		text: "Which way?".into(),
		choices: vec![],
		escalate_after_seconds: Some(60),
		extensions: Default::default(),
	};
	assert_eq!(code(dan.create_ask(id, &item, &to_house, &random()).await), Some(ErrorCode::InvalidState));
	let run = Held::from(&dan.claim_work_item(id, &item, &claim(None), &random()).await?);
	let done: Submit = serde_json::from_value(json!({ "result": { "summary": "Done" } }))?;
	dan.submit_run(&run, &done, &random()).await?;
	let contact = Party::Member(setup.member("bob", "bob").await?.id);
	let asks = bob.list_asks(id, &AskQuery { work_item_id: Some(item.clone()), ..Default::default() }).await?.items;
	assert_eq!(asks.len(), 1, "{asks:?}");
	for ask in asks {
		assert_eq!((&ask.to, &ask.escalated_from), (&contact, &Some(Party::Agent(house.id.clone()))), "{ask:?}");
		assert_eq!(ask.pass_reason, Some(PassReason::AgentStopped));
		assert_eq!((ask.state, ask.escalates_at), (AskState::Open, None));
	}
	let events = bob.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	for event in events {
		if let EventBody::AskCreated(ask) = &event.body {
			assert_eq!(ask.to, contact, "it would start the agent");
		}
	}

	// Dan pays for it from now on, so Bob is not asked any more.
	let given = setup.agent("house", NewAgentOwner::Person("dan".into())).await?;
	assert_eq!(off(&given), Some((OffReason::Owner, None)));
	assert_eq!(off(&setup.switch("dan", &given, true).await?), None);

	let new = setup.agent("new", NewAgentOwner::Workspace).await?;
	assert_eq!(off(&setup.switch("bob", &new, true).await?), None);
	assert_eq!(off(&setup.agent("newer", NewAgentOwner::Workspace).await?), None, "Bob has agreed");
	assert_eq!(off(&setup.look(&kept).await?), Some((OffReason::NewOwner, None)), "he said nothing about this one");
	bob.put_member(id, "cara", &role(Role::Owner)).await?;
	bob.put_member(id, "bob", &role(Role::Member)).await?;
	let last = setup.agent("last", NewAgentOwner::Workspace).await?;
	assert_eq!(off(&last), Some((OffReason::NewOwner, None)), "Cara has not agreed");
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn with_several_owners_the_next_one_has_to_be_named() -> Outcome {
	let people = [("bob", Role::Owner), ("cara", Role::Owner), ("dan", Role::Admin), ("eve", Role::Owner)];
	let setup = Setup::new(&people).await?;
	let (id, alice, bob, cara) = (&setup.id, setup.person("alice"), setup.person("bob"), setup.person("cara"));
	let (house, hers) = (setup.agent("house", NewAgentOwner::Workspace).await?, setup.agent_of("alice").await?);
	alice.remove_member(id, "eve").await?;
	let before = alice.get_workspace(id).await?;

	assert_eq!(wrong(alice.remove_member(id, "alice").await), "new_owner");
	assert_eq!(wrong(bob.remove_member(id, "alice").await), "new_owner", "someone else has to say it too");
	assert_eq!(wrong(alice.put_member(id, "alice", &role(Role::Member)).await), "/new_owner");
	for named in ["nobody", "alice", "dan", "eve"] {
		assert_eq!(wrong(alice.replace_owner(id, "alice", named).await), "new_owner", "{named}");
		let steps_down = alice.put_member(id, "alice", &hands_to(Role::Member, named)).await;
		assert_eq!(wrong(steps_down), "/new_owner", "{named}");
	}
	// Whoever does not have it cannot give it away.
	assert_eq!(wrong(bob.replace_owner(id, "bob", "cara").await), "new_owner");
	assert_eq!(wrong(bob.replace_owner(id, "dan", "cara").await), "new_owner");
	assert_eq!(wrong(alice.put_member(id, "dan", &hands_to(Role::Member, "bob")).await), "/new_owner");
	let as_she_is =
		PutMember { display_name: setup.member("bob", "alice").await?.display_name, ..hands_to(Role::Owner, "bob") };
	assert_eq!(wrong(alice.put_member(id, "alice", &as_she_is).await), "/new_owner", "she stays an owner");
	assert_eq!((alice.get_workspace(id).await?, setup.look(&house).await?), (before, house.clone()));

	// She stays and works on, so her own agent does too.
	let next = setup.member("bob", "cara").await?.id;
	let steps_down = hands_to(Role::Member, next.as_str());
	let now = alice.put_member(id, "alice", &steps_down).await?;
	assert_eq!(now.role, Role::Member);
	for who in [&alice, &cara] {
		assert_eq!(who.put_member(id, "alice", &steps_down).await?, now, "a repeat after a lost answer");
	}
	setup.belongs_to("cara").await?;
	assert_eq!(off(&setup.look(&house).await?).map(|off| off.0), Some(OffReason::NewOwner));
	assert_eq!(setup.look(&hers).await?, hers);
	assert_eq!(code(setup.switch("bob", &house, true).await), Some(ErrorCode::Forbidden));
	setup.switch("cara", &house, true).await?;

	// Bob goes, and nothing passes on.
	bob.remove_member(id, "bob").await?;
	bob.replace_owner(id, "bob", "cara").await?;
	assert_eq!(off(&setup.look(&house).await?), None);
	setup.belongs_to("cara").await?;
	assert_eq!(code(cara.remove_member(id, "cara").await), Some(ErrorCode::InvalidState), "she is the last one");
	assert_eq!(code(cara.put_member(id, "cara", &role(Role::Admin)).await), Some(ErrorCode::InvalidState));
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_switches_the_agents_of_the_workspace_off_too() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Member)]).await?;
	let house = setup.agent("house", NewAgentOwner::Workspace).await?;
	let his = setup.agent_of("bob").await?;
	let wanted = json!({ "workspace_id": setup.id, "member": "alice", "new_owner": "bob" });
	let wanted: CreateErasure = serde_json::from_value(wanted)?;
	setup.person("root").create_erasure(&wanted, &random()).await?;
	setup.belongs_to("bob").await?;
	assert_eq!(off(&setup.look(&house).await?).map(|off| off.0), Some(OffReason::NewOwner));
	assert_eq!(setup.look(&his).await?, his);
	assert_eq!(off(&setup.switch("bob", &house, true).await?), None);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_switched_something_off_switches_it_on_again() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Member), ("cara", Role::Admin)]).await?;
	let (id, alice, bob, cara) = (&setup.id, setup.person("alice"), setup.person("bob"), setup.person("cara"));
	let (his, hers) = (setup.agent_of("bob").await?, setup.agent_of("cara").await?);
	let [b, c] = [setup.member("bob", "bob").await?.id, setup.member("bob", "cara").await?.id];

	assert_eq!(off(&setup.switch("bob", &his, false).await?), Some((OffReason::Owner, Some(&b))));
	assert_eq!(off(&setup.switch("bob", &his, true).await?), None);
	setup.switch("bob", &his, false).await?;
	assert_eq!(code(setup.switch("alice", &his, true).await), Some(ErrorCode::Forbidden), "he would pay for it");
	// It is off already, and from now on both of them have to say it.
	assert_eq!(off(&setup.switch("cara", &his, false).await?), Some((OffReason::Admin, Some(&c))));
	assert_eq!(code(setup.switch("bob", &his, true).await), Some(ErrorCode::Forbidden));
	assert_eq!(off(&setup.switch("bob", &his, false).await?), Some((OffReason::Admin, Some(&c))));
	setup.agent_of("bob").await?;
	assert_eq!(off(&setup.look(&his).await?), Some((OffReason::Admin, Some(&c))), "registered again");
	for _ in 0..2 {
		assert_eq!(off(&setup.look(&his).await?), Some((OffReason::Admin, Some(&c))));
		// An admin takes back what an admin said. What Bob said is still there.
		assert_eq!(off(&setup.switch("alice", &his, true).await?), Some((OffReason::Owner, Some(&b))));
		assert_eq!(code(setup.switch("alice", &his, true).await), Some(ErrorCode::Forbidden));
		assert_eq!(off(&setup.switch("bob", &his, true).await?), None);
		// The other way round it is the same.
		assert_eq!(off(&setup.switch("cara", &his, false).await?), Some((OffReason::Admin, Some(&c))));
		assert_eq!(off(&setup.switch("bob", &his, false).await?), Some((OffReason::Admin, Some(&c))));
	}
	assert_eq!(off(&setup.switch("cara", &hers, false).await?), Some((OffReason::Owner, Some(&c))), "her own");
	assert_eq!(code(setup.switch("alice", &hers, true).await), Some(ErrorCode::Forbidden));
	assert_eq!(off(&setup.switch("cara", &hers, true).await?), None);
	let ours = setup.agent("house", NewAgentOwner::Workspace).await?;
	assert_eq!(off(&setup.switch("cara", &ours, false).await?), Some((OffReason::Admin, Some(&c))));
	assert_eq!(off(&setup.switch("alice", &ours, true).await?), None, "any admin can");

	let wanted = json!({ "name": "Daily", "source": { "type": "webhook" }, "template": { "title": "T", "goal": "G" } });
	let wanted: CreateTrigger = serde_json::from_value(wanted)?;
	let trigger = bob.create_trigger(id, &wanted, &random()).await?.trigger;
	assert_eq!(trigger.switched_off, None);
	let set = async |who: &Client, change: Value| -> Result<Trigger, Error> {
		let now = alice.get_trigger(id, &trigger.id).await?.revision;
		who.update_trigger(id, &trigger.id, now, &serde_json::from_value(change).unwrap(), &random()).await
	};
	let reason = |trigger: &Trigger| {
		assert_eq!(trigger.enabled, trigger.switched_off.is_none(), "{trigger:?}");
		why(trigger.switched_off.as_ref()).map(|(reason, by)| (reason, by.cloned()))
	};
	let (on, none) = (json!({ "enabled": true }), json!({ "enabled": false }));
	assert_eq!(reason(&set(&bob, none.clone()).await?), Some((OffReason::Owner, Some(b.clone()))));
	assert_eq!(code(set(&cara, on.clone()).await), Some(ErrorCode::Forbidden), "it would act for him");
	let renamed = set(&cara, json!({ "name": "Hourly" })).await?;
	assert_eq!((renamed.name.as_str(), reason(&renamed)), ("Hourly", Some((OffReason::Owner, Some(b.clone())))));
	assert_eq!(reason(&set(&cara, none.clone()).await?), Some((OffReason::Admin, Some(c.clone()))));
	assert_eq!(reason(&set(&cara, on.clone()).await?), Some((OffReason::Owner, Some(b))));
	assert_eq!(reason(&set(&bob, on.clone()).await?), None);
	assert_eq!(reason(&set(&cara, none.clone()).await?), Some((OffReason::Admin, Some(c.clone()))));
	assert_eq!(code(set(&bob, on.clone()).await), Some(ErrorCode::Forbidden));
	let renamed = set(&bob, json!({ "name": "Weekly" })).await?;
	assert_eq!((renamed.name.as_str(), reason(&renamed)), ("Weekly", Some((OffReason::Admin, Some(c)))));
	assert_eq!(reason(&set(&cara, on.clone()).await?), None);

	// It stops when Bob may give no work any more, and Alice caused that.
	alice.remove_member(id, "bob").await?;
	let a = setup.member("alice", "alice").await?.id;
	assert_eq!(reason(&alice.get_trigger(id, &trigger.id).await?), Some((OffReason::OriginatorGone, Some(a))));
	assert_eq!(code(set(&cara, on.clone()).await), Some(ErrorCode::InvalidState));
	alice.put_member(id, "bob", &role(Role::Member)).await?;
	assert_eq!(reason(&set(&cara, on.clone()).await?), None);
	setup.done().await
}

/// What somebody said about an agent is not lost while it belongs to the workspace.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_admin_said_outlives_a_change_of_the_owner() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Owner), ("cara", Role::Admin), ("dan", Role::Member)]).await?;
	let his = setup.agent_of("dan").await?;
	setup.switch("cara", &his, false).await?;
	let c = setup.member("bob", "cara").await?.id;
	setup.person("alice").remove_member(&setup.id, "alice").await?;
	let ours = setup.agent("dan", NewAgentOwner::Workspace).await?;
	assert_eq!(off(&ours), Some((OffReason::NewOwner, None)));
	let his = setup.agent_of("dan").await?;
	assert_eq!(off(&his), Some((OffReason::Admin, Some(&c))));
	assert_eq!(code(setup.switch("dan", &his, true).await), Some(ErrorCode::Forbidden));
	assert_eq!(off(&setup.switch("cara", &his, true).await?), None);
	setup.done().await
}

/// Nobody writes to an archived agent when the workspace changes hands, but it shows and does what follows.
#[tokio::test(flavor = "multi_thread")]
async fn an_archived_agent_waits_for_a_yes_of_its_own() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Owner), ("cara", Role::Admin)]).await?;
	let (id, bob) = (&setup.id, setup.person("bob"));
	let house = setup.agent("house", NewAgentOwner::Workspace).await?;
	let (one, two) =
		(setup.agent("one", NewAgentOwner::Workspace).await?, setup.agent("two", NewAgentOwner::Workspace).await?);
	for name in ["one", "two"] {
		setup.runtime.archive_agent(id, &setup.runtime_id, name).await?;
	}
	let before = setup.look(&one).await?;
	assert_eq!((before.state, off(&before)), (AgentState::Archived, None));
	setup.person("alice").remove_member(id, "alice").await?;

	let waits = Some((OffReason::NewOwner, None));
	let now = setup.look(&one).await?;
	assert_eq!((now.state, off(&now)), (AgentState::Archived, waits));
	assert!(now.revision > before.revision && now.updated_at > before.updated_at, "{now:?}");
	let listed = bob.list_agents(id, &AgentQuery { limit: Some(200), ..Default::default() }).await?.items;
	assert_eq!(listed.iter().find(|agent| agent.id == one.id), Some(&now));
	assert_eq!(code(setup.switch("cara", &two, true).await), Some(ErrorCode::Forbidden));
	let yes = setup.switch("bob", &two, true).await?;
	assert_eq!((yes.state, off(&yes)), (AgentState::Archived, None));
	assert_eq!(setup.look(&two).await?, yes);

	assert_eq!(off(&setup.agent("two", NewAgentOwner::Workspace).await?), None, "he said yes to this one");
	assert_eq!(off(&setup.agent("three", NewAgentOwner::Workspace).await?), None, "and so to every new one");
	assert_eq!(off(&setup.agent("one", NewAgentOwner::Workspace).await?), waits, "but not to this one");
	assert_eq!(off(&setup.switch("bob", &one, true).await?), None);
	assert_eq!(off(&setup.switch("bob", &house, true).await?), None);
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_steps_down_can_ask_again() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Owner), ("cara", Role::Admin), ("dan", Role::Admin)]).await?;
	let id = &setup.id;
	let steps = [("alice", hands_to(Role::Member, "bob")), ("cara", role(Role::Member)), ("dan", role(Role::Viewer))];
	for (name, wanted) in steps {
		let person = setup.person(name);
		let now = person.put_member(id, name, &wanted).await?;
		assert_eq!(now.role, wanted.role);
		assert_eq!(person.put_member(id, name, &wanted).await?, now, "{name}");
		// That is all they can do with it.
		for other in [role(Role::Admin), PutMember::new("New", wanted.role)] {
			assert_eq!(code(person.put_member(id, name, &other).await), Some(ErrorCode::Forbidden), "{name}");
		}
		let bob = PutMember { display_name: setup.member("bob", "bob").await?.display_name, ..role(Role::Owner) };
		assert_eq!(code(person.put_member(id, "bob", &bob).await), Some(ErrorCode::Forbidden), "{name}");
	}
	setup.done().await
}

fn question(to: Party) -> CreateAsk {
	CreateAsk {
		to,
		text: "Which way?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	}
}

/// The escalation contact has to be someone who can do something about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_contact_who_gets_a_lower_role_is_replaced() -> Outcome {
	let people = [("bob", Role::Owner), ("cara", Role::Admin), ("dan", Role::Member), ("eve", Role::Member)];
	let setup = Setup::new(&people).await?;
	let id = &setup.id;
	let [alice, bob, cara, dan] = ["alice", "bob", "cara", "dan"].map(|name| setup.person(name));
	let ids = bob.list_members(id, &PageQuery::default()).await?.items;
	let of = |name: &str| ids.iter().find(|member| member.subject == name).unwrap().id.clone();
	let task = json!({ "title": "T", "goal": "G" });
	let item = dan.create_work_item(id, &serde_json::from_value(task)?, &random()).await?.id;
	let contact = async || Outcome::Ok(bob.get_workspace(id).await?.escalation_contact);
	assert_eq!(contact().await?, of("alice"));
	let asked = dan.create_ask(id, &item, &question(Party::Member(of("alice"))), &random()).await?;
	let to_eve = dan.create_ask(id, &item, &question(Party::Member(of("eve"))), &random()).await?;

	// As a member she can still answer. As a viewer she is out, and the workspace has a new owner.
	alice.put_member(id, "alice", &hands_to(Role::Member, "bob")).await?;
	assert_eq!((contact().await?, dan.get_ask(id, &asked.id).await?.to), (of("alice"), asked.to.clone()));
	cara.put_member(id, "alice", &role(Role::Viewer)).await?;
	assert_eq!(contact().await?, of("cara"), "she did it, and can answer");
	let moved = dan.get_ask(id, &asked.id).await?;
	assert_eq!((&moved.to, moved.state), (&Party::Member(of("cara")), AskState::Open));
	assert_eq!((moved.escalated_from, moved.pass_reason), (Some(asked.to), Some(PassReason::Gone)));

	// Whoever does it alone leaves it to an owner.
	cara.put_member(id, "cara", &role(Role::Viewer)).await?;
	assert_eq!(contact().await?, of("bob"));
	assert_eq!(dan.get_ask(id, &asked.id).await?.to, Party::Member(of("bob")));
	assert_eq!(dan.get_ask(id, &to_eve.id).await?.to, to_eve.to, "nothing changed for her");
	let answer: AnswerAsk = serde_json::from_value(json!({ "answer": { "kind": "question", "text": "left" } }))?;
	assert_eq!(bob.answer_ask(id, &asked.id, &answer, &random()).await?.state, AskState::Answered);
	setup.done().await
}

/// Neither the new owner of the workspace, who has to switch it on, nor anybody else.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_asks_an_agent_that_waits_for_a_new_owner() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Owner), ("dan", Role::Member)]).await?;
	let (id, bob, dan) = (&setup.id, setup.person("bob"), setup.person("dan"));
	let house = setup.agent("house", NewAgentOwner::Workspace).await?;
	let task = json!({ "title": "T", "goal": "G" });
	let item = bob.create_work_item(id, &serde_json::from_value(task)?, &random()).await?.id;
	setup.person("alice").remove_member(id, "alice").await?;
	let ask = question(Party::Agent(house.id.clone()));
	for person in [&bob, &dan] {
		assert_eq!(code(person.create_ask(id, &item, &ask, &random()).await), Some(ErrorCode::InvalidState));
	}
	setup.switch("bob", &house, true).await?;
	assert_eq!(dan.create_ask(id, &item, &ask, &random()).await?.to, ask.to);
	setup.done().await
}

/// An agent that a person switched off may finish the answer that it had begun. That ends when its runs would end.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_had_begun_ends_with_the_runs_of_the_agent() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Owner), ("cara", Role::Admin), ("dan", Role::Member)]).await?;
	let (id, bob, cara) = (&setup.id, setup.person("bob"), setup.person("cara"));
	let (house, his) = (setup.agent("house", NewAgentOwner::Workspace).await?, setup.agent_of("dan").await?);
	let later = setup.agent("later", NewAgentOwner::Workspace).await?;
	let task = json!({ "title": "T", "goal": "G" });
	let item = bob.create_work_item(id, &serde_json::from_value(task)?, &random()).await?.id;
	let mut asked = vec![];
	for agent in [&house, &his, &later, &house, &his] {
		asked.push((agent, cara.create_ask(id, &item, &question(Party::Agent(agent.id.clone())), &random()).await?));
	}
	let answer = async |(agent, ask): &(&Agent, Ask)| {
		let answer = AnswerAsk { answer: Answer::Question { text: "Left".into(), note: None }, usage: None };
		setup.runtime.as_agent(&agent.id).answer_ask_at(id, &ask.id, ask.revision, &answer, &random()).await
	};
	for agent in [&house, &his] {
		setup.switch("cara", agent, false).await?;
	}
	for ask in &asked[3..] {
		assert_eq!(answer(ask).await?.state, AskState::Answered);
	}
	cara.put_member(id, "dan", &role(Role::Viewer)).await?;
	setup.person("alice").remove_member(id, "alice").await?;
	for ask in &asked[..3] {
		assert_eq!(code(answer(ask).await), Some(ErrorCode::Forbidden), "{}", ask.0.external_id);
		let now = bob.get_ask(id, &ask.1.id).await?;
		assert_eq!(now.to, Party::Member(setup.member("bob", "bob").await?.id));
		assert_eq!(now.state, AskState::Open);
	}
	setup.done().await
}

/// What the records say about an owner who goes, and about a trigger that is there no more.
#[tokio::test(flavor = "multi_thread")]
async fn the_records_name_what_really_changed() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Owner), ("cara", Role::Admin)]).await?;
	let id = &setup.id;
	let [alice, bob, cara] = ["alice", "bob", "cara"].map(|name| setup.person(name));
	let wanted = json!({ "name": "Daily", "source": { "type": "webhook" }, "template": { "title": "T", "goal": "G" } });
	let trigger = cara.create_trigger(id, &serde_json::from_value(wanted)?, &random()).await?.trigger.id;
	for _ in 0..2 {
		bob.delete_trigger(id, &trigger).await?;
	}
	let ids = bob.list_members(id, &PageQuery::default()).await?.items;
	let of = |name: &str| ids.iter().find(|member| member.subject == name).unwrap().id.clone();
	alice.put_member(id, "alice", &hands_to(Role::Member, "bob")).await?;
	bob.put_member(id, "alice", &role(Role::Owner)).await?;
	bob.replace_owner(id, "bob", "alice").await?;

	let audit = alice.list_audit(id, &PageQuery { limit: Some(200), cursor: None }).await?.items;
	let deleted = audit.iter().filter(|record| record.operation == "deleteTrigger");
	let mut deleted: Vec<_> = deleted.map(|record| record.fields.clone()).collect();
	deleted.sort();
	assert_eq!(deleted, [vec![], vec!["deleted".to_owned()]], "only one of them removed it");
	let mut changes: Vec<_> = audit.iter().filter_map(|record| Some((record, record.owner_change.clone()?))).collect();
	changes.sort_by_key(|(record, _)| record.at);
	let expected = [("putMember", "alice", "bob"), ("removeMember", "bob", "alice")];
	assert_eq!(changes.len(), expected.len(), "{changes:?}");
	for ((record, change), (operation, from, to)) in changes.iter().zip(expected) {
		let (from_member_id, to_member_id) = (of(from), of(to));
		let expected = OwnerChange { workspace_id: id.clone(), erasure_id: None, from_member_id, to_member_id };
		assert_eq!((record.operation.as_str(), change), (operation, &expected));
		assert!(record.fields.iter().any(|field| field == "owner"), "{record:?}");
	}
	// An older version of Guild can read these records only if this has an erasure in it.
	let stored = setup.guild.all("audit").await?;
	assert!(stored.iter().any(|doc| doc["owner_change"].is_object()), "{stored:?}");
	assert!(stored.iter().all(|doc| doc["record"]["owner_change"].is_null()), "{stored:?}");
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_needs_the_member_role_again_to_repeat_a_change() -> Outcome {
	let setup = Setup::new(&[("dan", Role::Member)]).await?;
	let (id, alice, dan) = (&setup.id, setup.person("alice"), setup.person("dan"));
	let plan = serde_json::from_value(json!({ "title": "First", "goal": "G" }))?;
	let item = dan.create_work_item(id, &plan, &random()).await?;
	let title = UpdateWorkItem { title: Some("Second".into()), ..Default::default() };
	let note = SendGuidance { text: "Check the size".into(), to: Recipient::Worker, restart: false };
	let (edit_key, send_key) = (random(), random());
	let edit = async || dan.update_work_item(id, &item.id, item.revision, &title, &edit_key).await;
	let send = async || dan.send_guidance(id, &item.id, &note, &send_key).await;
	let (edited, sent) = (edit().await?, send().await?);

	alice.put_member(id, "dan", &role(Role::Viewer)).await?;
	assert_eq!(code(edit().await), Some(ErrorCode::Forbidden));
	assert_eq!(code(send().await), Some(ErrorCode::Forbidden));
	alice.put_member(id, "dan", &role(Role::Member)).await?;
	assert_eq!(edit().await?, edited);
	assert_eq!(send().await?, sent);
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_leader_and_admin_can_plan_work_after_its_author_becomes_a_viewer() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Admin), ("dan", Role::Member)]).await?;
	let (id, bob, dan) = (&setup.id, setup.person("bob"), setup.person("dan"));
	let (lead, agent) = (setup.agent_of("bob").await?, setup.agent_of("alice").await?);
	let to = |agent: &Agent| Party::Agent(agent.id.clone());
	let team = json!({ "name": "Desk", "leader": to(&lead), "members": [to(&agent)], "routing": "open" });
	let team = bob.create_department(id, &serde_json::from_value(team)?, &random()).await?;
	let plan = json!({ "title": "T", "goal": "G", "department_id": team.id, "assignee": to(&agent), "start": true });
	let item = dan.create_work_item(id, &serde_json::from_value(plan)?, &random()).await?.id;
	let ask = dan.create_ask(id, &item, &question(to(&lead)), &random()).await?;
	let worker = setup.runtime.as_agent(&agent.id);
	let run = Held::from(&worker.claim_work_item(id, &item, &claim(None), &random()).await?);
	bob.put_member(id, "dan", &role(Role::Viewer)).await?;

	let resume = Resume { run_id: Some(run.run_id.clone()), note: String::new() };
	let note = SendGuidance { text: "Try again".into(), to: Recipient::Worker, restart: true };
	assert_eq!(code(dan.cancel_ask(id, &ask.id, &random()).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(dan.resume_work_item(id, &item, &resume, &random()).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(dan.send_guidance(id, &item, &note, &random()).await), Some(ErrorCode::Forbidden));
	worker.heartbeat_run(&run, &Heartbeat::default()).await?;
	assert_eq!(bob.cancel_ask(id, &ask.id, &random()).await?.state, AskState::Canceled);

	let leader = setup.runtime.as_agent(&lead.id);
	let now = dan.get_work_item(id, item.as_str()).await?;
	let title = UpdateWorkItem { title: Some("Next".into()), ..Default::default() };
	let edited = leader.update_work_item(id, &item, now.revision, &title, &random()).await?;
	let change = UpdateWorkItem { title: Some("Last".into()), ..Default::default() };
	bob.update_work_item(id, &item, edited.revision, &change, &random()).await?;
	worker.heartbeat_run(&run, &Heartbeat::default()).await?;
	bob.send_guidance(id, &item, &note, &random()).await?;
	assert_eq!(code(worker.heartbeat_run(&run, &Heartbeat::default()).await), Some(ErrorCode::StaleFence));
	let cancel = Close { outcome: CloseAs::Canceled, reason: "Done".into() };
	assert_eq!(bob.close_work_item(id, &item, &cancel, &random()).await?.status, Status::Canceled);
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_holding_a_run_can_still_reply_to_the_requester() -> Outcome {
	let setup = Setup::new(&[("dan", Role::Member)]).await?;
	let (id, alice, dan) = (&setup.id, setup.person("alice"), setup.person("dan"));
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	alice.put_connection(id, &setup.runtime_id, &scopes).await?;
	let agent = setup.agent_of("alice").await?;
	let requester = setup.runtime.as_agent(&agent.id);
	let assignee = Party::Member(setup.member("alice", "dan").await?.id);
	let plan = json!({ "title": "T", "goal": "G", "start": true, "assignee": assignee });
	let item = requester.create_work_item(id, &serde_json::from_value(plan)?, &random()).await?.id;
	let run = Held::from(&dan.claim_work_item(id, &item, &claim(None), &random()).await?);
	alice.put_member(id, "dan", &role(Role::Viewer)).await?;
	let note = SendGuidance { text: "Almost done".into(), to: Recipient::Requester, restart: false };
	let key = random();
	let sent = dan.send_guidance(id, &item, &note, &key).await?;
	assert_eq!(sent.guidance.to, Some(agent.id));
	assert_eq!(dan.send_guidance(id, &item, &note, &key).await?, sent);
	dan.heartbeat_run(&run, &Heartbeat::default()).await?;
	setup.done().await
}

/// Dan may only read now, and so his agent stops. Nobody switched it off, so nobody has to switch it on.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_of_a_viewer_does_nothing_until_they_work_here_again() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Admin), ("dan", Role::Member)]).await?;
	let (id, alice, bob) = (&setup.id, setup.person("alice"), setup.person("bob"));
	let (his, other) = (setup.agent_of("dan").await?, setup.agent_of("bob").await?);
	let to = |agent: &Agent| json!({ "type": "agent", "id": agent.id });
	let make = async |more: Value| -> Result<WorkItem, Error> {
		let mut task = json!({ "title": "T", "goal": "G", "start": true });
		task.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
		bob.create_work_item(id, &serde_json::from_value(task).unwrap(), &random()).await
	};
	let department = async |name: &str, leads: &Agent| -> Result<Department, Error> {
		let wanted = json!({ "name": name, "leader": to(leads), "members": [to(&his), to(&other)], "routing": "open" });
		bob.create_department(id, &serde_json::from_value(wanted).unwrap(), &random()).await
	};
	let team = department("Research", &other).await?;
	let mine = async |more: Value| make(more).await.map(|item| item.id);
	let (first, second) = (mine(json!({ "assignee": to(&his) })).await?, mine(json!({ "assignee": to(&his) })).await?);
	let worker = setup.runtime.as_agent(&his.id);
	let run = Held::from(&worker.claim_work_item(id, &first, &claim(None), &random()).await?);
	let asked = bob.create_ask(id, &first, &question(Party::Agent(his.id.clone())), &random()).await?;
	let before = setup.look(&his).await?;

	alice.put_member(id, "dan", &role(Role::Viewer)).await?;
	assert_eq!(code(worker.heartbeat_run(&run, &Heartbeat::default()).await), Some(ErrorCode::StaleFence));
	for item in [&first, &second] {
		let now = bob.get_work_item(id, item.as_str()).await?;
		assert_eq!((now.status, now.attempts), (Status::Queued, 0), "it was no attempt");
		assert!(now.holds.contains(&Hold::Capacity), "{now:?}");
		assert_eq!(now.assignee, Some(Assignee::Agent(his.id.clone())), "it waits for this agent");
		let claimed = worker.claim_work_item(id, item, &claim(None), &random()).await;
		assert_eq!(code(claimed), Some(ErrorCode::Forbidden));
	}
	let contact = Party::Member(bob.get_workspace(id).await?.escalation_contact);
	let moved = bob.get_ask(id, &asked.id).await?;
	assert_eq!((moved.to, moved.pass_reason), (contact, Some(PassReason::AgentStopped)));
	let now = setup.look(&his).await?;
	assert_eq!((now.enabled, now.switched_off, now.active_runs), (true, None, 0));

	// Nobody can choose it, and everyone hears so before.
	let about = AgentQuery { may_start_for: Some(StartFor::New), ..Default::default() };
	let told = bob.get_agent(id, &his.id, &about).await?.may_start.ok_or("it says nothing")?;
	assert_eq!((told.allowed, told.obstacles), (false, vec![StartObstacle::Owner]));
	assert!(bob.get_agent(id, &other.id, &about).await?.may_start.ok_or("it says nothing")?.allowed);
	assert_eq!(wrong(make(json!({ "assignee": to(&his) })).await), "/assignee/id");
	let review = json!({ "review": { "type": "reviewer", "reviewer": to(&his) } });
	assert_eq!(wrong(make(review).await), "/review/reviewer/id");
	assert_eq!(wrong(bob.create_ask(id, &first, &question(asked.to.clone()), &random()).await), "/to/id");
	assert_eq!(wrong(department("Design", &his).await), "/leader/id");
	assert_eq!(wrong(department("Design", &other).await), "/members/0/id");
	let coordinator = Some(Some(his.id.clone()));
	let appoint = UpdateWorkspace { coordinator, coordinator_reads_all: true, ..Default::default() };
	let revision = alice.get_workspace(id).await?.revision;
	assert_eq!(wrong(alice.update_workspace(id, revision, &appoint, &random()).await), "/coordinator");
	let open = mine(json!({ "assignee": { "type": "department", "id": team.id } })).await?;
	let offered = async || {
		let events = EventQuery { work_item_id: Some(open.clone()), limit: Some(200), ..Default::default() };
		let events = bob.list_events(id, &events).await?.items.into_iter();
		let offers = events.filter_map(|event| match event.body {
			EventBody::WorkItemOffered(offer) => Some(offer.candidates),
			_ => None,
		});
		Outcome::Ok(offers.collect::<Vec<_>>())
	};
	assert_eq!(offered().await?, [[Party::Agent(other.id.clone())]]);
	// Its runtime keeps it up to date meanwhile.
	assert!(setup.agent_of("dan").await?.enabled);

	alice.put_member(id, "dan", &role(Role::Member)).await?;
	assert!(offered().await?.last().ok_or("no offer")?.contains(&Party::Agent(his.id.clone())));
	assert_eq!(bob.get_work_item(id, second.as_str()).await?.holds, []);
	let run = Held::from(&worker.claim_work_item(id, &second, &claim(None), &random()).await?);
	worker.heartbeat_run(&run, &Heartbeat::default()).await?;
	assert_eq!(setup.look(&his).await?.revision, before.revision, "nothing changed about the agent itself");
	setup.done().await
}

/// The runtime can name a viewer as the new owner of an agent. Then the agent stops as if its owner had become one.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_goes_to_a_viewer_stops() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Member), ("vic", Role::Viewer), ("dan", Role::Member)]).await?;
	let (id, alice) = (&setup.id, setup.person("alice"));
	let give = async |owner: &str| setup.agent("one", NewAgentOwner::Person(owner.into())).await;
	let one = give("bob").await?;
	let task = json!({ "title": "T", "goal": "G", "start": true, "assignee": { "type": "agent", "id": one.id } });
	let item = alice.create_work_item(id, &serde_json::from_value(task)?, &random()).await?.id;
	let worker = setup.runtime.as_agent(&one.id);
	let run = Held::from(&worker.claim_work_item(id, &item, &claim(None), &random()).await?);
	let to_it = question(Party::Agent(one.id.clone()));
	let asked = setup.person("dan").create_ask(id, &item, &to_it, &random()).await?;
	// Someone else who works here changes nothing.
	assert_eq!(give("dan").await?.active_runs, 1);
	worker.heartbeat_run(&run, &Heartbeat::default()).await?;

	let given = give("vic").await?;
	assert_eq!((given.enabled, given.switched_off, given.active_runs), (true, None, 0));
	assert_eq!(code(worker.heartbeat_run(&run, &Heartbeat::default()).await), Some(ErrorCode::StaleFence));
	let now = alice.get_work_item(id, item.as_str()).await?;
	assert_eq!((now.status, now.attempts), (Status::Queued, 0), "it was no attempt");
	assert!(now.holds.contains(&Hold::Capacity), "{now:?}");
	let contact = Party::Member(alice.get_workspace(id).await?.escalation_contact);
	let moved = setup.person("dan").get_ask(id, &asked.id).await?;
	assert_eq!((moved.to, moved.pass_reason), (contact, Some(PassReason::AgentStopped)));
	setup.done().await
}

/// The contact would get their own question back.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_only_its_asker_could_answer_is_canceled() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Admin), ("dan", Role::Member)]).await?;
	let (id, alice, dan) = (&setup.id, setup.person("alice"), setup.person("dan"));
	let b = Party::Member(setup.member("alice", "bob").await?.id);
	let (one, other) = (setup.agent_of("dan").await?, setup.agent("other", NewAgentOwner::Workspace).await?);
	let task = json!({ "title": "T", "goal": "G", "start": true, "assignee": { "type": "agent", "id": one.id } });
	let item = alice.create_work_item(id, &serde_json::from_value(task)?, &random()).await?.id;
	let worker = setup.runtime.as_agent(&one.id);
	let run = Held::from(&worker.claim_work_item(id, &item, &claim(None), &random()).await?);
	let revision = alice.get_workspace(id).await?.revision;
	let Party::Member(contact) = b.clone() else { unreachable!() };
	let name = UpdateWorkspace { escalation_contact: Some(contact), ..Default::default() };
	alice.update_workspace(id, revision, &name, &random()).await?;
	let hers = alice.create_ask(id, &item, &question(b.clone()), &random()).await?;
	let his = dan.create_ask(id, &item, &question(b), &random()).await?;
	// The agent waits for the answer to hers.
	let until = json!({ "until": { "type": "asks", "ask_ids": [hers.id] } });
	worker.pause_run(&run, &serde_json::from_value(until)?, &random()).await?;
	assert_eq!(alice.get_work_item(id, item.as_str()).await?.status, Status::Waiting);

	alice.put_member(id, "bob", &role(Role::Viewer)).await?;
	let a = Party::Member(alice.get_workspace(id).await?.escalation_contact);
	let now = alice.get_ask(id, &hers.id).await?;
	assert_eq!((now.state, now.escalated_from), (AskState::Canceled, None));
	let now = alice.get_ask(id, &his.id).await?;
	assert_eq!((now.state, now.to), (AskState::Open, a), "Alice can answer this one");
	assert_eq!(alice.get_work_item(id, item.as_str()).await?.status, Status::Queued, "nothing more to wait for");
	// The same if an agent passes it on.
	let hers = alice.create_ask(id, &item, &question(Party::Agent(other.id.clone())), &random()).await?;
	let no = serde_json::from_value(json!({ "reason": "needs_person" }))?;
	let passed = setup.runtime.as_agent(&other.id).pass_ask(id, &hers.id, hers.revision, &no, &random()).await?;
	assert_eq!((passed.state, passed.to, passed.pass_reason.is_some()), (AskState::Canceled, hers.to, true));
	setup.done().await
}

/// A form sends back every field, also those that nobody touched. Only what differs has to be right now.
#[tokio::test(flavor = "multi_thread")]
async fn a_form_can_send_back_whom_nobody_could_choose_now() -> Outcome {
	let people = [("bob", Role::Admin), ("dan", Role::Member), ("eve", Role::Member)];
	let setup = Setup::new(&people).await?;
	let (id, alice, bob) = (&setup.id, setup.person("alice"), setup.person("bob"));
	let (his, gone, new) = (setup.agent_of("dan").await?, setup.agent_of("eve").await?, setup.agent_of("bob").await?);
	let to = |agent: &Agent| json!({ "type": "agent", "id": agent.id });
	let eve = json!({ "type": "member", "id": setup.member("alice", "eve").await?.id });
	let appoint = json!({ "coordinator": his.id, "coordinator_reads_all": true });
	let now = alice.get_workspace(id).await?.revision;
	alice.update_workspace(id, now, &serde_json::from_value(appoint.clone())?, &random()).await?;
	let team = json!({ "name": "Team", "leader": to(&his), "members": [eve, to(&gone)], "routing": "open" });
	let team = alice.create_department(id, &serde_json::from_value(team)?, &random()).await?;
	let project = json!({ "name": "Project", "lead": to(&his) });
	let project = alice.create_project(id, &serde_json::from_value(project)?, &random()).await?;
	let review = |agent: &Agent| json!({ "type": "reviewer", "reviewer": to(agent) });
	let work = |goal: &str, does: &Agent, reviews: &Agent| -> Value {
		json!({ "title": "T", "goal": goal, "assignee": to(does), "review": review(reviews) })
	};
	let trigger = json!({ "name": "Daily", "source": { "type": "webhook" }, "template": work("G", &his, &gone) });
	let mut trigger = alice.create_trigger(id, &serde_json::from_value(trigger)?, &random()).await?.trigger;
	let plain = json!({ "title": "T", "goal": "G" });
	let dans = json!({ "name": "Dan's", "source": { "type": "webhook" }, "template": plain });
	let dans = setup.person("dan").create_trigger(id, &serde_json::from_value(dans)?, &random()).await?.trigger.id;
	let old = json!({ "name": "Old", "lead": eve });
	let old = alice.create_project(id, &serde_json::from_value(old)?, &random()).await?;
	let item = json!({ "title": "T", "goal": "G", "project_id": old.id });
	let item = alice.create_work_item(id, &serde_json::from_value(item)?, &random()).await?;
	let archive = json!({ "state": "archived" });
	alice.update_project(id, &old.id, old.revision, &serde_json::from_value(archive)?, &random()).await?;
	alice.put_member(id, "dan", &role(Role::Viewer)).await?;
	alice.remove_member(id, "eve").await?;

	let now = alice.get_workspace(id).await?;
	let mut form = appoint;
	form.as_object_mut().unwrap().extend([
		("name".to_owned(), json!("Another name")),
		("escalation_contact".to_owned(), json!(now.escalation_contact)),
	]);
	let after = alice.update_workspace(id, now.revision, &serde_json::from_value(form)?, &random()).await?;
	assert_eq!((after.name.as_str(), after.coordinator), ("Another name", Some(his.id.clone())));

	let change = async |change: Value| {
		let now = alice.get_department(id, &team.id).await.unwrap().revision;
		alice.update_department(id, &team.id, now, &serde_json::from_value(change).unwrap(), &random()).await
	};
	let form = |name: &str| json!({ "name": name, "leader": team.leader, "members": team.members });
	let after = change(form("Other team")).await?;
	assert_eq!((after.name.as_str(), &after.leader, &after.members), ("Other team", &team.leader, &team.members));
	let mut more = form("Team");
	more["members"].as_array_mut().unwrap().push(to(&new));
	assert_eq!(change(more).await?.members.len(), 4);
	// A place that is new for someone is looked at.
	assert_eq!(wrong(change(json!({ "leader": to(&gone) })).await), "/leader/id");
	change(json!({ "leader": to(&new), "members": [] })).await?;
	assert_eq!(wrong(change(json!({ "leader": to(&his) })).await), "/leader/id");
	assert_eq!(wrong(change(json!({ "members": [to(&new), to(&his)] })).await), "/members/1/id");

	let form = json!({ "name": "Other project", "lead": project.lead });
	let after =
		alice.update_project(id, &project.id, project.revision, &serde_json::from_value(form)?, &random()).await?;
	assert_eq!((after.name.as_str(), &after.lead), ("Other project", &project.lead));

	let form = serde_json::from_value(json!({ "title": "Other", "project_id": old.id }))?;
	let after = alice.update_work_item(id, &item.id, item.revision, &form, &random()).await?;
	assert_eq!((after.title.as_str(), after.project_id), ("Other", Some(old.id)));

	// Dan can give no work now, and an admin changes the name.
	let now = alice.get_trigger(id, &dans).await?.revision;
	let form = serde_json::from_value(json!({ "name": "His", "template": plain }))?;
	assert_eq!(alice.update_trigger(id, &dans, now, &form, &random()).await?.name, "His");

	let mut change = async |who: &Client, name: &str, template: Value| {
		let wanted = serde_json::from_value(json!({ "name": name, "template": template })).unwrap();
		let done = who.update_trigger(id, &trigger.id, trigger.revision, &wanted, &random()).await;
		if let Ok(now) = &done {
			trigger = now.clone();
		}
		done.map(|now| (now.name, now.template.goal))
	};
	let same = work("G", &his, &gone);
	assert_eq!(change(&alice, "Weekly", same).await?, ("Weekly".into(), "G".into()));
	assert_eq!(change(&alice, "Daily", work("New", &his, &gone)).await?, ("Daily".into(), "New".into()));
	assert_eq!(change(&bob, "Daily", work("His", &his, &gone)).await?, ("Daily".into(), "His".into()));
	assert_eq!(wrong(change(&alice, "Daily", work("His", &gone, &his)).await), "/template/assignee/id");
	assert_eq!(wrong(change(&alice, "Daily", work("His", &new, &his)).await), "/template/review/reviewer/id");
	setup.done().await
}

/// An admin can change the trigger of someone else, but gives no work to an agent that is not open to them.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_a_trigger_gives_nobody_work_for_a_private_agent() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Admin)]).await?;
	let (id, alice, bob) = (&setup.id, setup.person("alice"), setup.person("bob"));
	let mut wanted = agent(NewAgentOwner::Person("alice".into()));
	wanted.access = Some(AgentAccess::Owner);
	let hers = setup.runtime.put_agent(id, &setup.runtime_id, "private", &wanted).await?;
	let template = |goal: &str| {
		let assignee = json!({ "type": "agent", "id": hers.id });
		json!({ "title": "T", "goal": goal, "assignee": assignee })
	};
	let made = json!({ "name": "Daily", "source": { "type": "webhook" }, "template": template("G") });
	let trigger = alice.create_trigger(id, &serde_json::from_value(made)?, &random()).await?.trigger;
	let change = |name: &str, goal: &str| -> UpdateTrigger {
		serde_json::from_value(json!({ "name": name, "template": template(goal) })).unwrap()
	};
	let refused = bob.update_trigger(id, &trigger.id, trigger.revision, &change("Daily", "Mine"), &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::Forbidden));
	let named = bob.update_trigger(id, &trigger.id, trigger.revision, &change("Weekly", "G"), &random()).await?;
	assert_eq!(named.name, "Weekly");
	alice.update_trigger(id, &trigger.id, named.revision, &change("Weekly", "Hers"), &random()).await?;
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_owner_appoints_and_removes_admins() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Member), ("cara", Role::Admin), ("dan", Role::Admin)]).await?;
	let (id, alice, cara) = (&setup.id, setup.person("alice"), setup.person("cara"));
	assert_eq!(code(cara.put_member(id, "bob", &role(Role::Admin)).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(cara.put_member(id, "new", &role(Role::Admin)).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(cara.put_member(id, "dan", &role(Role::Member)).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(cara.remove_member(id, "dan").await), Some(ErrorCode::Forbidden));
	let link = cara.create_invitation(id, &CreateInvitation { role: Role::Admin }, &random()).await;
	assert_eq!(code(link), Some(ErrorCode::Forbidden));
	assert_eq!(setup.member("bob", "dan").await?.role, Role::Admin);

	// Everyone else is theirs to manage, and a name is no role.
	cara.put_member(id, "eve", &role(Role::Member)).await?;
	cara.put_member(id, "eve", &role(Role::Viewer)).await?;
	cara.remove_member(id, "eve").await?;
	assert_eq!(cara.put_member(id, "dan", &PutMember::new("Dan", Role::Admin)).await?.display_name, "Dan");
	// An admin can step down and can leave.
	assert_eq!(cara.put_member(id, "cara", &role(Role::Member)).await?.role, Role::Member);
	setup.person("dan").remove_member(id, "dan").await?;
	alice.put_member(id, "bob", &role(Role::Admin)).await?;
	alice.put_member(id, "bob", &role(Role::Viewer)).await?;
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runtime_reads_the_directory_if_it_works_or_follows_the_workspace() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Member)]).await?;
	let (id, alice) = (&setup.id, setup.person("alice"));
	let other = setup.agent_of("bob").await?;
	let mut team = json!({ "name": "Team", "routing": "open", "members": [{ "type": "agent", "id": other.id }] });
	team["leader"] = json!({ "type": "agent", "id": other.id });
	let team = alice.create_department(id, &serde_json::from_value(team)?, &random()).await?.id;
	let project = alice.create_project(id, &serde_json::from_value(json!({ "name": "Launch" }))?, &random()).await?.id;
	let wanted = CreateRuntime {
		name: "Narrow".into(),
		principal: Some("narrow".into()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let runtime = alice.create_runtime(&wanted, &random()).await?.runtime.id;
	let narrow = client(&setup.guild.url, "dev-service-narrow").as_runtime(&runtime);
	let connect =
		async |scopes: &[Scope]| alice.put_connection(id, &runtime, &PutConnection::new(scopes.to_vec())).await;
	connect(&[Scope::AgentsManage, Scope::WorkCreate]).await?;
	let own = narrow.put_agent(id, &runtime, "own", &agent(NewAgentOwner::Person("alice".into()))).await?;
	let (all, all_agents) = (PageQuery::default(), AgentQuery::default());
	let refused = [
		code(narrow.list_members(id, &all).await),
		code(narrow.list_departments(id, &Default::default()).await),
		code(narrow.get_department(id, &team).await),
		code(narrow.list_projects(id, &all).await),
		code(narrow.get_project(id, &project).await),
		code(narrow.get_team(id, &all_agents).await),
	];
	assert_eq!(refused, [Some(ErrorCode::Forbidden); 6]);
	assert_eq!(narrow.get_workspace(id).await?.id, *id);
	let listed = narrow.list_agents(id, &all_agents).await?.items;
	assert_eq!(listed.iter().map(|agent| &agent.id).collect::<Vec<_>>(), [&own.id]);
	assert_eq!(narrow.get_agent(id, &own.id, &all_agents).await?.id, own.id);
	assert_eq!(code(narrow.get_agent(id, &other.id, &all_agents).await), Some(ErrorCode::NotFound));
	for scope in [Scope::WorkPerform, Scope::WorkspaceRead] {
		connect(&[scope]).await?;
		assert_eq!(narrow.list_members(id, &all).await?.items.len(), 2, "{scope:?}");
		assert_eq!(narrow.list_departments(id, &Default::default()).await?.items.len(), 1, "{scope:?}");
		assert_eq!(narrow.get_department(id, &team).await?.id, team);
		assert_eq!(narrow.list_projects(id, &all).await?.items.len(), 1, "{scope:?}");
		assert_eq!(narrow.get_project(id, &project).await?.id, project);
		narrow.get_team(id, &all_agents).await?;
		assert_eq!(narrow.list_agents(id, &all_agents).await?.items.len(), 2, "{scope:?}");
		assert_eq!(narrow.get_agent(id, &other.id, &all_agents).await?.id, other.id);
	}
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_is_changed_by_those_who_answer_for_it() -> Outcome {
	let people = [("bob", Role::Member), ("cara", Role::Admin), ("dan", Role::Member), ("eve", Role::Member)];
	let setup = Setup::new(&people).await?;
	let (id, bob, cara, dan, eve) =
		(&setup.id, setup.person("bob"), setup.person("cara"), setup.person("dan"), setup.person("eve"));
	let agent = setup.agent_of("bob").await?;
	let worker = setup.runtime.as_agent(&agent.id);
	let made = bob.create_project(id, &serde_json::from_value(json!({ "name": "Launch" }))?, &random()).await?;
	let his = setup.member("bob", "bob").await?.id;
	assert_eq!(made.created_by, Some(Actor::Member(his)));
	let change = async |who: &Client, change: Value| -> Result<Project, Error> {
		let now = bob.get_project(id, &made.id).await?.revision;
		who.update_project(id, &made.id, now, &serde_json::from_value(change).unwrap(), &random()).await
	};
	for (what, who) in [("a member", &dan), ("an agent", &worker), ("a runtime", &setup.runtime)] {
		let refused = change(who, json!({ "description": "Mine" })).await;
		assert_eq!(code(refused), Some(ErrorCode::Forbidden), "{what}");
	}
	let party = json!({ "type": "agent", "id": agent.id });
	assert_eq!(change(&bob, json!({ "name": "Landing", "lead": party })).await?.name, "Landing");
	assert_eq!(change(&worker, json!({ "description": "How it goes" })).await?.description, "How it goes");
	let place = json!([{ "kind": "document", "uri": "https://example.com/a", "name": "a" }]);
	for more in [
		json!({ "name": "Mine" }),
		json!({ "lead": null }),
		json!({ "resources": place }),
		json!({ "state": "archived" }),
		json!({ "extensions": { "example.com/a": 1 } }),
		json!({ "description": "Mine", "resources": place }),
	] {
		assert_eq!(code(change(&worker, more.clone()).await), Some(ErrorCode::Forbidden), "{more}");
	}
	assert_eq!(bob.get_project(id, &made.id).await?.description, "How it goes");

	// A person who leads it can do all of it.
	let hers = setup.member("bob", "eve").await?.id;
	change(&cara, json!({ "lead": { "type": "member", "id": hers } })).await?;
	assert_eq!(code(change(&worker, json!({ "description": "Mine" })).await), Some(ErrorCode::Forbidden));
	assert_eq!(change(&eve, json!({ "resources": place })).await?.resources.len(), 1);
	cara.put_member(id, "bob", &role(Role::Viewer)).await?;
	assert_eq!(code(change(&bob, json!({ "name": "Mine" })).await), Some(ErrorCode::Forbidden), "he only reads");

	// What a program creates belongs to nobody but the admins and the lead.
	let agent = setup.agent_of("dan").await?;
	let worker = setup.runtime.as_agent(&agent.id);
	let new = json!({ "name": "By an agent" });
	let theirs = worker.create_project(id, &serde_json::from_value(new)?, &random()).await?;
	assert_eq!(theirs.created_by, Some(Actor::Agent(agent.id.clone())));
	let rename: UpdateProject = serde_json::from_value(json!({ "description": "x" }))?;
	let refused = worker.update_project(id, &theirs.id, theirs.revision, &rename, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::Forbidden));

	let audit = cara.list_audit(id, &PageQuery { limit: Some(200), cursor: None }).await?.items;
	let records = |operation: &str, outcome| {
		let these = audit.iter().filter(|r| r.operation == operation && r.outcome == outcome);
		these.map(|r| (r.target.clone(), r.fields.clone())).collect::<Vec<_>>()
	};
	let created = records("createProject", AuditOutcome::Allowed);
	assert_eq!(
		created.iter().map(|(target, _)| target.as_str()).collect::<Vec<_>>(),
		[theirs.id.as_str(), made.id.as_str()]
	);
	let changed = records("updateProject", AuditOutcome::Allowed);
	assert!(changed.iter().all(|(target, _)| target == made.id.as_str()));
	let fields: Vec<_> = changed.iter().map(|(_, fields)| fields.join(" ")).collect();
	assert_eq!(fields, ["resources", "lead", "description", "name lead"]);
	assert!(!records("updateProject", AuditOutcome::Denied).is_empty());
	setup.done().await
}
