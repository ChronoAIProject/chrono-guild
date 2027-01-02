//! Messages between agents, and from people, while the work goes on.

mod support;

use std::collections::BTreeSet;

use futures_util::future::join_all;
use guild_client::{
	Client, Error, Events, Held,
	contract::{
		ask::StopReason,
		common::{Actor, Limits, PageQuery, Party, Timestamp},
		error::ErrorCode,
		event::{Event, EventBody, GuidanceChanged},
		ids::WorkItemId,
		lifecycle::{Cause, Status},
		operation::EventQuery,
		org::{PutMember, Role},
		request::Received,
		runtime::*,
		work::*,
	},
};
use support::*;

const PLACE: &str = "chat-7f3a";

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, agents, 5).await?;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	office.person.put_connection(&office.workspace.id, &office.runtime_id, &scopes).await?;
	Ok(office)
}

fn message(text: &str, to: Recipient) -> SendGuidance {
	SendGuidance { text: text.into(), to, restart: false }
}

/// Repeats what may be repeated, like a worker does.
async fn send(from: &Client, office: &Office, item: &WorkItemId, body: &SendGuidance) -> Result<SentGuidance, Error> {
	let key = random();
	loop {
		match from.send_guidance(&office.workspace.id, item, body, &key).await {
			Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
			done => return done,
		}
	}
}

fn listening() -> Claim {
	Claim { lease_seconds: Some(120), accepts_guidance: true }
}

fn time_pause() -> Pause {
	let until = Timestamp(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1));
	Pause { until: WaitFor::Time { until }, continuation: None, usage: None }
}

/// Creates a work item for the agent, under a parent that the caller holds, and claims it.
async fn begin(
	office: &Office,
	giver: &Client,
	agent: usize,
	parent: Option<&WorkItemId>,
	how: &Claim,
) -> Outcome<Briefing> {
	let mut task = office.task(agent);
	task.parent_id = parent.cloned();
	let item = giver.create_work_item(&office.workspace.id, &task, &random()).await?;
	Ok(office.worker(agent).claim_work_item(&office.workspace.id, &item.id, how, &random()).await?)
}

/// The next event about a message, with its actor.
async fn heard(stream: &mut Events) -> Outcome<(String, GuidanceChanged)> {
	loop {
		let event = next(stream, 5).await?.ok_or("the stream closed")?;
		if let EventBody::GuidanceSent(message) = event.body {
			return Ok((event.actorid.unwrap_or_default(), message));
		}
	}
}

async fn pending(reader: &Client, office: &Office, item: &WorkItemId) -> Outcome<Vec<Guidance>> {
	let query = GuidanceQuery { state: Some(GuidanceState::Pending), ..Default::default() };
	Ok(reader.list_guidance(&office.workspace.id, item, &query).await?.items)
}

async fn all_events(office: &Office) -> Outcome<Vec<Event>> {
	let mut query = EventQuery { limit: Some(200), ..Default::default() };
	let mut all = vec![];
	loop {
		let slice = office.person.list_events(&office.workspace.id, &query).await?;
		all.extend(slice.items);
		query.after = Some(slice.through);
		if !slice.more {
			return Ok(all);
		}
	}
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

/// The holder of a parent, a neighbour and a person each reach a running turn, and the worker answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_arrives_in_the_running_turn() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let id = &office.workspace.id;
	let mut stream = office.runtime.stream_runtime_events(&office.runtime_id).await?;
	let root = begin(&office, &office.person, 0, None, &listening()).await?;
	let lead = office.worker(0).during(&Held::from(&root));
	let one = begin(&office, &lead, 1, Some(&root.work_item.id), &listening()).await?;
	// A person creates this child, so the agent reaches it only because it holds the parent.
	let two = begin(&office, &office.person, 2, Some(&root.work_item.id), &listening()).await?;
	let (first, second) = (office.worker(1).during(&Held::from(&one)), office.worker(2).during(&Held::from(&two)));
	assert_eq!(two.peers.iter().map(|p| &p.work_item_id).collect::<Vec<_>>(), [&one.work_item.id]);

	let senders = [
		(&lead, &one, Some(&root.work_item.id), office.agents[0].id.as_str()),
		(&lead, &two, Some(&root.work_item.id), office.agents[0].id.as_str()),
		(&second, &one, Some(&two.work_item.id), office.agents[2].id.as_str()),
		(&office.person, &one, None, ""),
		(&first, &two, Some(&one.work_item.id), office.agents[1].id.as_str()),
	];
	for (from, to, held, actor) in senders {
		let SentGuidance { guidance: sent, effect } =
			send(from, &office, &to.work_item.id, &message("Mind the gap", Recipient::Worker)).await?;
		assert_eq!(effect, Some(GuidanceEffect::Told));
		assert_eq!((sent.from_work_item_id.as_ref(), &sent.to, sent.state), (held, &None, GuidanceState::Pending));
		let (by, event) = heard(&mut stream).await?;
		assert_eq!((event.id, event.run_id.as_ref()), (sent.id.clone(), Some(&to.run.id)));
		assert!(actor.is_empty() || by == actor);
		let reader = if to.run.id == one.run.id { &first } else { &second };
		let read = pending(reader, &office, &to.work_item.id).await?;
		assert_eq!(read, std::slice::from_ref(&sent));
		for _ in 0..2 {
			let taken = reader.take_guidance(id, &to.work_item.id, &sent.id).await?;
			assert_eq!((taken.state, taken.taken_by.as_ref()), (GuidanceState::Taken, Some(&to.run.id)));
		}
		assert!(pending(reader, &office, &to.work_item.id).await?.is_empty());
	}

	// The worker writes to whoever gave it the work. That arrives in the run on the parent.
	let SentGuidance { guidance: sent, effect } =
		send(&first, &office, &one.work_item.id, &message("Which gap?", Recipient::Requester)).await?;
	assert_eq!(effect, Some(GuidanceEffect::Told));
	assert_eq!(
		(&sent.to, &sent.from_work_item_id),
		(&Some(office.agents[0].id.clone()), &Some(one.work_item.id.clone()))
	);
	let (_, event) = heard(&mut stream).await?;
	assert_eq!((event.to, event.run_id), (sent.to.clone(), Some(root.run.id.clone())));
	// Only the agent in `to` can take it, and it needs no run.
	let refused = first.take_guidance(id, &one.work_item.id, &sent.id).await;
	assert_eq!(code(refused), Some(ErrorCode::Forbidden));
	assert_eq!(code(second.take_guidance(id, &one.work_item.id, &sent.id).await), Some(ErrorCode::NotFound));
	assert_eq!(office.worker(0).take_guidance(id, &one.work_item.id, &sent.id).await?.taken_by, None);

	for briefing in [&root, &one, &two] {
		let run = office.person.get_run(id, &briefing.run.id).await?;
		assert_eq!((run.state, run.fence), (RunState::Active, briefing.run.fence));
	}
	// Each sender hears once that its message was taken, also the neighbour.
	let taken = |events: &[Event]| events.iter().filter(|e| matches!(e.body, EventBody::GuidanceTaken(_))).count();
	assert_eq!(taken(&all_events(&office).await?), 6);
	let query = EventQuery { limit: Some(200), ..Default::default() };
	let beside = second.list_events(id, &query).await?.items;
	let about = |e: &&Event| matches!(&e.body, EventBody::GuidanceTaken(m) if m.work_item_id == one.work_item.id);
	assert_eq!(beside.iter().filter(about).count(), 1);
	guild.clean().await
}

/// The requester works on something else. The message goes to that turn, if it takes messages.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_reaches_a_busy_requester() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let mut stream = office.runtime.stream_runtime_events(&office.runtime_id).await?;
	let given = begin(&office, &office.worker(0), 1, None, &listening()).await?;
	let worker = office.worker(1).during(&Held::from(&given));
	let busy = begin(&office, &office.person, 0, None, &listening()).await?;
	begin(&office, &office.person, 0, None, &claim(None)).await?;
	let sent = send(&worker, &office, &given.work_item.id, &message("Done soon", Recipient::Requester)).await?.guidance;
	let (_, event) = heard(&mut stream).await?;
	assert_eq!((event.id, event.run_id, event.creator_ref), (sent.id, Some(busy.run.id), None));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_waits_for_the_next_briefing() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let item = office.worker(0).create_work_item(id, &office.task(1), &random()).await?;
	let SentGuidance { guidance: sent, effect } =
		send(&office.person, &office, &item.id, &message("Start with the roof", Recipient::Worker)).await?;
	assert_eq!(effect, Some(GuidanceEffect::NextStart));
	assert_eq!(office.person.get_work_item(id, item.id.as_str()).await?.status, Status::Queued);

	// The first worker dies before it confirms the message. The next one gets it again.
	let first = office.worker(1).claim_work_item(id, &item.id, &claim(Some(30)), &random()).await?;
	assert_eq!(first.guidance, std::slice::from_ref(&sent));
	let SentGuidance { guidance: more, effect } =
		send(&office.person, &office, &item.id, &message("Then the door", Recipient::Worker)).await?;
	assert_eq!(effect, Some(GuidanceEffect::NextStart));
	let note = message("I will", Recipient::Requester);
	let answer = send(&office.worker(1).during(&Held::from(&first)), &office, &item.id, &note).await?.guidance;
	let again = until("the next worker gets it", 60, async || {
		let next = office.worker(1).claim_work_item(id, &item.id, &claim(None), &random()).await;
		Ok(next.ok())
	});
	let again = again.await?;
	assert_ne!(again.run.id, first.run.id);
	assert_eq!(again.guidance, [sent, more]);
	let holding = office.worker(1).during(&Held::from(&again));
	for message in &again.guidance {
		holding.take_guidance(id, &item.id, &message.id).await?;
	}

	// Messages and events of an older version have only `to`, and the same reader finds the same in them.
	let to = Party::Agent(office.agents[0].id.clone());
	assert_eq!((&answer.recipient, &again.guidance[0].recipient), (&Some(to.clone()), &None));
	let forget = |doc: &mut serde_json::Value| drop(doc["guidance"].as_object_mut().unwrap().remove("recipient"));
	guild.edit("guidance", &format!("{id}/{}", answer.id), forget).await?;
	let all = all_events(&office).await?;
	let about = |event: &&Event| matches!(&event.body, EventBody::GuidanceSent(sent) if sent.id == answer.id);
	let event = all.iter().find(about).ok_or("nobody was told")?;
	let forget = |doc: &mut serde_json::Value| {
		drop(doc.pointer_mut("/event/data").unwrap().as_object_mut().unwrap().remove("recipient"));
	};
	guild.edit("events", &format!("{id}/{:019}", event.sequence.get()), forget).await?;
	assert_eq!(all_events(&office).await?, all);
	let EventBody::GuidanceSent(told) = &event.body else { unreachable!() };
	assert_eq!(told.recipient, Some(to));
	assert!(pending(&office.person, &office, &item.id).await?.contains(&answer));

	// The requester held no run and named no place. It reads the answer with whatever it does next.
	let other = begin(&office, &office.person, 0, None, &claim(None)).await?;
	assert_eq!(other.guidance, std::slice::from_ref(&answer));
	office.worker(0).take_guidance(id, &item.id, &answer.id).await?;
	assert!(begin(&office, &office.person, 0, None, &claim(None)).await?.guidance.is_empty());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_creator_outside_a_run_gets_the_message_at_its_place() -> Outcome {
	let guild = Guild::start(2).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 3, 5).await?;
	let id = &office.workspace.id;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	office.person.put_connection(id, &office.runtime_id, &scopes).await?;
	let mut task = office.task(1);
	task.creator_ref = Some(PLACE.into());
	let item = office.worker(0).create_work_item(id, &task, &random()).await?;
	let run = office.worker(1).claim_work_item(id, &item.id, &listening(), &random()).await?;
	let worker = office.worker(1).during(&Held::from(&run));
	let SentGuidance { guidance: sent, effect } =
		send(&worker, &office, &item.id, &message("Red or blue?", Recipient::Requester)).await?;
	assert_eq!(effect, None);
	let pushed = until("the push arrives", 10, async || {
		let attempts = receiver.attempts(&office.secret)?;
		Ok(attempts.iter().flat_map(|(push, _, _)| &push.events).find_map(|event| match event {
			Received::Known(event) => match &event.body {
				EventBody::GuidanceSent(message) if message.id == sent.id => Some(message.clone()),
				_ => None,
			},
			_ => None,
		}))
	});
	let pushed = pushed.await?;
	assert_eq!((pushed.creator_ref.as_deref(), pushed.run_id, pushed.to), (Some(PLACE), None, sent.to.clone()));

	// Neither the worker nor another agent of this runtime can take it, or learns the place.
	assert_eq!(code(worker.take_guidance(id, &item.id, &sent.id).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(office.worker(2).take_guidance(id, &item.id, &sent.id).await), Some(ErrorCode::NotFound));
	let query = EventQuery { limit: Some(200), ..Default::default() };
	for reader in [&office.person, &worker] {
		assert!(!serde_json::to_string(&reader.list_events(id, &query).await?)?.contains(PLACE));
	}
	let taken = office.worker(0).take_guidance(id, &item.id, &sent.id).await?;
	assert_eq!((taken.state, taken.taken_by), (GuidanceState::Taken, None));
	assert!(begin(&office, &office.person, 0, None, &claim(None)).await?.guidance.is_empty());

	// A message to the worker is not for the creator's place.
	let back = send(&office.worker(0), &office, &item.id, &message("Blue", Recipient::Worker)).await?.guidance;
	let events = office.worker(0).list_events(id, &query).await?.items;
	let place = events.iter().find_map(|e| match &e.body {
		EventBody::GuidanceSent(message) if message.id == back.id => Some(message.creator_ref.clone()),
		_ => None,
	});
	assert_eq!(place, Some(None));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_else_can_send_or_take() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 4).await?;
	let id = &office.workspace.id;
	let root = begin(&office, &office.person, 0, None, &listening()).await?;
	let lead = office.worker(0).during(&Held::from(&root));
	let child = begin(&office, &lead, 1, Some(&root.work_item.id), &listening()).await?;
	let worker = office.worker(1).during(&Held::from(&child));
	let below = begin(&office, &worker, 2, Some(&child.work_item.id), &listening()).await?;
	let far = begin(&office, &office.person, 3, None, &listening()).await?;
	let stranger = office.worker(3).during(&Held::from(&far));
	let sent = send(&office.person, &office, &child.work_item.id, &message("Go", Recipient::Worker)).await?.guidance;

	// Someone who is not beside, above or below cannot tell the work from work that is not there.
	let nothing = WorkItemId::try_from("wrk_01jzzzzzzzzzzzzzzzzzzzzzzz".to_owned())?;
	let mut answers = BTreeSet::new();
	for from in [&stranger, &office.worker(3), &office.runtime.as_runtime(&office.runtime_id)] {
		for to in [Recipient::Worker, Recipient::Requester] {
			let refusal = send(from, &office, &nothing, &message("Hi", to)).await.unwrap_err();
			let Error::Refused(refusal) = refusal else { return Err("no refusal".into()) };
			answers.insert(format!("{:?} {}", refusal.problem.code, refusal.problem.detail));
		}
	}
	for item in [&root.work_item.id, &child.work_item.id, &below.work_item.id] {
		for to in [Recipient::Worker, Recipient::Requester] {
			let refusal = send(&stranger, &office, item, &message("Hi", to)).await.unwrap_err();
			let Error::Refused(refusal) = refusal else { return Err("no refusal".into()) };
			answers.insert(format!("{:?} {}", refusal.problem.code, refusal.problem.detail));
		}
		assert_eq!(code(stranger.take_guidance(id, item, &sent.id).await), Some(ErrorCode::NotFound));
	}
	assert_eq!(answers.len(), 1, "{answers:?}");

	let to_worker = message("Hi", Recipient::Worker);
	let to_requester = message("Hi", Recipient::Requester);
	// The worker of the child writes to its own parent with `requester` only.
	assert_eq!(code(send(&worker, &office, &root.work_item.id, &to_worker).await), Some(ErrorCode::NotFound));
	assert_eq!(code(send(&lead, &office, &child.work_item.id, &to_requester).await), Some(ErrorCode::Forbidden));
	// Two levels below is not a child.
	assert_eq!(code(send(&lead, &office, &below.work_item.id, &to_worker).await), Some(ErrorCode::NotFound));
	// Without the run, the holder cannot prove its place.
	let bare = send(&office.worker(1), &office, &child.work_item.id, &to_requester).await;
	assert_eq!(code(bare), Some(ErrorCode::PreconditionRequired));
	// The person is no agent, so there is nobody to answer.
	assert_eq!(code(send(&lead, &office, &root.work_item.id, &to_requester).await), Some(ErrorCode::InvalidState));
	let restart = SendGuidance { restart: true, ..to_worker.clone() };
	assert_eq!(code(send(&lead, &office, &child.work_item.id, &restart).await), Some(ErrorCode::Forbidden));

	// An old run proves nothing, and closed work takes no messages. Nothing was stored.
	let wanted = Release { reason: String::new(), counts: false, continuation: None, usage: None };
	office.worker(2).release_run(&Held::from(&below), &wanted, &random()).await?;
	let old = office.worker(2).during(&Held::from(&below));
	assert_eq!(code(send(&old, &office, &below.work_item.id, &to_requester).await), Some(ErrorCode::StaleFence));
	let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
	office.person.close_work_item(id, &below.work_item.id, &close, &random()).await?;
	assert_eq!(code(send(&worker, &office, &below.work_item.id, &to_worker).await), Some(ErrorCode::InvalidState));
	assert_eq!(guild.all("guidance").await?.len(), 1);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_that_answer_each_other_stop_at_the_limit() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let mut task = office.task(1);
	task.limits = Limits { max_messages: Some(12), ..Default::default() };
	let first = office.worker(0).create_work_item(id, &task, &random()).await?;
	let mut task = office.task(1);
	task.follows_id = Some(first.id.clone());
	let second = office.worker(0).create_work_item(id, &task, &random()).await?;
	let mut runs = vec![];
	for item in [&first, &second] {
		runs.push(office.worker(1).claim_work_item(id, &item.id, &listening(), &random()).await?);
	}

	// Both agents write in both roots of one line, all at once and through both replicas.
	let creator = office.worker(0);
	let workers: Vec<_> = runs.iter().map(|run| office.worker(1).during(&Held::from(run))).collect();
	let (ask, answer) = (message("And?", Recipient::Worker), message("Well.", Recipient::Requester));
	let tries = (0..32).map(|n| {
		let item = &runs[n / 2 % 2].work_item.id;
		let (from, body) = if n % 2 == 0 { (&creator, &ask) } else { (&workers[n / 2 % 2], &answer) };
		send(from, &office, item, body)
	});
	let (sent, refusals): (Vec<_>, Vec<_>) = join_all(tries).await.into_iter().partition(Result::is_ok);
	assert_eq!(sent.len(), 12);
	for refusal in refusals {
		let error = refusal.unwrap_err();
		assert!(!error.ends_run(), "the run goes on");
		let Error::Refused(refusal) = error else { return Err("no refusal".into()) };
		assert_eq!(refusal.problem.code, ErrorCode::LimitReached);
		assert_eq!(refusal.problem.limit, Some(StopReason::Messages));
	}
	let told: Vec<_> = all_events(&office)
		.await?
		.into_iter()
		.filter_map(|event| match event.body {
			EventBody::LimitReached(limit) => Some((limit.reason, limit.root_id)),
			_ => None,
		})
		.collect();
	assert_eq!(told, [(StopReason::Messages, Some(first.id.clone()))]);
	for run in &runs {
		assert_eq!(office.person.get_run(id, &run.run.id).await?.state, RunState::Active);
	}

	// A person can still write, and a new line begins at zero.
	send(&office.person, &office, &first.id, &ask).await?;
	let fresh = creator.create_work_item(id, &office.task(1), &random()).await?;
	send(&creator, &office, &fresh.id, &ask).await?;
	let query = GuidanceQuery { limit: Some(3), ..Default::default() };
	let listed = office.person.list_guidance(id, &first.id, &query).await?;
	assert!(listed.items.len() == 3 && listed.next_cursor.is_some());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_message_wakes_a_time_pause_once() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let first = begin(&office, person, 0, None, &listening()).await?;
	let item = &first.work_item.id;
	let wait = Pause { continuation: Some("page 4".into()), ..time_pause() };
	let paused = worker.pause_run(&Held::from(&first), &wait, &random()).await?;
	assert_eq!(paused.status, Status::Waiting);
	let edit = UpdateWorkItem { goal: Some("Check the new plan".into()), ..Default::default() };
	assert_eq!(serde_json::json!(edit), serde_json::json!({"goal": "Check the new plan"}));
	let edited = person.update_work_item(id, item, paused.revision, &edit, &random()).await?;
	assert_eq!((edited.status, edited.waiting_for), (Status::Waiting, Some(wait.until)));
	let run = edited.paused_run_id.ok_or("missing paused run")?;
	let old = person.get_run(id, &run).await?;
	assert_eq!((&old.id, &old.work_item_id, &old.holder), (&first.run.id, item, &first.run.holder));
	assert_eq!((old.state, old.accepts_guidance), (RunState::Paused, true));
	assert!(old.ended_at.is_some());

	let wanted = SendGuidance { restart: true, ..message("Use the latest goal", Recipient::Worker) };
	let key = random();
	let sent = person.send_guidance(id, item, &wanted, &key).await?;
	assert_eq!(&sent.guidance.work_item_id, item);
	assert_eq!(sent.guidance.from, Actor::Member(first.work_item.originator.clone()));
	assert!(sent.guidance.recipient.is_none() && sent.guidance.to.is_none());
	let back = person.get_work_item(id, item.as_str()).await?;
	assert_eq!((back.status, sent.effect), (Status::Queued, Some(GuidanceEffect::Woken)));
	assert_eq!(back.run_id, None);
	assert_eq!((back.waiting_for, back.paused_run_id, back.holds, back.returns), (None, None, vec![], paused.returns));
	assert_eq!(person.get_run(id, &run).await?, old);
	let next = worker.claim_work_item(id, item, &listening(), &random()).await?;
	assert_eq!(person.get_run(id, &run).await?, old);
	assert_eq!(next.continuation, wait.continuation);
	assert_eq!(next.work_item.goal, "Check the new plan");
	assert_eq!(sent.guidance.text, wanted.text);
	assert_eq!(next.guidance, std::slice::from_ref(&sent.guidance));

	let later = worker.pause_run(&Held::from(&next), &time_pause(), &random()).await?;
	assert_eq!(person.send_guidance(id, item, &wanted, &key).await?, sent);
	let still = person.get_work_item(id, item.as_str()).await?;
	assert_eq!((still.status, still.paused_run_id), (Status::Waiting, Some(next.run.id)));
	assert_eq!(still.waiting_for, later.waiting_for);
	let history = person.list_work_item_history(id, item, &PageQuery::default()).await?;
	let resumed = HistoryChange::Moved { from: Status::Waiting, cause: Cause::Resume, to: Status::Queued };
	let actors: Vec<_> = history.items.into_iter().filter(|e| e.change == resumed).map(|e| e.actor).collect();
	assert_eq!(actors, [Actor::Member(first.work_item.originator)]);

	let stored = guild.all("guidance").await?;
	assert_eq!(stored.len(), 1);
	assert_eq!(stored[0]["guidance"], serde_json::json!(sent.guidance));
	let url = format!("{}/v1/workspaces/{id}/work-items/{item}/guidance", guild.url);
	let listed = reqwest::Client::new().get(url).bearer_auth("dev-person-alice").send().await?;
	let listed: serde_json::Value = serde_json::from_slice(&listed.error_for_status()?.bytes().await?)?;
	assert_eq!(listed["items"], serde_json::json!([sent.guidance]));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_message_respects_a_future_start() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let run = begin(&office, person, 0, None, &listening()).await?;
	let item = &run.work_item.id;
	let paused = worker.pause_run(&Held::from(&run), &time_pause(), &random()).await?;
	let later = Timestamp(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(24));
	let edit = UpdateWorkItem { not_before: Some(Some(later)), ..Default::default() };
	person.update_work_item(id, item, paused.revision, &edit, &random()).await?;

	let restart = SendGuidance { restart: true, ..message("Start now", Recipient::Worker) };
	let sent = send(person, &office, item, &restart).await?;
	let back = person.get_work_item(id, item.as_str()).await?;
	assert_eq!((back.status, back.holds, back.not_before), (Status::Queued, vec![Hold::NotBefore], Some(later)));
	assert_eq!((back.waiting_for, back.paused_run_id), (None, None));
	assert_eq!(sent.effect, Some(GuidanceEffect::NextStart));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_message_respects_blockers_and_capacity() -> Outcome {
	let guild = Guild::start(1).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let blocker = office.assign(0).await?;
	let restart = SendGuidance { restart: true, ..message("Start now", Recipient::Worker) };
	for (paused, hold) in [(true, Hold::Blocked), (false, Hold::Blocked), (true, Hold::Capacity)] {
		let run = begin(&office, person, 0, None, &listening()).await?;
		let item = &run.work_item.id;
		if paused {
			worker.pause_run(&Held::from(&run), &time_pause(), &random()).await?;
		}
		if hold == Hold::Blocked {
			person.put_blocker(id, item, &blocker.id).await?;
		} else {
			worker.claim_work_item(id, &blocker.id, &listening(), &random()).await?;
		}

		let sent = send(person, &office, item, &restart).await?;
		let back = person.get_work_item(id, item.as_str()).await?;
		assert_eq!(back.status, Status::Queued);
		assert_eq!((back.waiting_for, back.paused_run_id, back.run_id), (None, None, None));
		assert_eq!(back.holds, if paused { vec![hold] } else { vec![hold, Hold::NotBefore] });
		assert_eq!(sent.effect, Some(GuidanceEffect::NextStart));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_parent_holder_wakes_the_third_short_pause_after_the_return_delay() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(1));
	let parent = begin(&office, person, 0, None, &listening()).await?;
	let above = office.worker(0).during(&Held::from(&parent));
	let mut child = begin(&office, person, 1, Some(&parent.work_item.id), &listening()).await?;
	let item = child.work_item.id.clone();
	let restart = SendGuidance { restart: true, ..message("Start now", Recipient::Worker) };
	for _ in 0..2 {
		worker.pause_run(&Held::from(&child), &time_pause(), &random()).await?;
		assert_eq!(send(&above, &office, &item, &restart).await?.effect, Some(GuidanceEffect::Woken));
		child = worker.claim_work_item(id, &item, &listening(), &random()).await?;
	}
	worker.pause_run(&Held::from(&child), &time_pause(), &random()).await?;
	let sent = send(&above, &office, &item, &restart).await?;
	assert_eq!(sent.effect, Some(GuidanceEffect::Woken));
	let back = person.get_work_item(id, item.as_str()).await?;
	assert_eq!((back.status, back.holds, back.not_before), (Status::Queued, vec![Hold::NotBefore], None));
	until("the return delay ends", 15, async || {
		Ok(worker.claim_work_item(id, &item, &listening(), &random()).await.ok())
	})
	.await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_refusal_is_the_same_for_both_pauses() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 4).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(1));
	let parent = begin(&office, person, 0, None, &listening()).await?;
	let child = begin(&office, person, 1, Some(&parent.work_item.id), &listening()).await?;
	let sibling = begin(&office, person, 2, Some(&parent.work_item.id), &listening()).await?;
	let beside = office.worker(2).during(&Held::from(&sibling));
	let creator = office.worker(3);
	let root = begin(&office, &creator, 1, None, &listening()).await?;
	let restart = SendGuidance { restart: true, ..message("Start now", Recipient::Worker) };
	for (from, run) in [(&beside, child), (&creator, root)] {
		let item = &run.work_item.id;
		let refusal = async || {
			let Err(Error::Refused(refusal)) = send(from, &office, item, &restart).await else {
				panic!("expected a refusal");
			};
			let problem = refusal.problem;
			(problem.status, problem.code, problem.detail)
		};
		worker.pause_run(&Held::from(&run), &time_pause(), &random()).await?;
		let timed = refusal().await;
		send(person, &office, item, &restart).await?;
		let next = worker.claim_work_item(id, item, &listening(), &random()).await?;
		let until = WaitFor::Authorization { reason: "Sign in".into(), url: None };
		let wait = Pause { until, continuation: None, usage: None };
		worker.pause_run(&Held::from(&next), &wait, &random()).await?;
		assert_eq!(refusal().await, timed);
		assert_eq!((timed.0, timed.1), (403, ErrorCode::Forbidden));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_can_wake_work_and_only_the_send_reply_has_the_effect() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	let run = begin(&office, &office.person, 0, None, &listening()).await?;
	let item = &run.work_item.id;
	office.worker(0).pause_run(&Held::from(&run), &time_pause(), &random()).await?;
	office.person.put_member(id, "admin", &PutMember::new("Admin", Role::Admin)).await?;
	let admin = client(&guild.url, "dev-person-admin");
	let restart = SendGuidance { restart: true, ..message("Start now", Recipient::Worker) };
	let sent = send(&admin, &office, item, &restart).await?;
	assert_eq!(sent.effect, Some(GuidanceEffect::Woken));

	let http = reqwest::Client::new();
	let post = |path: &str| {
		http.post(format!("{}/v1/workspaces/{id}/work-items/{item}/{path}", guild.url))
			.bearer_auth("dev-service-svc")
			.header("acting-as", office.agents[0].id.as_str())
	};
	let claim = post("claim").header("idempotency-key", random()).header("content-type", "application/json");
	let reply = claim.body("{}").send().await?.error_for_status()?;
	let briefing: serde_json::Value = serde_json::from_slice(&reply.bytes().await?)?;
	assert!(briefing.get("effect").is_none());
	assert_eq!(briefing["guidance"][0]["id"], sent.guidance.id.as_str());
	assert!(briefing["guidance"][0].get("effect").is_none());
	let take = post(&format!("guidance/{}/take", sent.guidance.id));
	let run_id = briefing["run"]["id"].as_str().ok_or("missing run id")?;
	let reply = take.header("acting-run", run_id).send().await?.error_for_status()?;
	let taken: serde_json::Value = serde_json::from_slice(&reply.bytes().await?)?;
	assert_eq!(taken["state"], "taken");
	assert!(taken.get("effect").is_none());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_parent_holder_can_restart_only_a_time_pause() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(1));
	let mut task = office.task(0);
	task.limits.max_messages = Some(1);
	let root = person.create_work_item(id, &task, &random()).await?;
	let parent = office.worker(0).claim_work_item(id, &root.id, &listening(), &random()).await?;
	let above = office.worker(0).during(&Held::from(&parent));
	let child = begin(&office, person, 1, Some(&parent.work_item.id), &listening()).await?;
	let sibling = begin(&office, person, 2, Some(&parent.work_item.id), &listening()).await?;
	let beside = office.worker(2).during(&Held::from(&sibling));
	let item = &child.work_item.id;
	let restart = SendGuidance { restart: true, ..message("Start now", Recipient::Worker) };
	let start = async |from: &Client| send(from, &office, item, &restart).await;
	assert_eq!(code(start(&above).await), Some(ErrorCode::Forbidden));
	let paused = worker.pause_run(&Held::from(&child), &time_pause(), &random()).await?;
	person.put_member(id, "bob", &PutMember::new("Member", Role::Member)).await?;
	let member = client(&guild.url, "dev-person-bob");
	assert_eq!(code(start(&office.worker(0)).await), Some(ErrorCode::PreconditionRequired));
	for from in [&beside, &member] {
		let refusal = start(from).await.unwrap_err();
		assert_eq!(refusal.status(), Some(reqwest::StatusCode::FORBIDDEN));
	}
	let still = person.get_work_item(id, item.as_str()).await?;
	assert_eq!((still.status, still.waiting_for), (Status::Waiting, paused.waiting_for));
	assert!(pending(person, &office, item).await?.is_empty());
	let sent = start(&above).await?;
	assert_eq!(sent.effect, Some(GuidanceEffect::Woken));
	let next = worker.claim_work_item(id, item, &listening(), &random()).await?;
	assert_eq!(next.work_item.returns, paused.returns + 1);
	assert_eq!(next.guidance, [sent.guidance]);

	let until = WaitFor::Authorization { reason: "Sign in".into(), url: None };
	let wait = Pause { until, continuation: None, usage: None };
	worker.pause_run(&Held::from(&next), &wait, &random()).await?;
	assert_eq!(code(start(&above).await), Some(ErrorCode::Forbidden));
	assert_eq!(start(person).await?.effect, Some(GuidanceEffect::NextStart));
	let still = person.get_work_item(id, item.as_str()).await?;
	assert_eq!((still.status, still.waiting_for), (Status::Waiting, Some(wait.until)));

	let other = &sibling.work_item.id;
	let paused = office.worker(2).pause_run(&Held::from(&sibling), &time_pause(), &random()).await?;
	let note = message("Later", Recipient::Worker);
	assert_eq!(send(person, &office, other, &note).await?.effect, Some(GuidanceEffect::NextStart));
	assert_eq!(person.get_work_item(id, other.as_str()).await?.waiting_for, paused.waiting_for);
	assert_eq!(code(send(&above, &office, other, &restart).await), Some(ErrorCode::LimitReached));
	assert_eq!(person.get_work_item(id, other.as_str()).await?.waiting_for, paused.waiting_for);
	assert_eq!(pending(person, &office, other).await?.len(), 1);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_message_at_the_return_limit_waits_for_a_decision() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let token = client(&guild.url, "dev-service-alice");
	let mut task = office.task(0);
	task.limits.max_returns = Some(1);
	let restart = SendGuidance { restart: true, ..message("Start now", Recipient::Worker) };
	for paused in [true, false] {
		let item = person.create_work_item(id, &task, &random()).await?;
		let run = worker.claim_work_item(id, &item.id, &listening(), &random()).await?;
		if paused {
			worker.pause_run(&Held::from(&run), &time_pause(), &random()).await?;
		}
		let sent = send(&token, &office, &item.id, &restart).await?;
		assert_eq!(sent.effect, Some(GuidanceEffect::NextStart));
		let stopped = person.get_work_item(id, item.id.as_str()).await?;
		assert_eq!((stopped.status, stopped.returns), (Status::Waiting, 1));
		assert!(matches!(stopped.waiting_for, Some(WaitFor::Decision { .. })));
		assert_eq!(send(person, &office, &item.id, &restart).await?.effect, Some(GuidanceEffect::NextStart));
		let still = person.get_work_item(id, item.id.as_str()).await?;
		assert_eq!((still.status, still.waiting_for), (Status::Waiting, stopped.waiting_for));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_message_does_not_report_failed_work_as_woken() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let mut task = office.task(0);
	task.on_failure = Some(OnFailure::End);
	let item = person.create_work_item(id, &task, &random()).await?;
	let run = worker.claim_work_item(id, &item.id, &listening(), &random()).await?;
	worker.pause_run(&Held::from(&run), &time_pause(), &random()).await?;
	let restart = SendGuidance { restart: true, ..message("Start now", Recipient::Worker) };
	let sent = send(person, &office, &item.id, &restart).await?;
	let stopped = person.get_work_item(id, item.id.as_str()).await?;
	assert_eq!((stopped.status, sent.effect), (Status::Failed, Some(GuidanceEffect::NextStart)));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_can_restart_the_work_with_a_message() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	let old = begin(&office, &office.person, 0, None, &listening()).await?;
	let item = &old.work_item.id;
	let wanted = SendGuidance { restart: true, ..message("Not like this", Recipient::Worker) };
	let SentGuidance { guidance: sent, effect } = send(&office.person, &office, item, &wanted).await?;
	assert_eq!(effect, Some(GuidanceEffect::Restarted));
	let heartbeat = office.worker(0).heartbeat_run(&Held::from(&old), &Heartbeat::default()).await;
	assert_eq!(heartbeat.unwrap_err().code(), Some(ErrorCode::StaleFence));
	// It counts as a return, and the next offer waits like after any other.
	let next = until("the work is on offer again", 25, async || {
		Ok(office.worker(0).claim_work_item(id, item, &listening(), &random()).await.ok())
	});
	let new = next.await?;
	assert!(new.run.started_at.0.duration_since(sent.created_at.0).as_secs() >= 9);
	assert_eq!((&new.guidance, new.work_item.attempts, new.work_item.returns), (&vec![sent.clone()], 0, 1));
	let runs = office.person.list_runs(id, item, &PageQuery::default()).await?.items;
	assert_eq!(runs.iter().map(|run| run.state).collect::<Vec<_>>(), [RunState::Revoked, RunState::Active]);
	let events = all_events(&office).await?;
	let restarted = events.iter().any(|e| matches!(&e.body, EventBody::WorkItemMoved(m) if m.cause == Cause::Restart));
	let run = events.iter().find_map(|e| match &e.body {
		EventBody::GuidanceSent(message) => Some(message.run_id.clone()),
		_ => None,
	});
	assert_eq!((restarted, run), (true, Some(None)), "no run may take it in the turn that ended");
	guild.clean().await
}

/// Messages from people have no limit, so a briefing takes the oldest and says nothing of the rest.
#[tokio::test(flavor = "multi_thread")]
async fn a_briefing_holds_the_oldest_messages() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let given = begin(&office, &office.worker(0), 1, None, &claim(None)).await?;
	let worker = office.worker(1).during(&Held::from(&given));
	let up = message("Up", Recipient::Requester);
	let mut sent = vec![];
	for _ in 0..5 {
		sent.push(send(&worker, &office, &given.work_item.id, &up).await?.guidance);
	}
	let item = office.person.create_work_item(id, &office.task(0), &random()).await?;
	for n in 0..50 {
		let text = message(&format!("Note {n}"), Recipient::Worker);
		sent.push(send(&office.person, &office, &item.id, &text).await?.guidance);
	}
	let run = office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await?;
	assert_eq!(run.guidance, sent[..50]);

	// Once it took these, it reads the rest of this work item, and the next briefing has what came for it.
	let holding = office.worker(0).during(&Held::from(&run));
	for message in &run.guidance {
		holding.take_guidance(id, &message.work_item_id, &message.id).await?;
	}
	assert_eq!(pending(&holding, &office, &item.id).await?, sent[50..]);
	let late = send(&worker, &office, &given.work_item.id, &up).await?.guidance;
	assert_eq!(begin(&office, &office.person, 0, None, &claim(None)).await?.guidance, [late]);
	guild.clean().await
}
