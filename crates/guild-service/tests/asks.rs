//! Questions between agents and people, and what happens when nobody answers.

mod support;

use futures_util::future::join_all;
use guild_client::{
	Client, Error, Events, Held,
	contract::{
		ask::*,
		common::{Extensions, Limits, Party, Revision, Usage, Used},
		error::ErrorCode,
		event::{AskChanged, AskKind, EventBody},
		ids::WorkItemId,
		lifecycle::Status,
		operation::{EventQuery, StreamQuery},
		org::{PutMember, Role, UpdateWorkspace},
		runtime::*,
		work::*,
	},
};
use mongodb::bson::doc;
use serde_json::{Value, json};
use support::*;

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 5).await
}

fn question(to: Party) -> CreateAsk {
	CreateAsk {
		to,
		text: "Which colour?".into(),
		choices: vec!["red".into()],
		escalate_after_seconds: None,
		extensions: Default::default(),
	}
}

fn text(text: &str) -> AnswerAsk {
	AnswerAsk { answer: Answer::Question { text: text.into(), note: None }, usage: None }
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

/// Work that the agent holds, and the client that speaks for that run.
async fn hold(office: &Office, agent: usize) -> Outcome<(Briefing, Client)> {
	let item = office.assign(agent).await?;
	let worker = office.worker(agent);
	let briefing = worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?;
	let held = worker.during(&Held::from(&briefing));
	Ok((briefing, held))
}

async fn heard(stream: &mut Events, wanted: fn(&EventBody) -> Option<&AskChanged>) -> Outcome<AskChanged> {
	loop {
		let event = next(stream, 5).await?.ok_or("the stream closed")?;
		if let Some(ask) = wanted(&event.body) {
			return Ok(ask.clone());
		}
	}
}

/// Lets the time to answer run out.
async fn make_late(guild: &Guild, office: &Office, ask: &Ask) -> Outcome {
	let key = format!("{}/{}", office.workspace.id, ask.id);
	let past = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1);
	guild.edit_due(("asks", "i.late"), &key, past, |doc| doc["ask"]["escalates_at"] = past.to_string().into()).await
}

/// Issue #268. The answer to a call can get lost, and then only something of the caller's own tells its question from
/// another one like it.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_is_found_by_what_its_caller_put_there() -> Outcome {
	const KEY: &str = "example.com/question";
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let (briefing, worker) = hold(&office, 0).await?;
	let item = &briefing.work_item.id;
	let mut stream = person.stream_events(id, &StreamQuery::default()).await?;
	let mine = |value: Value| Extensions([(KEY.to_owned(), value)].into());
	let to = Party::Agent(office.agents[1].id.clone());
	let asks = |n: usize| CreateAsk { extensions: mine(json!(n)), ..question(to.clone()) };
	let mut made = vec![];
	for (n, caller) in [person, &worker, person, &worker, person].into_iter().enumerate() {
		let ask = caller.create_ask(id, item, &asks(n), &random()).await?;
		assert_eq!(ask.extensions, mine(json!(n)));
		made.push(ask);
	}
	// It is in no event. Whoever wants it reads the question.
	heard(&mut stream, |body| if let EventBody::AskCreated(ask) = body { Some(ask) } else { None }).await?;
	let events = guild.all("events").await?;
	assert!(!events.iter().any(|event| event.to_string().contains(KEY)), "{events:?}");

	let here = AskQuery { work_item_id: Some(item.clone()), limit: Some(2), ..Default::default() };
	for (n, ask) in made.iter().enumerate() {
		for caller in [person, &worker] {
			assert_eq!(caller.find_ask(id, &here, KEY, &json!(n)).await?.as_ref(), Some(ask));
			assert_eq!(caller.get_ask(id, &ask.id).await?, *ask);
		}
	}
	assert_eq!(person.find_ask(id, &here, KEY, &json!(5)).await?, None);
	assert_eq!(person.find_ask(id, &here, "example.com/other", &json!(1)).await?, None);

	// It stays there when the question moves, is answered or is withdrawn.
	let helper = office.worker(1);
	let pass = PassAsk { reason: PassReason::Other, note: None, usage: None };
	helper.pass_ask(id, &made[1].id, made[1].revision, &pass, &random()).await?;
	helper.answer_ask(id, &made[2].id, &text("Blue"), &random()).await?;
	person.cancel_ask(id, &made[4].id, &random()).await?;
	for (n, state) in [(1, AskState::Open), (2, AskState::Answered), (4, AskState::Canceled)] {
		let ask = person.get_ask(id, &made[n].id).await?;
		assert_eq!((ask.state, ask.extensions), (state, mine(json!(n))));
	}

	// The question to the coordinator has it too.
	let coordinator = UpdateWorkspace {
		coordinator: Some(Some(office.agents[2].id.clone())),
		coordinator_reads_all: true,
		..Default::default()
	};
	person.update_workspace(id, person.get_workspace(id).await?.revision, &coordinator, &random()).await?;
	let how = AskCoordinator { text: "How is it?".into(), extensions: mine(json!("how")) };
	let asked = person.ask_coordinator(id, &how, &random()).await?;
	let there = AskQuery { to_coordinator: true, ..Default::default() };
	assert_eq!(person.find_ask(id, &there, KEY, &json!("how")).await?, Some(asked));

	// The rules are those of all other `extensions`. What Guild asks by itself has none.
	let with = |extensions: Value| CreateAsk { extensions: serde_json::from_value(extensions).unwrap(), ..asks(0) };
	let refused = person.create_ask(id, item, &with(json!({ "mine": 1 })), &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::InvalidRequest));
	let large = with(json!({ KEY: "x".repeat(16_384) }));
	assert_eq!(code(person.create_ask(id, item, &large, &random()).await), Some(ErrorCode::PayloadTooLarge));
	let how = AskCoordinator { text: "How is it?".into(), extensions: large.extensions };
	assert_eq!(code(person.ask_coordinator(id, &how, &random()).await), Some(ErrorCode::PayloadTooLarge));
	let declined = office.assign(2).await?;
	office.worker(2).decline_work_item(id, &declined.id, &Decline { reason: "No".into() }, &random()).await?;
	let about = AskQuery { work_item_id: Some(declined.id), ..Default::default() };
	assert_eq!(person.list_asks(id, &about).await?.items[0].extensions, Extensions::default());

	// A question from before has none either.
	let key = format!("{id}/{}", made[3].id);
	guild.edit("asks", &key, |doc| drop(doc["ask"].as_object_mut().unwrap().remove("extensions"))).await?;
	assert_eq!(person.get_ask(id, &made[3].id).await?, Ask { extensions: Extensions::default(), ..made[3].clone() });

	// Work is found in the same way.
	let task = CreateWorkItem { extensions: mine(json!("work")), ..office.task(0) };
	let item = person.create_work_item(id, &task, &random()).await?;
	let all = WorkItemQuery { limit: Some(1), ..Default::default() };
	assert_eq!(person.find_work_item(id, &all, KEY, &json!("work")).await?.map(|found| found.id), Some(item.id));
	assert_eq!(person.find_work_item(id, &all, KEY, &json!("none")).await?, None);
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_ask_each_other_and_people() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let id = &office.workspace.id;
	let alice = office.person.get_me().await?.memberships[0].member_id.clone();
	let mut stream = office.runtime.stream_runtime_events(&office.runtime_id).await?;
	let (briefing, asker) = hold(&office, 0).await?;
	let item = &briefing.work_item.id;
	let expert = office.worker(1);
	assert_eq!(code(expert.get_work_item(id, item.as_str()).await), Some(ErrorCode::NotFound));

	let ask = asker.create_ask(id, item, &question(Party::Agent(office.agents[1].id.clone())), &random()).await?;
	let wait = ask.escalates_at.ok_or("an agent has no time limit")?.0.duration_since(ask.created_at.0);
	assert_eq!(wait.as_secs(), 3600);
	let created = heard(&mut stream, |b| if let EventBody::AskCreated(a) = b { Some(a) } else { None }).await?;
	assert_eq!((&created.id, &created.to, created.kind), (&ask.id, &ask.to, AskKind::Question));
	// Whoever is asked can read the work. An agent that is not asked cannot.
	assert_eq!(expert.get_ask(id, &ask.id).await?, ask);
	assert_eq!(expert.get_work_item(id, item.as_str()).await?.id, *item);
	let stranger = office.worker(2);
	assert_eq!(code(stranger.answer_ask(id, &ask.id, &text("blue"), &random()).await), Some(ErrorCode::NotFound));
	assert_eq!(code(asker.answer_ask(id, &ask.id, &text("blue"), &random()).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(office.person.answer_ask(id, &ask.id, &text("blue"), &random()).await), Some(ErrorCode::Forbidden));

	// Two processes of the agent answer at once, through both replicas. One answer counts.
	let usage = Usage { input_tokens: 3, output_tokens: 4, spend_micros: 5 };
	let tries = (0..6).map(|n| {
		let (expert, ask) = (expert.clone(), ask.id.clone());
		async move {
			let answer = AnswerAsk { usage: Some(usage), ..text(&format!("shade {n}")) };
			let key = random();
			loop {
				match expert.answer_ask(id, &ask, &answer, &key).await {
					Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
					done => return done,
				}
			}
		}
	});
	let (won, lost): (Vec<_>, Vec<_>) = join_all(tries).await.into_iter().partition(Result::is_ok);
	assert_eq!((won.len(), lost.len()), (1, 5));
	assert!(lost.into_iter().all(|outcome| code(outcome) == Some(ErrorCode::AlreadyAnswered)));
	let answered = heard(&mut stream, |b| if let EventBody::AskAnswered(a) = b { Some(a) } else { None }).await?;
	assert_eq!(answered.answered_by.as_ref(), Some(&ask.to));
	assert_eq!(asker.get_ask(id, &ask.id).await?, won.into_iter().next().unwrap()?);
	// The run that asks has not said yet what it costs.
	let used = Used { runs_of_unknown_cost: Some(1), ..usage.into() };
	assert_eq!(office.person.get_work_item(id, item.as_str()).await?.usage, used);

	// A person answers for themself. Their own agent, which holds the work, cannot.
	let ask = asker.create_ask(id, item, &question(Party::Member(alice.clone())), &random()).await?;
	assert_eq!(ask.escalates_at, None);
	for agent in [&asker, &office.runtime.as_runtime(&office.runtime_id)] {
		assert_eq!(code(agent.answer_ask(id, &ask.id, &text("red"), &random()).await), Some(ErrorCode::Forbidden));
	}
	let decision = AnswerAsk {
		answer: Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() },
		usage: None,
	};
	let wrong = office.person.answer_ask(id, &ask.id, &decision, &random()).await;
	assert_eq!(code(wrong), Some(ErrorCode::InvalidRequest));
	let done = office.person.answer_ask(id, &ask.id, &text("red"), &random()).await?;
	assert_eq!((done.state, done.answered_by), (AskState::Answered, Some(Party::Member(alice))));
	let run = office.person.get_run(id, &briefing.run.id).await?;
	assert_eq!((run.state, run.fence), (RunState::Active, briefing.run.fence));

	// The next briefing has both, and each reader lists what it may see.
	let all = asker.list_asks(id, &AskQuery::default()).await?.items;
	assert_eq!(all.len(), 2);
	let mine = AskQuery { to_id: Some(office.agents[1].id.to_string()), ..Default::default() };
	assert_eq!(expert.list_asks(id, &mine).await?.items, all[..1]);
	assert!(stranger.list_asks(id, &AskQuery::default()).await?.items.is_empty());
	let one = AskQuery { limit: Some(1), work_item_id: Some(item.clone()), ..Default::default() };
	let page = asker.list_asks(id, &one).await?;
	let next = AskQuery { cursor: page.next_cursor.clone(), ..one };
	let last = asker.list_asks(id, &next).await?;
	assert_eq!([page.items, last.items].concat(), all);
	assert_eq!(last.next_cursor, None);
	let open = AskQuery { state: Some(AskState::Open), ..Default::default() };
	assert!(asker.list_asks(id, &open).await?.items.is_empty());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ask_that_nobody_answers_moves_to_a_person_once() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let (briefing, asker) = hold(&office, 0).await?;
	let item = &briefing.work_item.id;
	let to = Party::Agent(office.agents[1].id.clone());
	let ask = asker.create_ask(id, item, &question(to.clone()), &random()).await?;
	make_late(&guild, &office, &ask).await?;
	let moved = until("the ask moves", 30, async || {
		Ok(Some(office.person.get_ask(id, &ask.id).await?).filter(|ask| ask.escalated_from.is_some()))
	});
	let moved = moved.await?;
	assert_eq!((moved.escalated_from, moved.escalates_at, moved.state), (Some(to), None, AskState::Open));
	assert_eq!((moved.pass_reason, moved.pass_note), (Some(PassReason::NoAnswerInTime), None));
	assert_eq!(moved.to, Party::Member(office.workspace.escalation_contact.clone()));
	let late = office.worker(1).answer_ask(id, &ask.id, &text("red"), &random()).await;
	assert_eq!(code(late), Some(ErrorCode::Forbidden));
	tokio::time::sleep(std::time::Duration::from_secs(3)).await;
	let query = EventQuery { limit: Some(200), ..Default::default() };
	for reader in [&asker, &office.worker(1), &office.person] {
		let events = reader.list_events(id, &query).await?.items;
		let told = events.iter().filter(|e| matches!(&e.body, EventBody::AskEscalated(a) if a.id == ask.id));
		assert_eq!(told.count(), 1);
	}
	office.person.answer_ask(id, &ask.id, &text("green"), &random()).await?;
	assert_eq!(office.person.get_run(id, &briefing.run.id).await?.state, RunState::Active);

	// An agent that is archived answers nothing any more, so its asks move at once.
	let ask = asker.create_ask(id, item, &question(Party::Agent(office.agents[1].id.clone())), &random()).await?;
	let gone = PutAgent {
		name: "gone".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: None,
		state: Some(AgentState::Archived),
		takes_work: None,
		scopes: None,
		max_concurrent_runs: None,
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	office.runtime.put_agent(id, &office.runtime_id, "w1", &gone).await?;
	let moved = office.person.get_ask(id, &ask.id).await?;
	assert_eq!(moved.to, Party::Member(office.workspace.escalation_contact.clone()));
	let again = asker.create_ask(id, item, &question(Party::Agent(office.agents[1].id.clone())), &random()).await;
	assert_eq!(code(again), Some(ErrorCode::InvalidRequest));
	guild.clean().await
}

fn pass(reason: PassReason) -> PassAsk {
	PassAsk { reason, note: None, usage: None }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_passes_on_what_it_cannot_answer() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let contact = Party::Member(office.workspace.escalation_contact.clone());
	let (briefing, asker) = hold(&office, 0).await?;
	let item = &briefing.work_item.id;
	let (to, helper) = (Party::Agent(office.agents[1].id.clone()), office.worker(1));
	let ask = asker.create_ask(id, item, &question(to.clone()), &random()).await?;

	// Nothing is counted for a refusal.
	let spent = Usage { input_tokens: 7, output_tokens: 3, spend_micros: 5 };
	let note = "There is no credit until Monday.".to_owned();
	let body = PassAsk { reason: PassReason::NoCredit, note: Some(note.clone()), usage: Some(spent) };
	let stale = helper.pass_ask(id, &ask.id, Revision(ask.revision.0 + 1), &body, &random()).await;
	assert_eq!(code(stale), Some(ErrorCode::RevisionMismatch));
	let foreign = asker.pass_ask(id, &ask.id, ask.revision, &body, &random()).await;
	assert_eq!(code(foreign), Some(ErrorCode::Forbidden));
	for only_guild in [PassReason::NoAnswerInTime, PassReason::Gone, PassReason::NoAccess, PassReason::NotCoordinator] {
		let said = helper.pass_ask(id, &ask.id, ask.revision, &pass(only_guild), &random()).await;
		assert_eq!(code(said), Some(ErrorCode::InvalidRequest), "{only_guild:?}");
	}
	let unknown = helper.pass_ask(id, &ask.id, ask.revision, &pass(PassReason::Unknown), &random()).await;
	assert_eq!(code(unknown), Some(ErrorCode::InvalidRequest));
	for bad in ["", " \u{200b}", "two\nlines", &"x".repeat(501)] {
		let body = PassAsk { note: Some(bad.into()), ..body.clone() };
		let refused = helper.pass_ask(id, &ask.id, ask.revision, &body, &random()).await;
		assert_eq!(code(refused), Some(ErrorCode::InvalidRequest), "{bad:?}");
	}
	let url = format!("{}/v1/workspaces/{id}/asks/{}/pass", guild.url, ask.id);
	let bare = reqwest::Client::new().post(url).bearer_auth("dev-service-svc");
	let bare = bare.header("acting-as", office.agents[1].id.as_str()).header("idempotency-key", random());
	let bare = bare.header("content-type", "application/json").body(r#"{"reason":"other"}"#).send().await?;
	assert_eq!(bare.status().as_u16(), 428, "{}", bare.text().await?);
	assert_eq!(person.get_ask(id, &ask.id).await?, ask);
	assert_eq!(person.get_work_item(id, item.as_str()).await?.usage.input_tokens, 0);

	let key = random();
	let passed = helper.pass_ask(id, &ask.id, ask.revision, &body, &key).await?;
	let expected = Ask {
		revision: Revision(ask.revision.0 + 1),
		to: contact.clone(),
		escalates_at: None,
		escalated_from: Some(to.clone()),
		pass_reason: Some(PassReason::NoCredit),
		pass_note: Some(note.clone()),
		..ask.clone()
	};
	assert_eq!(passed, expected);
	assert_eq!(helper.pass_ask(id, &ask.id, ask.revision, &body, &key).await?, passed, "the answer was lost");
	let again = helper.pass_ask(id, &ask.id, passed.revision, &body, &random()).await;
	assert_eq!(code(again), Some(ErrorCode::Forbidden));
	let now = person.get_work_item(id, item.as_str()).await?;
	assert_eq!((now.usage.input_tokens, now.usage.output_tokens, now.usage.spend_micros), (7, 3, Some(5)));

	// Everyone who may read the ask hears why, once.
	let query = EventQuery { limit: Some(200), ..Default::default() };
	for reader in [&asker, &helper, person] {
		assert_eq!(reader.get_ask(id, &ask.id).await?, passed);
		let events = reader.list_events(id, &query).await?.items;
		let told = events.into_iter().filter_map(|event| match event.body {
			EventBody::AskEscalated(told) if told.id == ask.id => {
				Some((told.to, told.escalated_from, told.pass_reason))
			}
			_ => None,
		});
		assert_eq!(told.collect::<Vec<_>>(), [(contact.clone(), Some(to.clone()), Some(PassReason::NoCredit))]);
	}
	let entries = person.list_inbox(&Default::default()).await?.items;
	assert_eq!(entries.iter().filter(|entry| entry.ask_id == Some(ask.id.clone())).count(), 1);
	let late = helper.answer_ask(id, &ask.id, &text("red"), &random()).await;
	assert_eq!(code(late), Some(ErrorCode::Forbidden));
	let by_person = person.pass_ask(id, &ask.id, passed.revision, &pass(PassReason::Other), &random()).await;
	assert_eq!(code(by_person), Some(ErrorCode::Forbidden), "a person answers or leaves it open");
	let answered = person.answer_ask(id, &ask.id, &text("green"), &random()).await?;
	assert_eq!((answered.pass_reason, answered.pass_note), (Some(PassReason::NoCredit), Some(note)));

	// Guild itself passes on what an agent was asked that is switched off now.
	let ask = asker.create_ask(id, item, &question(to.clone()), &random()).await?;
	let off = UpdateAgent { enabled: false };
	person.update_agent(id, &office.agents[1].id, office.agents[1].revision, &off, &random()).await?;
	let passed = person.get_ask(id, &ask.id).await?;
	assert_eq!((passed.to, passed.pass_reason, passed.pass_note), (contact, Some(PassReason::AgentStopped), None));
	let again = helper.pass_ask(id, &ask.id, ask.revision, &pass(PassReason::AgentStopped), &random()).await;
	assert_eq!(code(again), Some(ErrorCode::Forbidden));
	person.answer_ask(id, &ask.id, &text("green"), &random()).await?;
	let over = helper.pass_ask(id, &ask.id, ask.revision, &pass(PassReason::Other), &random()).await;
	assert_eq!(code(over), Some(ErrorCode::Forbidden));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_holder_asks_and_withdraws() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let id = &office.workspace.id;
	let ((first, asker), (second, _)) = (hold(&office, 0).await?, hold(&office, 0).await?);
	let item = &first.work_item.id;
	let wanted = question(Party::Agent(office.agents[1].id.clone()));
	let bare = office.worker(0).create_ask(id, item, &wanted, &random()).await;
	assert_eq!(code(bare), Some(ErrorCode::PreconditionRequired));
	let elsewhere = asker.create_ask(id, &second.work_item.id, &wanted, &random()).await;
	assert_eq!(code(elsewhere), Some(ErrorCode::Forbidden));
	let (_, other) = hold(&office, 2).await?;
	assert_eq!(code(other.create_ask(id, item, &wanted, &random()).await), Some(ErrorCode::NotFound));
	let runtime = office.runtime.as_runtime(&office.runtime_id);
	assert_eq!(code(runtime.create_ask(id, item, &wanted, &random()).await), Some(ErrorCode::Forbidden));

	// A private agent of someone else cannot be started by an ask.
	let member = PutMember::new("Bob", Role::Member);
	office.person.put_member(id, "bob", &member).await?;
	let private = PutAgent {
		name: "private".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("bob".into()),
		access: None,
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: None,
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	let theirs = CreateRuntime {
		name: "Bob's".into(),
		principal: Some("svc".into()),
		visibility: Some(RuntimeVisibility::Public),
		delivery: Delivery::Stream,
		external_id: None,
	};
	let theirs = client(&guild.url, "dev-person-bob").create_runtime(&theirs, &random()).await?.runtime.id;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
	office.person.put_connection(id, &theirs, &scopes).await?;
	let private = office.runtime.put_agent(id, &theirs, "p", &private).await?;
	let refused = asker.create_ask(id, item, &question(Party::Agent(private.id)), &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::Forbidden));

	// The agent that asked withdraws while it holds the work. The one that is asked, and an old run, cannot.
	let ask = asker.create_ask(id, item, &wanted, &random()).await?;
	assert_eq!(code(office.worker(1).cancel_ask(id, &ask.id, &random()).await), Some(ErrorCode::Forbidden));
	assert_eq!(asker.cancel_ask(id, &ask.id, &random()).await?.state, AskState::Canceled);
	assert_eq!(code(asker.cancel_ask(id, &ask.id, &random()).await), Some(ErrorCode::InvalidState));
	let late = office.worker(1).answer_ask(id, &ask.id, &text("red"), &random()).await;
	assert_eq!(code(late), Some(ErrorCode::AlreadyAnswered));
	let by_person = asker.create_ask(id, item, &wanted, &random()).await?;
	office.person.cancel_ask(id, &by_person.id, &random()).await?;
	let open = asker.create_ask(id, item, &wanted, &random()).await?;
	let release = Release { reason: String::new(), counts: false, continuation: None, usage: None };
	office.worker(0).release_run(&Held::from(&first), &release, &random()).await?;
	assert_eq!(code(asker.cancel_ask(id, &open.id, &random()).await), Some(ErrorCode::StaleFence));
	assert_eq!(code(asker.create_ask(id, item, &wanted, &random()).await), Some(ErrorCode::StaleFence));

	// The work closes, and then nobody has to answer and nobody can ask.
	let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
	office.person.close_work_item(id, item, &close, &random()).await?;
	assert_eq!(office.person.get_ask(id, &open.id).await?.state, AskState::Canceled);
	assert_eq!(code(office.person.create_ask(id, item, &wanted, &random()).await), Some(ErrorCode::InvalidState));
	guild.clean().await
}

/// An answer that costs too much is kept. It holds the queued work under the root and ends no run.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_over_the_spend_limit_is_kept() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let mut task = office.task(0);
	task.limits = Limits { max_spend_micros_per_root: Some(100), ..Default::default() };
	let root = office.person.create_work_item(id, &task, &random()).await?;
	let run = office.worker(0).claim_work_item(id, &root.id, &claim(None), &random()).await?;
	let asker = office.worker(0).during(&Held::from(&run));
	let mut task = office.task(0);
	task.parent_id = Some(root.id.clone());
	let child = asker.create_work_item(id, &task, &random()).await?;
	assert_eq!(child.holds, []);
	let to = question(Party::Agent(office.agents[1].id.clone()));
	let ask = asker.create_ask(id, &root.id, &to, &random()).await?;
	let usage = Some(Usage { spend_micros: 100, ..Default::default() });
	let answer = AnswerAsk { usage, ..text("red") };
	assert_eq!(office.worker(1).answer_ask(id, &ask.id, &answer, &random()).await?.state, AskState::Answered);
	assert_eq!(office.person.get_work_item(id, child.id.as_str()).await?.holds, [Hold::Limit]);
	assert_eq!(office.person.get_work_item(id, root.id.as_str()).await?.status, Status::Working);
	assert_eq!(office.person.get_run(id, &run.run.id).await?.state, RunState::Active);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_briefing_holds_the_latest_asks() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let wanted = question(Party::Agent(office.agents[1].id.clone()));
	let mut asked = vec![];
	for _ in 0..53 {
		asked.push(office.person.create_ask(id, &item.id, &wanted, &random()).await?);
	}
	let run = office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await?;
	assert_eq!(run.asks, asked[3..]);
	let all = AskQuery { work_item_id: Some(item.id), limit: Some(200), ..Default::default() };
	assert_eq!(office.worker(0).list_asks(id, &all).await?.items, asked);
	guild.clean().await
}

fn told(events: Vec<guild_client::contract::event::Event>) -> Vec<(StopReason, Option<WorkItemId>, String)> {
	let limits = events.into_iter().filter_map(|event| match event.body {
		EventBody::LimitReached(limit) => Some((limit.reason, limit.root_id, event.subject)),
		_ => None,
	});
	limits.collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_stop_asking_at_the_limits() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	office.person.put_connection(id, &office.runtime_id, &scopes).await?;
	let wanted = question(Party::Agent(office.agents[1].id.clone()));
	let mut task = office.task(0);
	task.limits = Limits { max_asks: Some(24), ..Default::default() };
	let first = office.worker(0).create_work_item(id, &task, &random()).await?;
	let mut next = office.task(0);
	next.follows_id = Some(first.id.clone());
	let second = office.worker(0).create_work_item(id, &next, &random()).await?;
	let mut held = vec![];
	for item in [&first, &second] {
		let run = office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await?;
		held.push((office.worker(0).during(&Held::from(&run)), run));
	}

	// The questions of a person use up neither limit.
	office.person.create_ask(id, &first.id, &wanted, &random()).await?;
	let ask = |n: usize, times: usize| {
		let (asker, item, wanted) = (&held[n].0, &held[n].1.work_item.id, &wanted);
		join_all((0..times).map(move |_| async move {
			let key = random();
			loop {
				match asker.create_ask(id, item, wanted, &key).await {
					Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
					done => return done,
				}
			}
		}))
	};
	let refused = |outcomes: Vec<Result<Ask, Error>>, reason: StopReason| -> Outcome<Vec<Ask>> {
		let (asked, refusals): (Vec<_>, Vec<_>) = outcomes.into_iter().partition(Result::is_ok);
		for refusal in refusals {
			let error = refusal.unwrap_err();
			assert!(!error.ends_run(), "the run goes on");
			let Error::Refused(refusal) = error else { return Err(format!("no refusal: {error}").into()) };
			assert_eq!((refusal.problem.code, refusal.problem.limit), (ErrorCode::LimitReached, Some(reason)));
		}
		Ok(asked.into_iter().map(Result::unwrap).collect())
	};

	// All at once and through both replicas.
	let open = refused(ask(0, 26).await, StopReason::OpenAsks)?;
	assert_eq!(open.len(), 20);
	// An answer and a withdrawal make room again.
	office.worker(1).answer_ask(id, &open[0].id, &text("red"), &random()).await?;
	held[0].0.cancel_ask(id, &open[1].id, &random()).await?;
	assert_eq!(refused(ask(0, 5).await, StopReason::OpenAsks)?.len(), 2);

	// The other root of the line has room for more open questions, but the line has only two left.
	assert_eq!(refused(ask(1, 8).await, StopReason::Asks)?.len(), 2);
	assert!(refused(ask(1, 2).await, StopReason::Asks)?.is_empty());
	office.person.create_ask(id, &second.id, &wanted, &random()).await?;

	let events = office.person.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	let told = told(events);
	let root = Some(first.id.clone());
	assert_eq!(told.len(), 2, "{told:?}");
	assert_eq!((told[0].0, &told[0].1), (StopReason::OpenAsks, &root));
	assert_eq!((told[1].0, &told[1].1), (StopReason::Asks, &root));
	assert!(told.iter().all(|(_, _, subject)| subject.contains(first.id.as_str())), "{told:?}");
	for (_, run) in &held {
		assert_eq!(office.person.get_run(id, &run.run.id).await?.state, RunState::Active);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_reads_a_bounded_part_in_each_call() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let hidden = office.assign(0).await?;
	let wanted = question(Party::Member(office.person.get_me().await?.memberships[0].member_id.clone()));
	// One call looks at 250. The last one that the second call looks at is the first that the agent may see.
	few_at_a_time((0..499).map(async |_| office.person.create_ask(id, &hidden.id, &wanted, &random()).await)).await?;
	let own = office.assign(1).await?;
	let mut mine = vec![];
	for _ in 0..3 {
		mine.push(office.person.create_ask(id, &own.id, &wanted, &random()).await?);
	}

	let agent = office.worker(1);
	let mut query = AskQuery { limit: Some(2), ..Default::default() };
	let (mut found, mut sizes) = (vec![], vec![]);
	loop {
		let page = agent.list_asks(id, &query).await?;
		sizes.push(page.items.len());
		found.extend(page.items);
		query.cursor = page.next_cursor;
		if query.cursor.is_none() {
			break;
		}
	}
	assert_eq!(found, mine);
	assert_eq!(sizes, [0, 1, 2]);
	// Whoever may see everything gets full pages.
	let all = AskQuery { limit: Some(200), ..Default::default() };
	assert_eq!(office.person.list_asks(id, &all).await?.items.len(), 200);
	guild.clean().await
}
