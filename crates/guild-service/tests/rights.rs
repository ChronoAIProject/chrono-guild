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
	let question = dan.ask_coordinator(id, &AskCoordinator { text: "How is it going?".into() }, &random()).await?;
	assert_eq!(question.to, Party::Agent(house.id.clone()));

	alice.remove_member(id, "alice").await?;
	assert!(worker.heartbeat_run(&run, &Heartbeat::default()).await.is_err(), "the run is over");
	let held = bob.get_work_item(id, first.id.as_str()).await?;
	assert_eq!((held.status, held.attempts), (Status::Queued, 0), "it was no attempt");
	assert!(held.holds.contains(&Hold::Capacity), "{held:?}");
	assert_eq!(bob.get_work_item(id, second.id.as_str()).await?.holds, [Hold::Capacity]);
	assert!(worker.claim_work_item(id, &second.id, &claim(None), &random()).await.is_err());
	let his = setup.member("bob", "bob").await?.id;
	assert_eq!(dan.get_ask(id, &question.id).await?.to, Party::Member(his));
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
	};
	let asked = dan.create_ask(id, &item, &to_house, &random()).await?;
	let run = Held::from(&dan.claim_work_item(id, &item, &claim(None), &random()).await?);
	let done: Submit = serde_json::from_value(json!({ "result": { "summary": "Done" } }))?;
	dan.submit_run(&run, &done, &random()).await?;
	let contact = Party::Member(setup.member("bob", "bob").await?.id);
	let asks = bob.list_asks(id, &AskQuery { work_item_id: Some(item.clone()), ..Default::default() }).await?.items;
	assert_eq!(asks.len(), 2, "{asks:?}");
	for ask in asks {
		assert_eq!((&ask.to, &ask.escalated_from), (&contact, &Some(Party::Agent(house.id.clone()))), "{ask:?}");
		assert_eq!((ask.state, ask.escalates_at), (AskState::Open, None));
	}
	assert_eq!(asked.to, contact);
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
	assert_eq!(cara.put_member(id, "alice", &steps_down).await?, now, "a repeat after a lost answer");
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
async fn what_an_admin_switches_off_stays_off_until_an_admin_says_otherwise() -> Outcome {
	let setup = Setup::new(&[("bob", Role::Member), ("cara", Role::Admin)]).await?;
	let (id, alice, bob, cara) = (&setup.id, setup.person("alice"), setup.person("bob"), setup.person("cara"));
	let (his, hers) = (setup.agent_of("bob").await?, setup.agent_of("cara").await?);
	let [b, c] = [setup.member("bob", "bob").await?.id, setup.member("bob", "cara").await?.id];

	assert_eq!(off(&setup.switch("bob", &his, false).await?), Some((OffReason::Owner, Some(&b))));
	assert_eq!(off(&setup.switch("bob", &his, true).await?), None);
	setup.switch("bob", &his, false).await?;
	// It is off already, and from now on it is hers to say.
	assert_eq!(off(&setup.switch("cara", &his, false).await?), Some((OffReason::Admin, Some(&c))));
	assert_eq!(code(setup.switch("bob", &his, true).await), Some(ErrorCode::Forbidden));
	assert_eq!(off(&setup.switch("bob", &his, false).await?), Some((OffReason::Admin, Some(&c))));
	setup.agent_of("bob").await?;
	assert_eq!(off(&setup.look(&his).await?), Some((OffReason::Admin, Some(&c))), "registered again");
	assert_eq!(off(&setup.switch("alice", &his, true).await?), None);
	assert_eq!(off(&setup.switch("cara", &hers, false).await?), Some((OffReason::Owner, Some(&c))), "her own");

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
	assert_eq!(reason(&set(&bob, none.clone()).await?), Some((OffReason::Owner, Some(b))));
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
		code(narrow.list_departments(id, &all).await),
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
		assert_eq!(narrow.list_departments(id, &all).await?.items.len(), 1, "{scope:?}");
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
