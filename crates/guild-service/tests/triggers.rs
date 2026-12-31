//! Work that a schedule or an inbound webhook creates.

mod support;

use std::collections::BTreeSet;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::*,
		error::{ErrorCode, Problem},
		event::EventBody,
		ids::*,
		inbox::*,
		lifecycle::Status,
		operation::EventQuery,
		org::*,
		runtime::*,
		signing::{ID_HEADER, SIGNATURE_HEADER, Secret, TIMESTAMP_HEADER},
		trigger::*,
		work::*,
	},
};
use jiff::{SignedDuration, Timestamp as Moment};
use mongodb::bson::{Document, doc};
use serde_json::json;
use support::*;

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 5).await
}

fn person(guild: &Guild, name: &str) -> Client {
	client(&guild.url, &format!("dev-person-{name}"))
}

fn role(role: Role) -> PutMember {
	PutMember::new("Bob", role)
}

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

fn template(office: &Office) -> WorkTemplate {
	WorkTemplate {
		title: "Look at the news".into(),
		goal: "Say what is new".into(),
		acceptance_criteria: vec![],
		expected_values: vec![],
		priority: Default::default(),
		labels: vec!["news".into()],
		department_id: None,
		project_id: None,
		assignee: Some(Assignee::Agent(office.agents[0].id.clone())),
		blocker_failed: None,
		on_failure: None,
		review: Default::default(),
		resources: vec![],
		limits: Default::default(),
	}
}

fn hook(office: &Office) -> CreateTrigger {
	CreateTrigger { name: "News".into(), source: TriggerSource::Webhook, template: template(office) }
}

fn schedule(office: &Office, cron: &str, missed: Missed, overlap: Overlap) -> CreateTrigger {
	let source = TriggerSource::Schedule { cron: cron.into(), time_zone: "UTC".into(), missed, overlap };
	CreateTrigger { source, ..hook(office) }
}

fn change() -> UpdateTrigger {
	UpdateTrigger::default()
}

fn ago(seconds: i64) -> Moment {
	Moment::now() - SignedDuration::from_secs(seconds)
}

/// A daily schedule that was due this long ago, and that moment.
fn daily(seconds: i64) -> (String, Moment) {
	let minute = ago(seconds).as_second() / 60 * 60;
	let at = Moment::from_second(minute).unwrap();
	let there = jiff::tz::TimeZone::UTC.to_datetime(at);
	(format!("{} {} * * *", there.minute(), there.hour()), at)
}

struct Message<'a> {
	replica: usize,
	trigger: &'a TriggerId,
	secret: &'a str,
	id: &'a str,
	at: i64,
	signed: &'a str,
	sent: &'a str,
}

async fn send(guild: &Guild, message: Message<'_>) -> Outcome<Result<Firing, (u16, Option<ErrorCode>)>> {
	let Message { replica, trigger, secret, id, at, signed, sent } = message;
	let signature = Secret::parse(secret)?.sign(id, at, signed.as_bytes());
	let answer = reqwest::Client::new()
		.post(format!("{}/v1/hooks/{trigger}", guild.replicas[replica].url))
		.header("content-type", "application/json")
		.header(ID_HEADER, id)
		.header(TIMESTAMP_HEADER, at.to_string())
		.header(SIGNATURE_HEADER, signature)
		.body(sent.to_owned())
		.send()
		.await?;
	let status = answer.status().as_u16();
	Ok(if status == 200 {
		Ok(serde_json::from_slice(&answer.bytes().await?)?)
	} else {
		Err((status, serde_json::from_slice::<Problem>(&answer.bytes().await?).ok().map(|problem| problem.code)))
	})
}

const BODY: &str = r#"{"story": 7}"#;

fn message<'a>(trigger: &'a TriggerId, secret: &'a str, id: &'a str) -> Message<'a> {
	Message { replica: 0, trigger, secret, id, at: Moment::now().as_second(), signed: BODY, sent: BODY }
}

/// Lets a schedule have waited since this moment.
async fn due_since(guild: &Guild, office: &Office, trigger: &TriggerId, at: Moment) -> Outcome {
	let key = format!("{}/{trigger}", office.workspace.id);
	let change = |doc: &mut serde_json::Value| doc["trigger"]["next_fire_at"] = at.to_string().into();
	guild.edit_due(("triggers", "i.fire"), &key, at, change).await
}

/// What a trigger did so far, in order.
async fn firings(office: &Office, trigger: &TriggerId) -> Outcome<Vec<(FiringOutcome, Option<WorkItemId>, Moment)>> {
	let mut events = vec![];
	let mut query = EventQuery { after: Sequence::new(0), limit: Some(200), ..Default::default() };
	loop {
		let slice = office.person.list_events(&office.workspace.id, &query).await?;
		events.extend(slice.items);
		if !slice.more {
			break;
		}
		query.after = Some(slice.through);
	}
	let fired = events.into_iter().filter_map(|event| match event.body {
		EventBody::TriggerFiredEvent(fired) if fired.id == *trigger => {
			assert_eq!(event.actorid.as_deref(), Some(trigger.as_str()));
			assert_eq!(fired.reason, (fired.outcome == FiringOutcome::LeftOut).then_some(LeftOut::TooMany));
			Some((fired.outcome, fired.work_item_id, fired.fired_for.0))
		}
		_ => None,
	});
	Ok(fired.collect())
}

async fn after_firings(
	office: &Office,
	trigger: &TriggerId,
	count: usize,
) -> Outcome<Vec<(FiringOutcome, Option<WorkItemId>, Moment)>> {
	until("it fires", 20, async || Ok(Some(firings(office, trigger).await?).filter(|fired| fired.len() >= count))).await
}

async fn items(office: &Office) -> Outcome<Vec<WorkItem>> {
	let query = WorkItemQuery { limit: Some(200), ..Default::default() };
	Ok(office.person.list_work_items(&office.workspace.id, &query).await?.items)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_message_creates_work_once() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let key = random();
	let made = alice.create_trigger(id, &hook(&office), &key).await?;
	let secret = made.signing_secret.clone().ok_or("no secret")?.secret;
	assert_eq!(alice.create_trigger(id, &hook(&office), &key).await?, made, "a repeat gives the secret again");
	let trigger = &made.trigger.id;
	assert_eq!((made.trigger.enabled, made.trigger.next_fire_at), (true, None));
	assert_eq!(alice.get_trigger(id, trigger).await?, made.trigger);

	let first = send(&guild, message(trigger, &secret, "msg-1")).await?.map_err(|e| format!("{e:?}"))?;
	assert_eq!((first.outcome, &first.trigger_id), (FiringOutcome::Created, trigger));
	let item = alice.get_work_item(id, first.work_item_id.as_ref().ok_or("no work")?.as_str()).await?;
	assert_eq!(
		(item.title.as_str(), item.status, item.input),
		("Look at the news", Status::Queued, Some(json!({ "story": 7 })))
	);
	let labeled = WorkItemQuery { label: Some("news".into()), ..Default::default() };
	assert_eq!(alice.list_work_items(id, &labeled).await?.items[0].id, item.id);
	assert_eq!((item.created_by, &item.originator), (Actor::Trigger(trigger.clone()), &made.trigger.originator));
	// The agent takes it like any other work.
	office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await?;

	// The sender repeats it, also with another body and through another replica.
	let again = Message { replica: 1, signed: "1", sent: "1", ..message(trigger, &secret, "msg-1") };
	assert_eq!(send(&guild, again).await?, Ok(first.clone()));
	let mut racing = tokio::task::JoinSet::new();
	let guild = std::sync::Arc::new(guild);
	for n in 0..8 {
		let (guild, trigger) = (guild.clone(), trigger.clone());
		let secret = secret.clone();
		racing.spawn(async move {
			let wanted = Message { replica: n % 2, ..message(&trigger, &secret, "msg-2") };
			send(&guild, wanted).await.map_err(|e| e.to_string())
		});
	}
	let answers = racing.join_all().await;
	let work: BTreeSet<_> = answers.into_iter().map(|a| a.unwrap().unwrap().work_item_id.unwrap()).collect();
	assert_eq!((work.len(), items(&office).await?.len()), (1, 2));

	let forged = Err((401, Some(ErrorCode::SignatureInvalid)));
	let other = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
	for bad in [
		message(trigger, other, "msg-3"),
		Message { sent: r#"{"story": 8}"#, ..message(trigger, &secret, "msg-3") },
		Message { at: Moment::now().as_second() - 400, ..message(trigger, &secret, "msg-3") },
	] {
		let answer = send(&guild, bad).await?;
		assert_eq!(answer.as_ref().map_err(|(_, code)| code), forged.as_ref().map_err(|(_, code)| code));
	}
	let nobody: TriggerId = "trg_01kd2yq6v8w3x5z7a9b1c2d3e4".to_owned().try_into()?;
	assert_eq!(send(&guild, message(&nobody, &secret, "msg-3")).await?, Err((404, Some(ErrorCode::NotFound))));
	let large = json!("x".repeat(70_000)).to_string();
	let large = Message { signed: &large, sent: &large, ..message(trigger, &secret, "msg-3") };
	assert_eq!(send(&guild, large).await?, Err((413, Some(ErrorCode::PayloadTooLarge))));
	let broken = Message { signed: "{", sent: "{", ..message(trigger, &secret, "msg-3") };
	assert_eq!(send(&guild, broken).await?, Err((400, Some(ErrorCode::InvalidRequest))));
	assert_eq!(items(&office).await?.len(), 2);

	let shown = guild.all("triggers").await?[0].to_string() + &guild.all("firings").await?[0].to_string();
	assert!(!shown.contains(&secret) && !shown.contains("msg-1"));
	check_records(&guild).await?;
	std::sync::Arc::into_inner(guild).ok_or("still in use")?.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hook_keeps_the_numbers_in_a_check() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	let made = office.person.create_trigger(id, &hook(&office), &random()).await?;
	let secret = made.signing_secret.ok_or("no secret")?.secret;
	let body = r#"{"check":{"run":"test","with":{"n":1e5,"big":18446744073709551617}}}"#;
	let call = Message { signed: body, sent: body, ..message(&made.trigger.id, &secret, "numbers") };
	let item = send(&guild, call).await?.map_err(|e| format!("{e:?}"))?.work_item_id.ok_or("no work")?;
	let key = random();
	for _ in 0..2 {
		let (_, input) = office
			.worker(0)
			.claim_work_item_with_input::<Box<serde_json::value::RawValue>>(id, &item, &claim(None), &key)
			.await?;
		assert_eq!(input.unwrap().get(), body);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_id_of_a_message_counts_for_seven_days() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let made = office.person.create_trigger(&office.workspace.id, &hook(&office), &random()).await?;
	let secret = made.signing_secret.ok_or("no secret")?.secret;
	let fire = async || -> Outcome<Option<WorkItemId>> {
		let fired = send(&guild, message(&made.trigger.id, &secret, "msg-1")).await?;
		Ok(fired.map_err(|e| format!("{e:?}"))?.work_item_id)
	};
	let first = fire().await?;
	let firings = guild.data().await?.collection::<Document>("firings");
	let stored = firings.find_one(doc! {}).await?.ok_or("no firing")?;
	let received = Moment::now().as_millisecond() - 7 * 86_400_000 + 600_000;
	guild.edit("firings", stored.get_str("_id")?, |doc| doc["received_ms"] = received.into()).await?;
	assert_eq!(fire().await?, first);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_can_be_replaced_while_messages_arrive() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let made = alice.create_trigger(id, &hook(&office), &random()).await?;
	let trigger = &made.trigger.id;
	let first = made.signing_secret.ok_or("no secret")?.secret;
	let rotate = async |overlap| {
		let wanted = RotateSecret { overlap_seconds: Some(overlap) };
		Outcome::Ok(alice.rotate_trigger_secret(id, trigger, &wanted, &random()).await?.secret)
	};
	let started = std::time::Instant::now();
	let works = async |secret: &str| Outcome::Ok(send(&guild, message(trigger, secret, &random())).await?.is_ok());
	let second = rotate(3600).await?;
	assert!(works(&first).await? && works(&second).await?);
	let third = rotate(5).await?;
	tokio::time::sleep(std::time::Duration::from_secs(6)).await;
	assert!(!works(&first).await? && !works(&second).await? && works(&third).await?, "their time is over");
	let fourth = rotate(0).await?;
	assert!(!works(&third).await? && works(&fourth).await?);

	// Whoever has no secret uses up nothing, and the sender has 60 in a minute.
	// They get another one each second, so only the message that ends this is sure to be refused.
	let mut sent = 4;
	let last = loop {
		match send(&guild, message(trigger, &fourth, &random())).await? {
			Ok(_) if sent < 200 => sent += 1,
			last => break last,
		}
	};
	// If Valkey is slow, the replica adds up to 20 of its own.
	let most = 81 + started.elapsed().as_secs();
	assert!((60..=most).contains(&sent), "{sent} messages were taken, and at most {most} have room");
	assert_eq!(last, Err((429, Some(ErrorCode::RateLimited))));

	let plain = schedule(&office, "0 0 * * *", Missed::Skip, Overlap::Skip);
	let plain = alice.create_trigger(id, &plain, &random()).await?;
	assert_eq!(plain.signing_secret, None);
	let refused = alice.rotate_trigger_secret(id, &plain.trigger.id, &RotateSecret::default(), &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::InvalidState));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trigger_creates_nothing_while_the_queue_is_full() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_MAX_QUEUED_WORK_ITEMS", "1".into())]).await?;
	let office = open(&guild, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let made = alice.create_trigger(id, &hook(&office), &random()).await?;
	let secret = made.signing_secret.ok_or("no secret")?.secret;
	let hook = &made.trigger.id;
	let (cron, at) = daily(60);
	let wanted = schedule(&office, &cron, Missed::Skip, Overlap::Allow);
	let daily = alice.create_trigger(id, &wanted, &random()).await?.trigger;
	let sent = async || send(&guild, message(hook, &secret, "msg-1")).await;
	let take = async |item: &WorkItemId| office.worker(0).claim_work_item(id, item, &claim(None), &random()).await;
	let first = office.assign(0).await?.id;

	assert_eq!(sent().await?, Err((409, Some(ErrorCode::LimitReached))));
	let fired = firings(&office, hook).await?;
	assert_eq!((fired.len(), fired[0].0, &fired[0].1), (1, FiringOutcome::LeftOut, &None));
	due_since(&guild, &office, &daily.id, at).await?;
	assert_eq!(after_firings(&office, &daily.id, 1).await?, [(FiringOutcome::LeftOut, None, at)]);
	let now = alice.get_trigger(id, &daily.id).await?;
	assert_eq!((now.enabled, now.next_fire_at, now.last_fired_at), (true, daily.next_fire_at, None));
	assert_eq!(items(&office).await?.len(), 1);

	// With room again, both create work by themselves. The sender can repeat the same message.
	take(&first).await?;
	let second = sent().await?.map_err(|e| format!("{e:?}"))?;
	assert_eq!(second.outcome, FiringOutcome::Created);
	assert_eq!(sent().await?, Ok(second.clone()), "the message created work once");
	take(second.work_item_id.as_ref().ok_or("no work")?).await?;
	due_since(&guild, &office, &daily.id, at).await?;
	let fired = after_firings(&office, &daily.id, 2).await?;
	assert_eq!((fired[1].0, items(&office).await?.len()), (FiringOutcome::Created, 3));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_schedule_fires_once_on_two_replicas() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let mut triggers = vec![];
	let (cron, at) = daily(60);
	for _ in 0..12 {
		let wanted = schedule(&office, &cron, Missed::Skip, Overlap::Skip);
		let made = alice.create_trigger(id, &wanted, &random()).await?.trigger;
		let next = made.next_fire_at.ok_or("no next time")?.0;
		assert!(next == at + SignedDuration::from_hours(24), "{next}");
		triggers.push(made);
	}
	for trigger in &triggers {
		due_since(&guild, &office, &trigger.id, at).await?;
	}
	for before in &triggers {
		let fired = after_firings(&office, &before.id, 1).await?;
		let now = alice.get_trigger(id, &before.id).await?;
		assert_eq!((now.next_fire_at, now.last_fired_at), (before.next_fire_at, Some(Timestamp(at))));
		assert_eq!((fired.len(), fired[0].0, fired[0].2), (1, FiringOutcome::Created, at));
	}
	// One more look by both replicas creates nothing.
	tokio::time::sleep(std::time::Duration::from_secs(1)).await;
	let created: BTreeSet<_> = items(&office).await?.into_iter().map(|item| format!("{:?}", item.created_by)).collect();
	assert_eq!((created.len(), items(&office).await?.len()), (12, 12));

	// The work of the last time is open, so the next time is skipped. The work ends, and it fires again.
	let trigger = &triggers[0].id;
	due_since(&guild, &office, trigger, at).await?;
	let fired = after_firings(&office, trigger, 2).await?;
	assert_eq!((fired[1].0, &fired[1].1), (FiringOutcome::SkippedOverlap, &fired[0].1));
	let first = fired[0].1.as_ref().ok_or("no work")?;
	let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
	alice.close_work_item(id, first, &close, &random()).await?;
	due_since(&guild, &office, trigger, at).await?;
	let fired = after_firings(&office, trigger, 3).await?;
	assert_eq!(fired[2].0, FiringOutcome::Created);
	let allows = schedule(&office, &cron, Missed::Skip, Overlap::Allow);
	let now = alice.get_trigger(id, trigger).await?.revision;
	let wanted = UpdateTrigger { source: Some(allows.source), ..change() };
	alice.update_trigger(id, trigger, now, &wanted, &random()).await?;
	due_since(&guild, &office, trigger, at).await?;
	assert_eq!(after_firings(&office, trigger, 4).await?[3].0, FiringOutcome::Created);
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missed_time_is_skipped_or_made_up_once() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let (cron, late) = daily(2 * 3600);
	let three_days = late - SignedDuration::from_hours(72);
	for (missed, expected) in [(Missed::Skip, FiringOutcome::SkippedMissed), (Missed::FireOnce, FiringOutcome::Created)]
	{
		let made = alice.create_trigger(id, &schedule(&office, &cron, missed, Overlap::Skip), &random()).await?.trigger;
		due_since(&guild, &office, &made.id, three_days).await?;
		let fired = after_firings(&office, &made.id, 1).await?;
		assert_eq!((fired.len(), fired[0].0, fired[0].2), (1, expected, late), "{missed:?}");
		assert_eq!(alice.get_trigger(id, &made.id).await?.next_fire_at, made.next_fire_at);
	}
	// A little late is on time, and only those before it were missed.
	// The schedule has whole minutes, so this is up to 60 seconds longer ago. On time ends at 300.
	let (cron, at) = daily(120);
	let made =
		alice.create_trigger(id, &schedule(&office, &cron, Missed::Skip, Overlap::Skip), &random()).await?.trigger;
	due_since(&guild, &office, &made.id, at - SignedDuration::from_hours(48)).await?;
	let fired = after_firings(&office, &made.id, 2).await?;
	let outcomes: Vec<_> = fired.iter().map(|(outcome, _, at)| (*outcome, *at)).collect();
	let missed = (FiringOutcome::SkippedMissed, at - SignedDuration::from_hours(24));
	assert_eq!(outcomes, [missed, (FiringOutcome::Created, at)]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trigger_has_only_the_rights_of_its_originator() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, alice, bob, carol) =
		(&office.workspace.id, &office.person, person(&guild, "bob"), person(&guild, "carol"));
	for name in ["bob", "carol"] {
		alice.put_member(id, name, &role(Role::Member)).await?;
	}
	let open_to_all = PutAgent {
		name: "worker".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: Some(AgentAccess::Workspace),
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(5),
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	// The agent is Alice's own, so Bob cannot name it, and Alice cannot name it in a trigger of Bob.
	assert_eq!(code(bob.create_trigger(id, &hook(&office), &random()).await), Some(ErrorCode::Forbidden));
	let nobody = CreateTrigger { template: WorkTemplate { assignee: None, ..template(&office) }, ..hook(&office) };
	let theirs = bob.create_trigger(id, &nobody, &random()).await?;
	let trigger = &theirs.trigger.id;
	let secret = theirs.signing_secret.ok_or("no secret")?.secret;
	let named = UpdateTrigger { template: Some(template(&office)), ..change() };
	let refused = alice.update_trigger(id, trigger, Revision(1), &named, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::Forbidden));
	let rename = UpdateTrigger { name: Some("Mine".into()), ..change() };
	let refused = carol.update_trigger(id, trigger, Revision(1), &rename, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::Forbidden));
	let refused = office.runtime.create_trigger(id, &nobody, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::PersonRequired));
	assert_eq!(code(office.worker(0).list_triggers(id, &PageQuery::default()).await), Some(ErrorCode::Forbidden));
	assert_eq!(carol.list_triggers(id, &PageQuery::default()).await?.items.len(), 1);

	office.runtime.put_agent(id, &office.runtime_id, "w0", &open_to_all).await?;
	let now = alice.update_trigger(id, trigger, Revision(1), &named, &random()).await?;
	assert_eq!((now.revision, now.originator), (Revision(2), theirs.trigger.originator.clone()));
	let off = alice.create_trigger(id, &hook(&office), &random()).await?;
	let disable = UpdateTrigger { enabled: Some(false), ..change() };
	alice.update_trigger(id, &off.trigger.id, Revision(1), &disable, &random()).await?;
	let key = off.signing_secret.ok_or("no secret")?.secret;
	let refused = send(&guild, message(&off.trigger.id, &key, "off")).await?;
	assert_eq!(refused, Err((404, Some(ErrorCode::NotFound))), "a disabled trigger made work");
	let sent = async |message_id: &str| send(&guild, message(trigger, &secret, message_id)).await;
	let first = sent("one").await?.unwrap().work_item_id.unwrap();
	let item = alice.get_work_item(id, first.as_str()).await?;
	assert_eq!((item.status, item.assignee), (Status::Queued, template(&office).assignee));

	// The agent is closed to Bob again. Nothing is lost, and a person hears of it.
	let closed = PutAgent { access: Some(AgentAccess::Owner), ..open_to_all.clone() };
	office.runtime.put_agent(id, &office.runtime_id, "w0", &closed).await?;
	let second = sent("two").await?.unwrap().work_item_id.unwrap();
	let item = alice.get_work_item(id, second.as_str()).await?;
	assert_eq!((item.status, item.assignee), (Status::Waiting, None));
	let asked = bob.list_inbox(&InboxQuery::default()).await?.items;
	assert!(asked.iter().any(|entry| entry.work_item_id.as_ref() == Some(&second)), "nobody was told: {asked:?}");

	// With the role `viewer` Bob can give no work, and neither can the trigger.
	alice.put_member(id, "bob", &role(Role::Viewer)).await?;
	assert_eq!(sent("three").await?, Err((404, Some(ErrorCode::NotFound))));
	let now = alice.get_trigger(id, trigger).await?;
	assert_eq!((now.enabled, now.revision), (false, Revision(3)));
	assert_eq!(sent("one").await?.unwrap().work_item_id, Some(first), "a repeat gets the first answer");
	let enable = UpdateTrigger { enabled: Some(true), ..change() };
	let refused = alice.update_trigger(id, trigger, now.revision, &enable, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::InvalidState));
	alice.put_member(id, "bob", &role(Role::Member)).await?;
	let now = bob.update_trigger(id, trigger, now.revision, &enable, &random()).await?;
	assert!(now.enabled && sent("four").await?.is_ok());

	// Whoever leaves takes their triggers out, also the schedules.
	let (cron, at) = daily(60);
	let plain = schedule(&office, &cron, Missed::Skip, Overlap::Skip);
	let plain = CreateTrigger { source: plain.source, ..nobody.clone() };
	let plain = bob.create_trigger(id, &plain, &random()).await?.trigger;
	alice.remove_member(id, "bob").await?;
	for trigger in [trigger, &plain.id] {
		let now = alice.get_trigger(id, trigger).await?;
		assert_eq!((now.enabled, now.next_fire_at), (false, None));
	}
	assert_eq!(sent("five").await?, Err((404, Some(ErrorCode::NotFound))));
	due_since(&guild, &office, &plain.id, at).await?;
	// No replica hears of this change, and each looks every 5 seconds.
	tokio::time::sleep(std::time::Duration::from_secs(6)).await;
	assert_eq!(firings(&office, &plain.id).await?, []);
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_leader_chooses_when_the_role_of_a_trigger_is_gone() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let is = |n: usize| Party::Agent(office.agents[n].id.clone());
	let tester = DepartmentRole { name: "Tester".into(), members: vec![is(1)], ..Default::default() };
	let wanted = CreateDepartment {
		name: "Quality".into(),
		description: String::new(),
		instructions: String::new(),
		leader: leads(&is(0)),
		members: vec![is(1)],
		roles: vec![tester],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let department = alice.create_department(id, &wanted, &random()).await?;
	let to = |role: &str| Some(Assignee::Department { id: department.id.clone(), role: Some(role.into()) });
	let by = |role: &str| ReviewPolicy::Leader { role: Some(role.into()) };
	let work = |role, review| WorkTemplate { assignee: to(role), review: by(review), ..template(&office) };
	let with = |role, review| CreateTrigger { template: work(role, review), ..hook(&office) };
	assert_eq!(wrong(alice.create_trigger(id, &with("Writer", "Tester"), &random()).await), "/template/assignee/role");
	assert_eq!(wrong(alice.create_trigger(id, &with("Tester", "Writer"), &random()).await), "/template/review/role");
	let made = alice.create_trigger(id, &with("Tester", "tester"), &random()).await?;
	let revision = made.trigger.revision;
	let (trigger, secret) = (made.trigger.id, made.signing_secret.ok_or("no secret")?.secret);
	let fired = async |message_id: &str| -> Outcome<WorkItem> {
		let firing = send(&guild, message(&trigger, &secret, message_id)).await?.map_err(|e| format!("{e:?}"))?;
		Ok(alice.get_work_item(id, firing.work_item_id.ok_or("it created nothing")?.as_str()).await?)
	};
	let item = fired("one").await?;
	assert_eq!((&item.assignee, item.holds.as_slice()), (&to("Tester"), [].as_slice()));
	office.worker(1).claim_work_item(id, &item.id, &claim(None), &random()).await?;

	let none = UpdateDepartment { roles: Some(vec![]), ..Default::default() };
	alice.update_department(id, &department.id, department.revision, &none, &random()).await?;
	let item = fired("two").await?;
	assert_eq!((item.assignee, item.holds), (to("Tester"), vec![Hold::Unrouted]));
	let query = AskQuery { work_item_id: Some(item.id), ..Default::default() };
	let asked = alice.list_asks(id, &query).await?.items;
	assert_eq!(asked.iter().map(|ask| &ask.to).collect::<Vec<_>>(), [&is(0)]);

	// The template can still change, but not to another role that is not there.
	let change = |template| UpdateTrigger { template: Some(template), ..Default::default() };
	let titled = |review| change(WorkTemplate { title: "Another".into(), ..work("Tester", review) });
	assert_eq!(
		wrong(alice.update_trigger(id, &trigger, revision, &titled("Writer"), &random()).await),
		"/template/review/role"
	);
	let nowhere = change(WorkTemplate { review: by("tester"), ..template(&office) });
	assert_eq!(wrong(alice.update_trigger(id, &trigger, revision, &nowhere, &random()).await), "/template/review/type");
	alice.update_trigger(id, &trigger, revision, &titled("tester"), &random()).await?;
	let item = fired("three").await?;
	assert_eq!((&*item.title, item.review), ("Another", by("tester")));
	guild.clean().await
}

/// Alice's agent reviews what Bob's trigger creates, until its `access` leaves him out.
#[tokio::test(flavor = "multi_thread")]
async fn the_reviewer_of_a_trigger_follows_the_rule_of_its_assignee() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let (id, alice, bob) = (&office.workspace.id, &office.person, person(&guild, "bob"));
	let him = alice.put_member(id, "bob", &role(Role::Member)).await?.id;
	let put = async |access: &str| -> Outcome {
		let owner = json!({ "type": "person", "id": "alice" });
		let agent = json!({ "name": "reviewer", "access": access, "owner": owner });
		office.runtime.put_agent(id, &office.runtime_id, "w0", &serde_json::from_value(agent)?).await?;
		Ok(())
	};
	put("workspace").await?;
	let agent = Party::Agent(office.agents[0].id.clone());
	let wanted = WorkTemplate {
		assignee: Some(Assignee::Member(him)),
		review: ReviewPolicy::Reviewer { reviewer: agent.clone() },
		..template(&office)
	};
	let made = CreateTrigger { template: wanted.clone(), ..hook(&office) };
	let made = bob.create_trigger(id, &made, &random()).await?;
	let (trigger, secret) = (made.trigger, made.signing_secret.ok_or("no secret")?.secret);
	let reviewer = async |message_id: &str| -> Outcome<Party> {
		let fired = send(&guild, message(&trigger.id, &secret, message_id)).await?;
		let item = fired.map_err(|refused| format!("{refused:?}"))?.work_item_id.ok_or("no work")?;
		let run = Held::from(&bob.claim_work_item(id, &item, &claim(None), &random()).await?);
		let done: Submit = serde_json::from_value(json!({ "result": { "summary": "Done" } }))?;
		let done = bob.submit_run(&run, &done, &random()).await?;
		let about = AskQuery { work_item_id: Some(item), ..Default::default() };
		let ask = alice.list_asks(id, &about).await?.items.pop().ok_or("nobody reviews")?;
		assert_eq!(done.review, ReviewPolicy::Reviewer { reviewer: ask.to.clone() });
		Ok(ask.to)
	};
	assert_eq!(reviewer("one").await?, agent);

	put("owner").await?;
	let contact = alice.get_workspace(id).await?.escalation_contact;
	assert_eq!(reviewer("two").await?, Party::Member(contact));
	let other = WorkTemplate { goal: "Say what is old".into(), ..wanted.clone() };
	let other = UpdateTrigger { template: Some(other), ..change() };
	let now = alice.get_trigger(id, &trigger.id).await?.revision;
	assert_eq!(code(bob.update_trigger(id, &trigger.id, now, &other, &random()).await), Some(ErrorCode::Forbidden));
	let form = UpdateTrigger { name: Some("Weekly".into()), template: Some(wanted), ..change() };
	assert_eq!(bob.update_trigger(id, &trigger.id, now, &form, &random()).await?.name, "Weekly");
	put("workspace").await?;
	assert_eq!(reviewer("three").await?, agent);
	check_records(&guild).await?;
	guild.clean().await
}

/// Alice is the escalation contact and does the work of both triggers. Nobody can review them any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_contact_who_does_the_work_of_a_trigger_does_not_get_its_review() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let (id, alice, bob) = (&office.workspace.id, &office.person, person(&guild, "bob"));
	let him = alice.put_member(id, "bob", &role(Role::Member)).await?.id;
	let her = alice.get_workspace(id).await?.escalation_contact;
	let open = json!({ "name": "reviewer", "access": "workspace", "owner": { "type": "person", "id": "alice" } });
	office.runtime.put_agent(id, &office.runtime_id, "w0", &serde_json::from_value(open)?).await?;
	let wanted = WorkTemplate {
		assignee: Some(Assignee::Member(her.clone())),
		review: ReviewPolicy::Reviewer { reviewer: Party::Agent(office.agents[0].id.clone()) },
		..template(&office)
	};
	let wanted = CreateTrigger { template: wanted, ..hook(&office) };
	let mut made = vec![];
	for (originator, reviewer) in [(&bob, him), (alice, her)] {
		let made_by = originator.create_trigger(id, &wanted, &random()).await?;
		made.push((made_by.trigger.id, made_by.signing_secret.ok_or("no secret")?.secret, Party::Member(reviewer)));
	}
	office.runtime.archive_agent(id, &office.runtime_id, "w0").await?;

	let mut decides = vec![];
	for (trigger, secret, reviewer) in made {
		let fired = send(&guild, message(&trigger, &secret, "one")).await?.map_err(|refused| format!("{refused:?}"))?;
		let item = fired.work_item_id.ok_or("no work")?;
		let run = Held::from(&alice.claim_work_item(id, &item, &claim(None), &random()).await?);
		let done: Submit = serde_json::from_value(json!({ "result": { "summary": "Done" } }))?;
		let done = alice.submit_run(&run, &done, &random()).await?;
		assert_eq!(done.review, ReviewPolicy::Reviewer { reviewer: reviewer.clone() });
		let about = AskQuery { work_item_id: Some(item), ..Default::default() };
		let ask = alice.list_asks(id, &about).await?.items.pop().ok_or("nobody decides")?;
		assert_eq!(ask.to, reviewer);
		decides.push(matches!(ask.body, AskBody::Review { .. }));
	}
	assert_eq!(decides, [true, false], "nobody reviews their own work");
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_trigger_is_gone_and_its_work_stays() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let made = alice.create_trigger(id, &hook(&office), &random()).await?;
	let (trigger, secret) = (made.trigger.id, made.signing_secret.ok_or("no secret")?.secret);
	let firing = send(&guild, message(&trigger, &secret, "one")).await?.map_err(|e| format!("{e:?}"))?;
	let item = firing.work_item_id.ok_or("it created nothing")?;

	for (name, may) in [("bob", Role::Member), ("carol", Role::Admin)] {
		alice.put_member(id, name, &role(may)).await?;
	}
	assert_eq!(code(person(&guild, "bob").delete_trigger(id, &trigger).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(office.runtime.delete_trigger(id, &trigger).await), Some(ErrorCode::PersonRequired));
	person(&guild, "carol").delete_trigger(id, &trigger).await?;
	alice.delete_trigger(id, &trigger).await?;

	assert_eq!(code(alice.get_trigger(id, &trigger).await), Some(ErrorCode::NotFound));
	assert!(alice.list_triggers(id, &PageQuery::default()).await?.items.is_empty());
	let late = send(&guild, message(&trigger, &secret, "two")).await?;
	assert_eq!(late.map_err(|(status, _)| status).unwrap_err(), 404);
	let kept = alice.get_work_item(id, item.as_str()).await?;
	assert_eq!((kept.status, kept.created_by), (Status::Queued, Actor::Trigger(trigger.clone())));

	let about = EventQuery { limit: Some(200), ..Default::default() };
	let mut events = alice.list_events(id, &about).await?.items;
	events.retain(|event| matches!(&event.body, EventBody::TriggerUpdated(_)) && event.subject == trigger.as_str());
	let told: Vec<_> = events
		.iter()
		.map(|event| match &event.body {
			EventBody::TriggerUpdated(told) => {
				(told.change.revision.0, told.enabled, told.deleted, told.change.fields.concat())
			}
			_ => unreachable!(),
		})
		.collect();
	let (created, deleted) = ((1, true, false, String::new()), (2, false, true, "deleted".into()));
	assert_eq!(told, [created, deleted], "a repeat tells nothing");
	let audit = alice.list_audit(id, &PageQuery::default()).await?.items;
	assert!(audit.iter().any(|r| r.operation == "deleteTrigger" && r.target == trigger.as_str()));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trigger_that_cannot_work_is_refused() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let make = async |wanted: CreateTrigger| alice.create_trigger(id, &wanted, &random()).await;
	let at = |cron: &str| schedule(&office, cron, Missed::Skip, Overlap::Skip);
	for cron in ["* * * * *", "0 0 30 2 *", "one two three"] {
		assert_eq!(wrong(make(at(cron)).await), "/source/cron", "{cron}");
	}
	let mut there = at("0 0 * * *");
	if let TriggerSource::Schedule { time_zone, .. } = &mut there.source {
		*time_zone = "Mars/Olympus".into();
	}
	assert_eq!(wrong(make(there).await), "/source/time_zone");
	let gone = "dep_01kd2yq6v8w3x5z7a9b1c2d3e4".to_owned().try_into()?;
	let lost =
		CreateTrigger { template: WorkTemplate { department_id: Some(gone), ..template(&office) }, ..hook(&office) };
	assert_eq!(wrong(make(lost).await), "/template/department_id");

	let made = make(at("0 0 * * *")).await?.trigger;
	let update = async |wanted: UpdateTrigger| {
		let now = alice.get_trigger(id, &made.id).await?.revision;
		alice.update_trigger(id, &made.id, now, &wanted, &random()).await
	};
	let other = UpdateTrigger { source: Some(TriggerSource::Webhook), ..change() };
	assert_eq!(code(update(other).await), Some(ErrorCode::InvalidState));
	let stale = alice.update_trigger(id, &made.id, Revision(7), &change(), &random()).await;
	assert_eq!(code(stale), Some(ErrorCode::RevisionMismatch));
	let paused = update(UpdateTrigger { enabled: Some(false), ..change() }).await?;
	assert_eq!((paused.enabled, paused.next_fire_at), (false, None));
	let later = update(UpdateTrigger { source: Some(at("0 12 * * *").source), ..change() }).await?;
	assert_eq!(later.next_fire_at, None, "a disabled schedule has no next time");
	let back = update(UpdateTrigger { enabled: Some(true), ..change() }).await?;
	assert!(back.next_fire_at.is_some_and(|at| at.0 > Moment::now()));
	assert_eq!(update(change()).await?, back, "a change of nothing is none");
	let audit = alice.list_audit(id, &PageQuery::default()).await?.items;
	let enabled = audit.iter().find(|r| r.operation == "updateTrigger" && r.fields == ["enabled", "switched_off"]);
	assert_eq!(enabled.ok_or("no audit record")?.target, made.id.as_str());

	let many = (0..198).map(|n| doc! { "_id": format!("{id}/other-{n}"), "i": { "workspace": id.to_string() } });
	guild.data().await?.collection::<Document>("triggers").insert_many(many).await?;
	make(at("0 0 * * *")).await?;
	full(make(at("0 0 * * *")).await, StopReason::TriggersPerWorkspace);
	alice.delete_trigger(id, &made.id).await?;
	make(at("0 0 * * *")).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_schedule_keeps_its_failure_policies_when_a_client_omits_them() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let (cron, at) = daily(60);
	let mut wanted = schedule(&office, &cron, Missed::Skip, Overlap::Skip);
	wanted.template.blocker_failed = Some(BlockerFailed::Cancel);
	wanted.template.on_failure = Some(OnFailure::End);
	let made = person.create_trigger(id, &wanted, &random()).await?.trigger;
	let mut older = template(&office);
	older.title = "New title".into();
	let patch = UpdateTrigger { template: Some(older), ..change() };
	let updated = person.update_trigger(id, &made.id, made.revision, &patch, &random()).await?;
	due_since(&guild, &office, &made.id, at).await?;
	let fired = after_firings(&office, &made.id, 1).await?;
	let item = person.get_work_item(id, fired[0].1.as_ref().unwrap().as_str()).await?;
	assert_eq!(item.title, updated.template.title);
	assert_eq!((item.blocker_failed, item.on_failure), (BlockerFailed::Cancel, OnFailure::End));
	let mut reset = updated.template;
	reset.blocker_failed = Some(BlockerFailed::Ask);
	reset.on_failure = Some(OnFailure::Ask);
	let patch = UpdateTrigger { template: Some(reset), ..change() };
	let now = person.get_trigger(id, &made.id).await?;
	let edited = person.update_trigger(id, &made.id, now.revision, &patch, &random()).await?.template;
	assert_eq!((edited.blocker_failed, edited.on_failure), (Some(BlockerFailed::Ask), Some(OnFailure::Ask)));
	guild.clean().await
}
