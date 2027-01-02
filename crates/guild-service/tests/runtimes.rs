//! Changing a runtime, and moving an agent to another one.

mod support;

use std::{collections::BTreeSet, sync::atomic::Ordering::Relaxed, time::Duration};

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::{Assignee, PageQuery, Party, Sequence},
		error::ErrorCode,
		event::{Event, EventBody},
		ids::{AgentId, Id, RuntimeId, WorkItemId},
		inbox::AuditOutcome,
		org::*,
		runtime::*,
		work::*,
	},
};
use mongodb::bson::{Document, doc};
use support::{nyxid::NyxId, *};

const LONG: u64 = 20;

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn all_scopes() -> PutConnection {
	PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform])
}

/// Another runtime of Alice, connected to the office.
async fn another(office: &Office, principal: &str, scopes: &PutConnection) -> Outcome<Runtime> {
	let wanted = CreateRuntime {
		name: "Another".into(),
		principal: Some(principal.into()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let runtime = office.person.create_runtime(&wanted, &random()).await?.runtime;
	office.person.put_connection(&office.workspace.id, &runtime.id, scopes).await?;
	Ok(runtime)
}

fn to(runtime: &Runtime, external_id: &str) -> MoveAgent {
	MoveAgent { runtime_id: runtime.id.clone(), external_id: external_id.into() }
}

fn about_work(event: &Event) -> bool {
	event.subject.starts_with(WorkItemId::PREFIX)
}

fn put(name: &str) -> PutAgent {
	PutAgent {
		name: name.into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: None,
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(2),
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_moved_agent_goes_on_as_the_same_one() -> Outcome {
	let guild = Guild::start(2).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	// There is room for more than one, so the second is on offer already when the agent moves.
	let office = Office::open_as(callers, Delivery::Stream, 2, 2).await?;
	let (id, agent) = (&office.workspace.id, &office.agents[0]);
	let hosted = another(&office, "hosted", &all_scopes()).await?;
	let new = client(&guild.url, "dev-service-hosted");
	let mut old_stream = office.runtime.stream_runtime_events(&office.runtime_id).await?;
	let mut new_stream = new.stream_runtime_events(&hosted.id).await?;

	let started = office.assign(0).await?;
	let old_worker = office.runtime.as_agent(&agent.id);
	let held = old_worker.claim_work_item(id, &started.id, &claim(None), &random()).await?;
	let held = guild_client::Held::from(&held);
	let waiting = office.assign(0).await?;

	let moved = office.person.move_agent(id, &agent.id, &to(&hosted, "lasting"), &random()).await?;
	assert_eq!((&moved.id, &moved.runtime_id, &*moved.external_id), (&agent.id, &hosted.id, "lasting"));
	assert_eq!((moved.active_runs, moved.created_at), (0, agent.created_at));

	// The old runtime can no longer act for it, and hears only that it is gone.
	assert!(old_worker.heartbeat_run(&held, &Heartbeat::default()).await.is_err());
	assert_eq!(code(old_worker.get_work_item(id, waiting.id.as_str()).await), Some(ErrorCode::NotFound));
	loop {
		let event = next(&mut old_stream, LONG).await?.ok_or("the old stream ended")?;
		if matches!(&event.body, EventBody::AgentUpdated(change) if change.runtime_id == hosted.id) {
			break;
		}
	}
	let later = office.assign(0).await?;
	let own = office.assign(1).await?;
	loop {
		let event = next(&mut old_stream, LONG).await?.ok_or("the old stream ended")?;
		if event.subject == own.id.as_str() {
			break;
		}
		assert!(!about_work(&event), "the old runtime still hears of the agent's work: {event:?}");
	}

	// The new one gets everything on offer, and the agent has its past.
	let mut open = vec![started.id.to_string(), waiting.id.to_string(), later.id.to_string()];
	while !open.is_empty() {
		let event = next(&mut new_stream, LONG).await?.ok_or("the new stream ended")?;
		if matches!(event.body, EventBody::WorkItemOffered(_)) {
			open.retain(|item| *item != event.subject);
		}
	}
	let worker = new.as_agent(&agent.id);
	let briefing = worker.claim_work_item(id, &started.id, &claim(None), &random()).await?;
	assert_eq!(briefing.run.holder, Party::Agent(agent.id.clone()));
	assert!(briefing.run.fence > held.fence);
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_moves_only_where_it_may() -> Outcome {
	let guild = Guild::start(1).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 2, 1).await?;
	let (id, agent, alice) = (&office.workspace.id, &office.agents[0].id, &office.person);
	let hosted = another(&office, "hosted", &all_scopes()).await?;
	let person = |role| PutMember::new("someone", role);
	alice.put_member(id, "bob", &person(Role::Member)).await?;
	alice.put_member(id, "dan", &person(Role::Admin)).await?;
	let [bob, dan] = ["bob", "dan"].map(|name| client(&guild.url, &format!("dev-person-{name}")));

	assert_eq!(code(bob.move_agent(id, agent, &to(&hosted, "a"), &random()).await), Some(ErrorCode::Forbidden));
	let by_runtime = office.runtime.as_runtime(&office.runtime_id);
	let refused = by_runtime.move_agent(id, agent, &to(&hosted, "a"), &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::PersonRequired));

	for scope in [Scope::AgentsManage, Scope::WorkPerform] {
		let weak = another(&office, "weak", &PutConnection::new(vec![scope])).await?;
		let refused = alice.move_agent(id, agent, &to(&weak, "a"), &random()).await;
		assert_eq!(code(refused), Some(ErrorCode::InvalidState), "it has only {scope:?}");
	}
	let wanted = CreateRuntime {
		name: "Far".into(),
		principal: None,
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let far = alice.create_runtime(&wanted, &random()).await?.runtime;
	assert_eq!(code(alice.move_agent(id, agent, &to(&far, "a"), &random()).await), Some(ErrorCode::InvalidRequest));
	// Bob's private runtime would act with the name of Alice's agent.
	let his = bob.create_runtime(&wanted, &random()).await?.runtime;
	dan.put_connection(id, &his.id, &all_scopes()).await?;
	assert_eq!(code(alice.move_agent(id, agent, &to(&his, "a"), &random()).await), Some(ErrorCode::Forbidden));

	let other = &office.agents[1].id;
	dan.move_agent(id, other, &to(&hosted, "a"), &random()).await?;
	assert_eq!(code(alice.move_agent(id, agent, &to(&hosted, "a"), &random()).await), Some(ErrorCode::AlreadyExists));
	let key = random();
	let first = alice.move_agent(id, agent, &to(&hosted, "b"), &key).await?;
	assert_eq!(alice.move_agent(id, agent, &to(&hosted, "b"), &key).await?, first);
	assert_eq!(alice.move_agent(id, agent, &to(&hosted, "b"), &random()).await?.revision, first.revision);

	// The new runtime reads what the agent may read, so admins must see from where to where it went.
	let audit = alice.list_audit(id, &PageQuery { limit: Some(200), cursor: None }).await?.items;
	let (moves, others): (Vec<_>, Vec<_>) = audit.into_iter().partition(|record| record.moved.is_some());
	let went = |who: &str, agent: &AgentId| (who.to_owned(), agent.to_string());
	let whose: Vec<_> = moves.iter().map(|record| (record.subject.clone(), record.target.clone())).collect();
	assert_eq!(whose, [went("alice", agent), went("dan", other)]);
	for record in moves {
		assert_eq!((&*record.operation, record.outcome), ("moveAgent", AuditOutcome::Allowed));
		let moved = record.moved.unwrap();
		assert_eq!((moved.from_runtime_id, moved.to_runtime_id), (office.runtime_id.clone(), hosted.id.clone()));
	}
	// To ask for the place where it is already changes nothing.
	let mut idle =
		others.iter().filter(|record| record.operation == "moveAgent" && record.outcome == AuditOutcome::Allowed);
	assert!(idle.all(|record| record.fields.is_empty()));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caller_with_very_many_runtimes_is_told_that_some_are_missing() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 1).await?;
	// A sealed record cannot be copied, and this stores it as it is.
	guild.edit("runtimes", office.runtime_id.as_str(), |_| ()).await?;
	let runtimes = guild.data().await?.collection::<Document>("runtimes");
	let one = runtimes.find_one(doc! {}).await?.ok_or("there is no runtime")?;
	let copy = async |from: usize, to: usize| {
		let copies = (from..to).map(|n| {
			let mut copy = one.clone();
			copy.insert("_id", format!("rtm_{n:026}"));
			copy
		});
		Outcome::Ok(runtimes.insert_many(copies).await?)
	};
	copy(1, 999).await?;
	let me = office.person.get_me().await?;
	assert_eq!((me.runtimes.len(), me.partial), (999, false));
	copy(999, 1_200).await?;
	let me = office.person.get_me().await?;
	assert_eq!((me.runtimes.len(), me.partial), (1_000, true));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_id_of_a_new_agent_can_stand_in_an_address() -> Outcome {
	let guild = Guild::start(1).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let (id, agent, alice) = (&office.workspace.id, &office.agents[0], &office.person);
	let hosted = another(&office, "hosted", &all_scopes()).await?;
	let old = "team/writer";
	let register = async |name: &str| office.runtime.put_agent(id, &office.runtime_id, name, &put("Writer")).await;
	for wrong in [old, "..\\writer", "a\nb", "\u{85}"] {
		assert_eq!(code(register(wrong).await), Some(ErrorCode::InvalidRequest), "{wrong:?}");
		let moved = alice.move_agent(id, &agent.id, &to(&hosted, wrong), &random()).await;
		assert_eq!(code(moved), Some(ErrorCode::InvalidRequest), "{wrong:?}");
	}
	// A library for addresses would not send these two in a path.
	for wrong in [".", ".."] {
		let moved = alice.move_agent(id, &agent.id, &to(&hosted, wrong), &random()).await;
		assert_eq!(code(moved), Some(ErrorCode::InvalidRequest), "{wrong:?}");
	}
	for good in ["...", "a.b", "writer:1@example.com", "\u{4f5c}\u{8005} \u{1f98a}", "50%"] {
		assert_eq!(register(good).await?.external_id, good);
	}

	// An agent that has such an id from before keeps it.
	let named = |doc: &mut serde_json::Value| doc["agent"]["external_id"] = old.into();
	guild.edit("agents", &format!("{id}/{}", agent.id), named).await?;
	let place = doc! { "$set": { "i.external": [format!("{id}/{}/{old}", office.runtime_id)] } };
	let agents = guild.data().await?.collection::<Document>("agents");
	agents.update_one(doc! { "_id": format!("{id}/{}", agent.id) }, place).await?;
	assert_eq!(register(old).await?.id, agent.id);
	let moved = alice.move_agent(id, &agent.id, &to(&hosted, old), &random()).await?;
	assert_eq!((moved.id, moved.external_id.as_str()), (agent.id.clone(), old));
	client(&guild.url, "dev-service-hosted").archive_agent(id, &hosted.id, old).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_that_failed_does_not_tell_of_an_agent_that_left() -> Outcome {
	let guild = Guild::start(1).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 1).await?;
	let hosted = another(&office, "hosted", &all_scopes()).await?;
	// Otherwise the first refused push is an older one, without the work.
	let caught_up = async || {
		let newest = guild.all("workspaces").await?[0]["sequence"].as_u64();
		let connections = office.person.list_connections(&office.workspace.id, &PageQuery::default()).await?.items;
		let mut own = connections.iter().filter(|one| one.runtime_id == office.runtime_id);
		Ok(own.any(|one| Some(one.acknowledged.get()) == newest).then_some(()))
	};
	until("everything before is delivered", LONG, caught_up).await?;
	receiver.accepts.store(false, Relaxed);
	let item = office.assign(0).await?;
	let refused = async || {
		let attempts = receiver.attempts(&office.secret)?;
		let mut refused = attempts.iter().filter(|(_, _, accepted)| !accepted);
		Ok(refused.any(|(_, body, _)| String::from_utf8_lossy(body).contains(item.id.as_str())).then_some(()))
	};
	until("a push with the work is refused", LONG, refused).await?;
	office.person.move_agent(&office.workspace.id, &office.agents[0].id, &to(&hosted, "a"), &random()).await?;
	receiver.accepts.store(true, Relaxed);
	let gone = async || {
		let attempts = receiver.attempts(&office.secret)?;
		let mut accepted = attempts.iter().filter(|(_, _, accepted)| *accepted);
		Ok(accepted.any(|(_, body, _)| String::from_utf8_lossy(body).contains(hosted.id.as_str())).then_some(()))
	};
	until("it hears that the agent is gone", 40, gone).await?;
	for (_, body, accepted) in receiver.attempts(&office.secret)? {
		assert!(!accepted || !String::from_utf8_lossy(&body).contains(item.id.as_str()), "it still hears of the work");
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_is_switched_off_gets_no_work() -> Outcome {
	let guild = Guild::start(1).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let (id, agent, alice) = (&office.workspace.id, &office.agents[0], &office.person);
	let off = alice.update_agent(id, &agent.id, agent.revision, &UpdateAgent { enabled: false }, &random()).await?;
	assert!(!off.enabled);
	let item = office.assign(0).await?;
	assert_eq!(item.holds, [Hold::Capacity]);
	let worker = office.runtime.as_agent(&agent.id);
	assert!(worker.claim_work_item(id, &item.id, &claim(None), &random()).await.is_err());
	let stale = alice.update_agent(id, &agent.id, agent.revision, &UpdateAgent { enabled: true }, &random()).await;
	assert_eq!(code(stale), Some(ErrorCode::RevisionMismatch));
	alice.update_agent(id, &agent.id, off.revision, &UpdateAgent { enabled: true }, &random()).await?;
	worker.claim_work_item(id, &item.id, &claim(None), &random()).await?;
	guild.clean().await
}

/// Ends when the stream does.
async fn ends(stream: &mut guild_client::Events) -> Outcome {
	let end = async {
		loop {
			match stream.next().await {
				Ok(Some(_)) => {}
				_ => return,
			}
		}
	};
	Ok(tokio::time::timeout(Duration::from_secs(LONG), end).await.map_err(|_| "the stream stays open")?)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runtime_keeps_its_agents_when_its_sign_in_and_delivery_change() -> Outcome {
	let guild = Guild::start(2).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	let (id, runtime, alice) = (&office.workspace.id, &office.runtime_id, &office.person);
	let mut stream = office.runtime.stream_runtime_events(runtime).await?;
	let old = alice.get_runtime(runtime).await?;
	let to = |principal: &str| UpdateRuntime { principal: Some(principal.into()), ..Default::default() };
	// Whoever acts for a runtime may not change it, also as a person.
	let old = alice.update_runtime(runtime, old.revision, &to("bob"), &random()).await?.runtime;
	let bob = client(&guild.url, "dev-person-bob");
	assert_eq!(
		code(bob.update_runtime(runtime, old.revision, &to("svc2"), &random()).await),
		Some(ErrorCode::NotFound)
	);
	// The stream from before stays closed, although its caller is back.
	let old = alice.update_runtime(runtime, old.revision, &to("svc"), &random()).await?.runtime;
	let position = Acknowledge {
		stream_id: stream.stream_id().ok_or("a stream has an id")?.clone(),
		workspace_id: id.clone(),
		through: Sequence::default(),
	};
	assert_eq!(code(office.runtime.acknowledge_events(runtime, &position).await), Some(ErrorCode::InvalidState));
	ends(&mut stream).await?;
	let mut stream = office.runtime.stream_runtime_events(runtime).await?;
	let changed = alice.update_runtime(runtime, old.revision, &to("svc2"), &random()).await?;
	assert_eq!((changed.runtime.principal.as_deref(), changed.signing_secret), (Some("svc2"), None));
	ends(&mut stream).await?;
	let item = office.assign(0).await?;
	let agent = &office.agents[0].id;
	let before = office.runtime.as_agent(agent).claim_work_item(id, &item.id, &claim(None), &random()).await;
	assert_eq!(code(before), Some(ErrorCode::NotFound));
	let new = client(&guild.url, "dev-service-svc2");
	new.as_agent(agent).claim_work_item(id, &item.id, &claim(None), &random()).await?;

	// From a stream to pushes, then to another address.
	let first = Receiver::start().await?;
	let push = |receiver: &Receiver| UpdateRuntime {
		delivery: Some(Delivery::Push { url: receiver.url.clone(), max_batch: None }),
		..Default::default()
	};
	let changed = alice.update_runtime(runtime, changed.runtime.revision, &push(&first), &random()).await?;
	let secret = changed.signing_secret.ok_or("a new push needs a secret")?.secret;
	let hears = async |receiver: &Receiver, secret: &str, item: &WorkItem| {
		let look = async || {
			let mut found = receiver.attempts(secret)?.into_iter();
			Ok(found.any(|(_, body, _)| String::from_utf8_lossy(&body).contains(item.id.as_str())).then_some(()))
		};
		until("it is pushed", LONG, look).await
	};
	hears(&first, &secret, &office.assign(0).await?).await?;
	let second = Receiver::start().await?;
	let changed = alice.update_runtime(runtime, changed.runtime.revision, &push(&second), &random()).await?;
	assert_eq!(changed.signing_secret, None, "the secret stays");
	hears(&second, &secret, &office.assign(0).await?).await?;

	let end = UpdateRuntime { state: Some(Lifecycle::Archived), ..Default::default() };
	let refused = alice.update_runtime(runtime, changed.runtime.revision, &end, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::InvalidState), "it is still connected");
	alice.remove_connection(id, runtime).await?;
	let ended = alice.update_runtime(runtime, changed.runtime.revision, &end, &random()).await?;
	assert_eq!(ended.runtime.state, Lifecycle::Archived);
	assert_eq!(code(alice.put_connection(id, runtime, &all_scopes()).await), Some(ErrorCode::NotFound));
	guild.clean().await
}

/// A push that nobody accepted waits while the runtime reads the same events from a stream.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_acknowledged_on_a_stream_is_not_pushed_again() -> Outcome {
	let guild = Guild::start(2).await?;
	let receiver = Receiver::start().await?;
	receiver.accepts.store(false, Relaxed);
	let office = Office::open(&guild, &receiver, 1, 9).await?;
	let (id, runtime, alice) = (&office.workspace.id, &office.runtime_id, &office.person);
	office.assign(0).await?;
	until("a push is refused", LONG, async || Ok((!receiver.arrivals().is_empty()).then_some(()))).await?;
	office.assign(0).await?;
	let to = |delivery| UpdateRuntime { delivery: Some(delivery), ..Default::default() };
	let old = alice.get_runtime(runtime).await?;
	let old = alice.update_runtime(runtime, old.revision, &to(Delivery::Stream), &random()).await?.runtime;
	let stream = office.runtime.stream_runtime_events(runtime).await?;
	let newest = guild.all("workspaces").await?[0]["sequence"].as_u64().and_then(Sequence::new);
	let position = Acknowledge {
		stream_id: stream.stream_id().ok_or("a stream has an id")?.clone(),
		workspace_id: id.clone(),
		through: newest.ok_or("a workspace has events")?,
	};
	office.runtime.acknowledge_events(runtime, &position).await?;

	let second = Receiver::start().await?;
	let push = Delivery::Push { url: second.url.clone(), max_batch: None };
	let changed = alice.update_runtime(runtime, old.revision, &to(push), &random()).await?;
	let secret = changed.signing_secret.ok_or("a new push needs a secret")?.secret;
	office.assign(0).await?;
	let before = position.through.get();
	let pushed = until("the new event is pushed", LONG, async || {
		let pushed = delivered(&second.attempts(&secret)?);
		Ok(pushed.iter().any(|(sequence, _)| *sequence > before).then_some(pushed))
	})
	.await?;
	let again = pushed.iter().filter(|(sequence, _)| *sequence <= before).count();
	assert_eq!(again, 0, "events that were acknowledged before, of {}", pushed.len());
	guild.clean().await
}

/// The old address answers after the runtime has gone on with a stream.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_answer_to_a_push_takes_no_acknowledgement_back() -> Outcome {
	let guild = Guild::start(2).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 9).await?;
	settled(&guild, &office).await?;
	receiver.late_ms.store(4_000, Relaxed);
	let before = receiver.arrivals().len();
	office.assign(0).await?;
	until("a push arrives", LONG, async || Ok((receiver.arrivals().len() > before).then_some(()))).await?;
	office.assign(0).await?;
	let (id, runtime, alice) = (&office.workspace.id, &office.runtime_id, &office.person);
	let to = UpdateRuntime { delivery: Some(Delivery::Stream), ..Default::default() };
	alice.update_runtime(runtime, alice.get_runtime(runtime).await?.revision, &to, &random()).await?;
	let stream = office.runtime.stream_runtime_events(runtime).await?;
	let newest = guild.all("workspaces").await?[0]["sequence"].as_u64().and_then(Sequence::new);
	let position = Acknowledge {
		stream_id: stream.stream_id().ok_or("a stream has an id")?.clone(),
		workspace_id: id.clone(),
		through: newest.ok_or("a workspace has events")?,
	};
	assert_eq!(office.runtime.acknowledge_events(runtime, &position).await?.acknowledged, position.through);
	tokio::time::sleep(Duration::from_secs(6)).await;
	let stored = guild.all("connections").await?[0]["connection"]["acknowledged"].take();
	assert_eq!(stored, serde_json::to_value(position.through)?);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_finds_out_where_a_runtime_is_still_connected() -> Outcome {
	let guild = Guild::start(1).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 1).await?;
	let (alice, id) = (&office.person, &office.workspace.id);
	let old = another(&office, "old", &all_scopes()).await?;
	let first = PageQuery::default();
	let second = CreateWorkspace {
		owner: Owner::Person("alice".into()),
		name: "Second".into(),
		key_prefix: "SEC".into(),
		spend_unit: None,
		limits: Default::default(),
		organization_access: None,
		questions_to_people: None,
		external_id: None,
		extensions: Default::default(),
	};
	let second = alice.create_workspace(&second, &random()).await?;
	alice.put_connection(&second.id, &old.id, &all_scopes()).await?;
	let bob = PutMember::new("Bob", Role::Admin);
	alice.put_member(id, "bob", &bob).await?;

	let where_to = async |client: &Client, runtime: &RuntimeId| {
		let found = client.list_runtime_connections(runtime, &first).await?.items;
		Ok::<BTreeSet<_>, guild_client::Error>(found.into_iter().map(|one| one.workspace_id).collect())
	};
	let both = BTreeSet::from([id.clone(), second.id.clone()]);
	assert_eq!(where_to(alice, &old.id).await?, both);
	assert_eq!(where_to(&client(&guild.url, "dev-service-old"), &old.id).await?, both);
	let [bob, svc] = ["dev-person-bob", "dev-service-svc"].map(|token| client(&guild.url, token));
	for stranger in [&bob, &svc] {
		assert_eq!(code(where_to(stranger, &old.id).await), Some(ErrorCode::NotFound));
	}

	let end = UpdateRuntime { state: Some(Lifecycle::Archived), ..Default::default() };
	let refused = alice.update_runtime(&old.id, old.revision, &end, &random()).await.unwrap_err();
	assert_eq!(refused.code(), Some(ErrorCode::InvalidState));
	let told = refused.to_string();
	assert!(both.iter().all(|id| told.contains(id.as_str())) && told.contains("removeConnection"), "{told}");

	// An archived workspace lets go of it too.
	let rest = UpdateWorkspace { state: Some(Lifecycle::Archived), ..Default::default() };
	alice.update_workspace(&second.id, second.revision, &rest, &random()).await?;
	alice.remove_connection(&second.id, &old.id).await?;
	assert_eq!(where_to(alice, &old.id).await?, BTreeSet::from([id.clone()]));
	alice.remove_connection(id, &old.id).await?;
	let ended = alice.update_runtime(&old.id, old.revision, &end, &random()).await?;
	assert_eq!(ended.runtime.state, Lifecycle::Archived);

	// Any workspace can connect a public one, so its owner does not see which do.
	let root = client(&guild.url, "dev-person-root");
	let public = CreateRuntime {
		name: "Product".into(),
		principal: Some("svc".into()),
		visibility: Some(RuntimeVisibility::Public),
		delivery: Delivery::Stream,
		external_id: None,
	};
	let public = root.create_runtime(&public, &random()).await?.runtime;
	alice.put_connection(id, &public.id, &all_scopes()).await?;
	assert_eq!(code(where_to(&root, &public.id).await), Some(ErrorCode::NotFound));
	assert_eq!(where_to(&svc, &public.id).await?, BTreeSet::from([id.clone()]));
	let refused = root.update_runtime(&public.id, public.revision, &end, &random()).await.unwrap_err();
	assert_eq!(refused.code(), Some(ErrorCode::InvalidState));
	assert!(!refused.to_string().contains(id.as_str()), "{refused}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_operator_makes_a_runtime_public() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	let ann = client(&guild.url, &nyxid.person("ann"));
	let wanted = CreateRuntime {
		name: "Own".into(),
		principal: None,
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let own = ann.create_runtime(&wanted, &random()).await?.runtime;
	let public = UpdateRuntime { visibility: Some(RuntimeVisibility::Public), ..Default::default() };
	let refused = ann.update_runtime(&own.id, own.revision, &public, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::Forbidden));
	nyxid.make_operator("ann");
	let made = until("the new role counts", 10, async || {
		Ok(ann.update_runtime(&own.id, own.revision, &public, &random()).await.ok())
	})
	.await?;
	assert_eq!(made.runtime.visibility, RuntimeVisibility::Public);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn both_secrets_count_until_the_old_one_ends() -> Outcome {
	let guild = Guild::start(1).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 9).await?;
	let (runtime, alice) = (&office.runtime_id, &office.person);
	let turn = |overlap_seconds| RotateSecret { overlap_seconds };
	let key = random();
	let second = alice.rotate_runtime_secret(runtime, &turn(None), &key).await?;
	assert_eq!(alice.rotate_runtime_secret(runtime, &turn(None), &key).await?, second, "a repeat");
	assert!(second.secret != office.secret && second.previous_expires_at.is_some());
	let by_runtime = office.runtime.rotate_runtime_secret(runtime, &turn(None), &random()).await;
	assert_eq!(code(by_runtime), Some(ErrorCode::PersonRequired));

	// A new address for each step shows only the pushes after it.
	let fresh = async |secret: &str| -> Outcome<Receiver> {
		let receiver = Receiver::start().await?;
		let now = alice.get_runtime(runtime).await?.revision;
		let delivery = Delivery::Push { url: receiver.url.clone(), max_batch: None };
		let change = UpdateRuntime { delivery: Some(delivery), ..Default::default() };
		alice.update_runtime(runtime, now, &change, &random()).await?;
		let item = office.assign(0).await?;
		let look = async || {
			let mut found = receiver.attempts(secret)?.into_iter();
			Ok(found.any(|(_, body, _)| String::from_utf8_lossy(&body).contains(item.id.as_str())).then_some(()))
		};
		until("it is pushed", LONG, look).await?;
		Ok(receiver)
	};
	let during = fresh(&second.secret).await?;
	assert!(!during.attempts(&office.secret)?.is_empty(), "the old secret still counts");

	let third = alice.rotate_runtime_secret(runtime, &turn(Some(0)), &random()).await?;
	assert_eq!(third.previous_expires_at, None);
	let after = fresh(&third.secret).await?;
	assert!(after.attempts(&second.secret).is_err() && after.attempts(&office.secret).is_err());
	guild.clean().await
}

/// A runtime with many agents asks once after a restart, and hears who can take what.
#[tokio::test(flavor = "multi_thread")]
async fn a_runtime_finds_the_work_of_all_its_agents_in_one_list() -> Outcome {
	let guild = Guild::start(1).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 3, 2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let another = another(&office, "hosted", &all_scopes()).await?;
	let hosted = client(&guild.url, "dev-service-hosted");
	let theirs = PutAgent { access: Some(AgentAccess::Workspace), ..put("theirs") };
	let theirs = hosted.put_agent(id, &another.id, "theirs", &theirs).await?.id;
	let [first, second, paused] = [0, 1, 2].map(|n| office.agents[n].id.clone());
	let pause = PutAgent { state: Some(AgentState::Paused), ..put("worker 2") };
	office.runtime.put_agent(id, &office.runtime_id, "w2", &pause).await?;
	let agents = [&first, &second, &paused, &theirs];
	let team = CreateDepartment {
		name: "Team".into(),
		description: String::new(),
		instructions: String::new(),
		leader: leads(&Party::Agent(first.clone())),
		members: agents.map(|agent| Party::Agent(agent.clone())).to_vec(),
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let team = person.create_department(id, &team, &random()).await?.id;
	let myself = person.list_members(id, &PageQuery::default()).await?.items.swap_remove(0).id;
	let give = async |to: Assignee, start| -> Outcome<WorkItemId> {
		let task = CreateWorkItem { assignee: Some(to), start, ..office.task(0) };
		Ok(person.create_work_item(id, &task, &random()).await?.id)
	};
	let agent = |agent: &AgentId| Assignee::Agent(agent.clone());
	let wanted: Vec<(WorkItemId, BTreeSet<&AgentId>)> = vec![
		(give(agent(&first), true).await?, [&first].into()),
		(give(agent(&second), true).await?, [&second].into()),
		(give(Assignee::from(team), true).await?, [&first, &second].into()),
	];
	let others = [
		give(agent(&paused), true).await?,
		give(agent(&theirs), true).await?,
		give(Assignee::Member(myself), true).await?,
		give(agent(&first), false).await?,
	];

	let query = WorkItemQuery { claimable: Some(true), ..Default::default() };
	let runtime = office.runtime.as_runtime(&office.runtime_id);
	let mut listed = vec![];
	let mut page = WorkItemQuery { limit: Some(1), ..query.clone() };
	loop {
		let found = runtime.list_work_items(id, &page).await?;
		listed.extend(found.items);
		let Some(next) = found.next_cursor else { break };
		page.cursor = Some(next);
	}
	let found: Vec<_> = listed.iter().map(|item| (item.id.clone(), item.claimable_by.iter().collect())).collect();
	assert_eq!(found, wanted);
	assert_eq!(runtime.list_work_items(id, &query).await?.items, listed);
	// Nobody else's agents, and not to anyone who asks for one agent or another list.
	let item = runtime.list_work_items(id, &WorkItemQuery::default()).await?.items.remove(0);
	assert!(item.claimable_by.is_empty(), "{item:?}");
	let alone = office.runtime.as_agent(&second).list_work_items(id, &query).await?.items;
	let has: Vec<_> = alone.iter().map(|item| (&item.id, item.claimable_by.len())).collect();
	assert_eq!(has, [(&wanted[1].0, 0), (&wanted[2].0, 0)]);
	let hers = person.list_work_items(id, &query).await?.items;
	assert_eq!(hers.iter().map(|item| (&item.id, item.claimable_by.len())).collect::<Vec<_>>(), [(&others[2], 0)]);

	// Each named agent can claim, and then it is on offer to nobody.
	for (item, by) in &wanted {
		let agent = by.last().unwrap();
		office.runtime.as_agent(agent).claim_work_item(id, item, &claim(None), &random()).await?;
	}
	assert!(runtime.list_work_items(id, &query).await?.items.is_empty());
	guild.clean().await
}

/// The list decides about many questions together. Each caller finds there what it can read alone, and no more.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_questions_shows_what_each_caller_may_read() -> Outcome {
	let guild = Guild::start(1).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 3, 9).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	for (subject, role) in [("bob", Role::Viewer), ("carol", Role::Member)] {
		person.put_member(id, subject, &PutMember::new(subject, role)).await?;
	}
	let hosted = another(&office, "hosted", &all_scopes()).await?;
	let theirs = client(&guild.url, "dev-service-hosted");
	let hosted_agent = theirs.put_agent(id, &hosted.id, "theirs", &put("theirs")).await?.id;
	let all = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkspaceRead]);
	let reader = another(&office, "reader", &all).await?;
	let reads = client(&guild.url, "dev-service-reader");
	let reading_agent = reads.put_agent(id, &reader.id, "reads", &put("reads")).await?.id;
	let change = UpdateWorkspace {
		coordinator: Some(Some(office.agents[2].id.clone())),
		coordinator_reads_all: true,
		..Default::default()
	};
	person.update_workspace(id, person.get_workspace(id).await?.revision, &change, &random()).await?;

	let myself = Party::Member(person.list_members(id, &PageQuery::default()).await?.items.swap_remove(0).id);
	let work = async |parent: Option<&WorkItemId>, agent: Option<&AgentId>| -> Outcome<WorkItemId> {
		let (assignee, start) = (agent.cloned().map(Assignee::Agent), agent.is_some());
		let task = CreateWorkItem { parent_id: parent.cloned(), assignee, start, ..office.task(0) };
		Ok(person.create_work_item(id, &task, &random()).await?.id)
	};
	let ask = async |item: &WorkItemId, to: &Party| -> Outcome<Ask> {
		let wanted = CreateAsk {
			to: to.clone(),
			text: "Which?".into(),
			choices: vec![],
			escalate_after_seconds: None,
			extensions: Default::default(),
		};
		Ok(person.create_ask(id, item, &wanted, &random()).await?)
	};
	let (first, second) = (office.worker(0), office.worker(1));
	let hosted_worker = theirs.as_agent(&hosted_agent);
	// Work that an agent holds, a part of it, and a part of that one.
	let held = work(None, Some(&office.agents[0].id)).await?;
	first.claim_work_item(id, &held, &claim(None), &random()).await?;
	let part = work(Some(&held), None).await?;
	let part_of_part = work(Some(&part), None).await?;
	// The same of another runtime.
	let held_there = work(None, Some(&hosted_agent)).await?;
	hosted_worker.claim_work_item(id, &held_there, &claim(None), &random()).await?;
	let part_there = work(Some(&held_there), None).await?;
	// A part of work that an agent gave back.
	let given_back = work(None, Some(&office.agents[1].id)).await?;
	let run = second.claim_work_item(id, &given_back, &claim(None), &random()).await?;
	let part_of_that = work(Some(&given_back), None).await?;
	let nobodys = work(None, None).await?;
	let mut asks = vec![];
	for _ in 0..2 {
		for item in [&held, &part, &part_of_part, &held_there, &part_there, &given_back, &part_of_that, &nobodys] {
			asks.push(ask(item, &myself).await?);
		}
	}
	// Whoever is asked can see the work from then on, with every question about it.
	asks.push(ask(&part_of_part, &Party::Agent(office.agents[1].id.clone())).await?);
	asks.push(
		person
			.ask_coordinator(
				id,
				&AskCoordinator { text: "How is it going?".into(), extensions: Default::default() },
				&random(),
			)
			.await?,
	);
	let answer = AnswerAsk { answer: Answer::Question { text: "This one".into(), note: None }, usage: None };
	person.answer_ask(id, &asks[1].id, &answer, &random()).await?;
	let release = Release { reason: "Not mine".into(), counts: true, continuation: None, usage: None };
	second.release_run(&Held::from(&run), &release, &random()).await?;

	let callers = [
		("alice", person.clone(), 17),
		("bob, who only reads", client(&guild.url, "dev-person-bob"), 17),
		("carol", client(&guild.url, "dev-person-carol"), 17),
		("the agent that holds work", first, 4),
		("the agent that gave work back", second, 5),
		("the coordinator", office.worker(2), 17),
		("their runtime", office.runtime.as_runtime(&office.runtime_id), 9),
		("the agent of another runtime", hosted_worker, 4),
		("the other runtime", theirs.as_runtime(&hosted.id), 4),
		("an agent that reads all", reads.as_agent(&reading_agent), 17),
		("a runtime that reads all", reads.as_runtime(&reader.id), 17),
	];
	for (who, caller, sees) in callers {
		for to_coordinator in [false, true] {
			let mut readable = vec![];
			for ask in asks.iter().filter(|ask| ask.work_item_id.is_none() == to_coordinator) {
				match caller.get_ask(id, &ask.id).await {
					Ok(ask) => readable.push(ask),
					missing => assert_eq!(code(missing), Some(ErrorCode::NotFound), "{who}"),
				}
			}
			if !to_coordinator {
				assert_eq!(readable.len(), sees, "{who}");
			}
			for limit in [1, 3, 200] {
				let mut query = AskQuery { to_coordinator, limit: Some(limit), ..Default::default() };
				let mut listed = vec![];
				loop {
					let page = caller.list_asks(id, &query).await?;
					listed.extend(page.items);
					query.cursor = page.next_cursor;
					if query.cursor.is_none() {
						break;
					}
				}
				assert_eq!(listed, readable, "{who}, {limit} at a time");
			}
		}
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_removes_one_of_five_agents_across_registrations() -> Outcome {
	let guild = Guild::start(2).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 5, 2).await?;
	let (id, runtime, person, product) = (&office.workspace.id, &office.runtime_id, &office.person, &office.runtime);
	let chosen = &office.agents[0];
	let connection = async || person.list_connections(id, &PageQuery::default()).await;
	let before = connection().await?.items;
	let again = async |from: usize| -> Outcome {
		for (n, old) in office.agents.iter().enumerate().skip(from) {
			let new = product.put_agent(id, runtime, &old.external_id, &put(&old.name)).await?;
			let state = if n == 0 { AgentState::Archived } else { AgentState::Active };
			assert_eq!((&new.id, new.state), (&old.id, state));
		}
		Ok(())
	};
	let four = async || -> Outcome {
		let team = person.get_team(id, &Default::default()).await?;
		let on_team = team.agents.iter().map(|a| &a.id).collect::<BTreeSet<_>>();
		assert_eq!(on_team, office.agents[1..].iter().map(|a| &a.id).collect());
		let after = connection().await?.items;
		assert_eq!(after.len(), 1);
		assert_eq!(after[0].scopes, before[0].scopes);
		assert_eq!(after[0].delivery_state, before[0].delivery_state);
		Ok(())
	};

	person.archive_agent(id, runtime, "w0").await?;
	four().await?;
	product.archive_agent(id, runtime, "w0").await?;
	four().await?;
	// The same settings at the next start, then settings without the removed agent.
	again(0).await?;
	four().await?;
	product.archive_agent(id, runtime, "w0").await?;
	again(1).await?;
	four().await?;
	let left = person.get_agent(id, &chosen.id, &Default::default()).await?;
	assert_eq!(left.state, AgentState::Archived);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_removes_an_agent_as_two_processes_register_it() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 3, 2).await?;
	let (id, runtime, person) = (&office.workspace.id, &office.runtime_id, &office.person);
	let a = client(&guild.replicas[0].url, "dev-service-svc");
	let b = client(&guild.replicas[1].url, "dev-service-svc");
	for agent in &office.agents {
		let name = agent.external_id.as_str();
		let (first, second) = (put("One"), put("Two"));
		let (removed, one, two) = tokio::join!(
			person.archive_agent(id, runtime, name),
			a.put_agent(id, runtime, name, &first),
			b.put_agent(id, runtime, name, &second)
		);
		removed?;
		assert_eq!((&one?.id, &two?.id), (&agent.id, &agent.id));
		assert_eq!(person.get_agent(id, &agent.id, &Default::default()).await?.state, AgentState::Archived);
		assert_eq!(a.put_agent(id, runtime, name, &first).await?.state, AgentState::Archived);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_removes_only_their_own_agents_unless_an_admin() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 1).await?;
	let (id, runtime, alice) = (&office.workspace.id, &office.runtime_id, &office.person);
	let member = async |subject: &str, role| -> Outcome<Client> {
		alice.put_member(id, subject, &PutMember::new(subject, role)).await?;
		Ok(client(&guild.url, &format!("dev-person-{subject}")))
	};
	let bob = member("bob", Role::Member).await?;
	let admin = member("carol", Role::Admin).await?;
	let viewer = member("dave", Role::Viewer).await?;
	let connection = CreateRuntime {
		name: "Helper".into(),
		principal: Some("product".into()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let other = bob.create_runtime(&connection, &random()).await?.runtime;
	alice.put_connection(id, &other.id, &all_scopes()).await?;
	let product = client(&guild.url, "dev-service-product");
	let wanted = PutAgent { owner: NewAgentOwner::Person("bob".into()), ..put("Helper") };
	let helper = product.put_agent(id, &other.id, "helper", &wanted).await?;
	for who in [&bob, &viewer] {
		assert_eq!(code(who.archive_agent(id, runtime, "w0").await), Some(ErrorCode::Forbidden));
	}
	let outside = client(&guild.url, "dev-person-elsewhere");
	assert_eq!(code(outside.archive_agent(id, runtime, "w0").await), Some(ErrorCode::NotFound));
	let app = client(&guild.url, "dev-service-bob");
	assert_eq!(code(app.archive_agent(id, &other.id, "helper").await), Some(ErrorCode::PersonRequired));
	bob.archive_agent(id, &other.id, "helper").await?;
	let removed = alice.get_agent(id, &helper.id, &Default::default()).await?;
	assert_eq!(removed.state, AgentState::Archived);
	assert_eq!(code(bob.restore_agent(id, &helper.id, removed.revision, &random()).await), Some(ErrorCode::Forbidden));
	assert_eq!(
		code(product.restore_agent(id, &helper.id, removed.revision, &random()).await),
		Some(ErrorCode::PersonRequired)
	);
	admin.restore_agent(id, &helper.id, removed.revision, &random()).await?;
	admin.archive_agent(id, runtime, "w0").await?;
	let query = AgentQuery { may_start_for: Some(StartFor::New), ..Default::default() };
	let stopped = alice.get_agent(id, &office.agents[0].id, &query).await?;
	let may = stopped.may_start.unwrap();
	assert!(!may.allowed && may.obstacles.contains(&StartObstacle::Archived));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_removes_even_when_the_same_account_runs_the_agent() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 0, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let runtime = another(&office, "alice", &all_scopes()).await?.id;
	let say = async |state| alice.put_agent(id, &runtime, "helper", &PutAgent { state, ..put("Desk") }).await;
	let first = say(None).await?;
	alice.archive_agent(id, &runtime, "helper").await?;
	let back = say(None).await?;
	assert_eq!((&back.id, back.state, back.removed), (&first.id, AgentState::Active, None));

	let off = UpdateAgent { enabled: false };
	alice.update_agent(id, &first.id, back.revision, &off, &random()).await?;
	alice.archive_agent_as_person(id, &runtime, "helper").await?;
	let gone = alice.get_agent(id, &first.id, &Default::default()).await?;
	let removal = gone.removed.as_ref().unwrap();
	assert_eq!(removal.by.as_ref(), Some(&office.workspace.escalation_contact));
	assert_eq!(removal.at, gone.updated_at);
	alice.archive_agent_as_person(id, &runtime, "helper").await?;
	assert_eq!(alice.get_agent(id, &first.id, &Default::default()).await?, gone);
	let again = say(Some(AgentState::Paused)).await?;
	assert_eq!(again.state, AgentState::Archived);
	assert_eq!(again.removed.as_ref().unwrap().at, removal.at);
	let stale = alice.restore_agent(id, &first.id, gone.revision, &random()).await;
	assert_eq!(code(stale), Some(ErrorCode::RevisionMismatch));
	let key = random();
	let restored = alice.restore_agent(id, &first.id, again.revision, &key).await?;
	assert_eq!(restored, alice.restore_agent(id, &first.id, again.revision, &key).await?);
	assert_eq!((restored.removed, restored.state, restored.enabled), (None, AgentState::Paused, false));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_removes_an_agent_across_a_new_connection() -> Outcome {
	let guild = Guild::start(2).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 2, 2).await?;
	let (id, alice, runtime, product) = (&office.workspace.id, &office.person, &office.runtime_id, &office.runtime);
	let helper = &office.agents[0].id;
	let offered = office.assign(0).await?;
	office.worker(0).claim_work_item(id, &offered.id, &claim(None), &random()).await?;
	let before = alice.list_events(id, &Default::default()).await?.through;
	alice.archive_agent(id, runtime, "w0").await?;
	let after = alice.list_events(id, &Default::default()).await?.through;
	let old = alice.get_agent(id, helper, &Default::default()).await?.removed.unwrap();
	alice.remove_connection(id, runtime).await?;
	let manage = PutConnection::new(vec![Scope::AgentsManage]);
	alice.put_connection(id, runtime, &manage).await?;
	let again = product.put_agent(id, runtime, "w0", &put("Desk")).await?;
	assert_eq!((&again.id, again.state), (helper, AgentState::Archived));
	let hidden = again.removed.as_ref().unwrap();
	assert_eq!((hidden.at, &hidden.by), (old.at, &None));
	let own = product.as_runtime(runtime);
	let read = own.get_agent(id, helper, &Default::default()).await?;
	assert_eq!(read.removed, again.removed);
	let listed = own.list_agents(id, &Default::default()).await?.items;
	assert_eq!(listed.iter().find(|a| a.id == *helper).unwrap().removed, again.removed);
	let events = own.list_events(id, &Default::default()).await?.items;
	let event = events.iter().find(|e| matches!(&e.body, EventBody::AgentUpdated(change) if change.removed)).unwrap();
	assert!(event.actorid.is_none());
	let changes = events.iter().filter(|event| event.sequence > before && event.sequence <= after);
	for change in changes {
		assert!(change.actorid.is_none(), "{}", change.subject);
	}
	let fresh = product.put_agent(id, runtime, "w1", &put("Other")).await?;
	assert_eq!((&fresh.id, fresh.state), (&office.agents[1].id, AgentState::Active));
	alice.put_connection(id, runtime, &all_scopes()).await?;
	let visible = own.get_agent(id, helper, &Default::default()).await?;
	assert_eq!(visible.removed, Some(old));

	// The product withdrew the agent too. Restoration must respect that choice.
	product.archive_agent(id, runtime, "w0").await?;
	let ended = alice.get_agent(id, helper, &Default::default()).await?;
	assert!(ended.removed.is_some());
	let released = alice.restore_agent(id, helper, ended.revision, &random()).await?;
	assert_eq!((released.removed, released.state), (None, AgentState::Archived));
	let back = product.put_agent(id, runtime, "w0", &put("Desk")).await?;
	assert_eq!(back.state, AgentState::Active);
	guild.clean().await
}
