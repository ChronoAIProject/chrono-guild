//! Questions between agents and people, and what happens when nobody answers.

mod support;

use futures_util::future::join_all;
use guild_client::{
	Client, Error, Events, Held,
	contract::{
		ask::*,
		common::{Limits, Party, Usage},
		error::ErrorCode,
		event::{AskChanged, AskKind, EventBody},
		lifecycle::Status,
		operation::EventQuery,
		org::{PutMember, Role},
		runtime::*,
		work::*,
	},
};
use mongodb::bson::doc;
use support::*;

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 5).await
}

fn question(to: Party) -> CreateAsk {
	CreateAsk { to, text: "Which colour?".into(), choices: vec!["red".into()], escalate_after_seconds: None }
}

fn text(text: &str) -> AnswerAsk {
	AnswerAsk { answer: Answer::Question { text: text.into() }, usage: None }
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
	guild.edit("asks", &key, |doc| doc["ask"]["escalates_at"] = past.to_string().into()).await?;
	let field = doc! { "$set": { "i.late": [past.as_millisecond()] } };
	guild.data().await?.collection::<mongodb::bson::Document>("asks").update_one(doc! { "_id": key }, field).await?;
	Ok(())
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
	assert_eq!(office.person.get_work_item(id, item.as_str()).await?.usage, usage);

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
	let moved = until("the ask moves", 10, async || {
		Ok(Some(office.person.get_ask(id, &ask.id).await?).filter(|ask| ask.escalated_from.is_some()))
	});
	let moved = moved.await?;
	assert_eq!((moved.escalated_from, moved.escalates_at, moved.state), (Some(to), None, AskState::Open));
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
		owner: NewAgentOwner::Person("alice".into()),
		access: None,
		state: Some(AgentState::Archived),
		max_concurrent_runs: None,
		capabilities: vec![],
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
	let member = PutMember { role: Role::Member, display_name: "Bob".into() };
	office.person.put_member(id, "bob", &member).await?;
	let private = PutAgent {
		name: "private".into(),
		description: String::new(),
		owner: NewAgentOwner::Person("bob".into()),
		access: None,
		state: None,
		max_concurrent_runs: None,
		capabilities: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	let theirs = CreateRuntime {
		name: "Bob's".into(),
		principal: Some("svc".into()),
		visibility: Some(RuntimeVisibility::Public),
		delivery: Delivery::Stream,
	};
	let theirs = client(&guild.url, "dev-person-bob").create_runtime(&theirs, &random()).await?.runtime.id;
	let scopes = PutConnection { scopes: vec![Scope::AgentsManage, Scope::WorkPerform] };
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
