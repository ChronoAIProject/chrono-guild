//! Questions to the coordinator about the workspace as a whole.

mod support;

use guild_client::{
	Client, Error,
	contract::{
		ask::*, common::*, error::ErrorCode, event::*, ids::*, inbox::InboxQuery, operation::EventQuery, org::*,
		runtime::*, usage::*,
	},
};
use support::*;

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, agents, 9).await?;
	for n in 0..agents {
		share(&office, n, AgentAccess::Workspace).await?;
	}
	Ok(office)
}

/// Says who may ask the agent.
async fn share(office: &Office, n: usize, access: AgentAccess) -> Outcome {
	let wanted = PutAgent {
		name: format!("worker {n}"),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: Some(access),
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(9),
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	office.runtime.put_agent(&office.workspace.id, &office.runtime_id, &format!("w{n}"), &wanted).await?;
	Ok(())
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn agent(office: &Office, n: usize) -> Party {
	Party::Agent(office.agents[n].id.clone())
}

async fn change(office: &Office, wanted: UpdateWorkspace) -> Result<Workspace, Error> {
	let id = &office.workspace.id;
	let now = office.person.get_workspace(id).await?.revision;
	office.person.update_workspace(id, now, &wanted, &random()).await
}

async fn appoint(office: &Office, n: Option<usize>) -> Result<Workspace, Error> {
	let coordinator = Some(n.map(|n| office.agents[n].id.clone()));
	change(office, UpdateWorkspace { coordinator, coordinator_reads_all: n.is_some(), ..Default::default() }).await
}

async fn ask(office: &Office, who: &Client) -> Result<Ask, Error> {
	who.ask_coordinator(
		&office.workspace.id,
		&AskCoordinator { text: "How is it going?".into(), extensions: Default::default() },
		&random(),
	)
	.await
}

async fn answer(office: &Office, who: &Client, ask: &Ask) -> Result<Ask, Error> {
	let answer = AnswerAsk { answer: Answer::Question { text: "All is well".into(), note: None }, usage: None };
	who.answer_ask(&office.workspace.id, &ask.id, &answer, &random()).await
}

async fn add(office: &Office, subject: &str, role: Role) -> Outcome<Member> {
	let wanted = PutMember::new(subject, role);
	Ok(office.person.put_member(&office.workspace.id, subject, &wanted).await?)
}

async fn state(office: &Office, id: &AskId) -> Outcome<Ask> {
	Ok(office.person.get_ask(&office.workspace.id, id).await?)
}

fn all() -> AskQuery {
	AskQuery { to_coordinator: true, ..Default::default() }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_needs_no_work_and_shows_in_no_list_of_today() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 3).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	assert_eq!(code(ask(&office, person).await), Some(ErrorCode::InvalidState), "there is no coordinator");
	appoint(&office, Some(0)).await?;
	let runs = async || -> Outcome<Vec<Option<u64>>> {
		let limits = person.get_period_use(id, &PeriodUseQuery::default()).await?.limits;
		let of_runs = |limit: &PeriodLimit| matches!(limit.reason, StopReason::RunsPerPeriod | StopReason::RunsPerDay);
		Ok(limits.into_iter().filter(of_runs).map(|limit| limit.used).collect())
	};
	assert_eq!(runs().await?, [Some(0), Some(0)]);
	let asked = ask(&office, person).await?;
	assert_eq!((&asked.work_item_id, &asked.to, asked.state), (&None, &agent(&office, 0), AskState::Open));
	assert!(asked.escalates_at.is_some());
	assert_eq!(runs().await?, [Some(1), Some(1)], "it starts an agent and counts as a run");
	assert_eq!(code(ask(&office, person).await), Some(ErrorCode::LimitReached), "one question at a time");

	assert_eq!(person.list_asks(id, &AskQuery::default()).await?.items, []);
	let to_them = AskQuery { to_id: Some(office.agents[0].id.to_string()), ..Default::default() };
	assert_eq!(office.worker(0).list_asks(id, &to_them).await?.items, []);
	assert_eq!(person.list_asks(id, &all()).await?.items, std::slice::from_ref(&asked));
	assert_eq!(office.worker(0).list_asks(id, &all()).await?.items, std::slice::from_ref(&asked));
	// Another agent sees neither the question nor its event.
	assert_eq!(office.worker(1).list_asks(id, &all()).await?.items, []);
	assert_eq!(code(office.worker(1).get_ask(id, &asked.id).await), Some(ErrorCode::NotFound));
	assert_eq!(code(answer(&office, &office.worker(1), &asked).await), Some(ErrorCode::NotFound));
	assert_eq!(code(answer(&office, person, &asked).await), Some(ErrorCode::Forbidden));

	let done = answer(&office, &office.worker(0), &asked).await?;
	assert_eq!((done.state, &done.answered_by), (AskState::Answered, &Some(agent(&office, 0))));
	assert_eq!(code(answer(&office, &office.worker(0), &asked).await), Some(ErrorCode::AlreadyAnswered));
	let told = |events: EventSlice| -> Vec<(String, AskKind)> {
		let asks = events.items.into_iter().filter_map(|event| match event.body {
			EventBody::AskCreated(ask) => Some(("created".into(), ask)),
			EventBody::AskAnswered(ask) => Some(("answered".into(), ask)),
			_ => None,
		});
		asks.map(|(what, ask)| (what, ask.kind)).collect()
	};
	let both = [("created".to_owned(), AskKind::Question), ("answered".to_owned(), AskKind::Question)];
	let events = EventQuery { limit: Some(200), ..Default::default() };
	assert_eq!(told(person.list_events(id, &events).await?), both);
	assert_eq!(
		told(office.runtime.as_runtime(&office.runtime_id).list_events(id, &events).await?),
		both,
		"the coordinator's runtime hears of it"
	);
	assert_eq!(told(office.worker(1).list_events(id, &events).await?), []);
	ask(&office, person).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_those_ask_who_may_hear_the_answer() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	appoint(&office, Some(0)).await?;
	add(&office, "vic", Role::Viewer).await?;
	assert_eq!(code(ask(&office, &client(&guild.url, "dev-person-vic")).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(ask(&office, &client(&guild.url, "dev-person-eve")).await), Some(ErrorCode::NotFound));
	assert_eq!(code(ask(&office, &office.runtime.as_runtime(&office.runtime_id)).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(ask(&office, &office.worker(0)).await), Some(ErrorCode::Forbidden), "it asks itself");
	assert_eq!(code(ask(&office, &office.worker(1)).await), Some(ErrorCode::Forbidden), "it may not read all work");
	let scopes = vec![Scope::WorkPerform, Scope::WorkCreate, Scope::WorkspaceRead];
	office.person.put_connection(id, &office.runtime_id, &PutConnection::new(scopes)).await?;
	let asked = ask(&office, &office.worker(1)).await?;
	assert_eq!(asked.from, Actor::Agent(office.agents[1].id.clone()));

	// 20 may be open in all.
	for n in 1..20 {
		let name = format!("m{n}");
		add(&office, &name, Role::Member).await?;
		ask(&office, &client(&guild.url, &format!("dev-person-{name}"))).await?;
	}
	assert_eq!(code(ask(&office, &office.person).await), Some(ErrorCode::LimitReached));
	let m1 = client(&guild.url, "dev-person-m1");
	assert_eq!(code(m1.cancel_ask(id, &asked.id, &random()).await), Some(ErrorCode::Forbidden));
	assert_eq!(office.worker(1).cancel_ask(id, &asked.id, &random()).await?.state, AskState::Canceled);
	ask(&office, &office.person).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_ends_with_whoever_can_answer_or_asked() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 3).await?;
	let id = &office.workspace.id;
	let bob = add(&office, "bob", Role::Member).await?;
	let bobs = client(&guild.url, "dev-person-bob");
	let alice = Party::Member(office.workspace.escalation_contact.clone());
	appoint(&office, Some(0)).await?;

	let own = ask(&office, &bobs).await?;
	add(&office, "bob", Role::Viewer).await?;
	assert_eq!(code(bobs.cancel_ask(id, &own.id, &random()).await), Some(ErrorCode::Forbidden));
	assert_eq!(office.person.cancel_ask(id, &own.id, &random()).await?.state, AskState::Canceled);
	add(&office, "bob", Role::Member).await?;

	// Another coordinator gets it with the same id.
	let asked = ask(&office, &bobs).await?;
	appoint(&office, Some(1)).await?;
	let moved = state(&office, &asked.id).await?;
	assert_eq!((&moved.to, moved.state), (&agent(&office, 1), AskState::Open));
	assert_eq!(code(answer(&office, &office.worker(0), &asked).await), Some(ErrorCode::NotFound));
	answer(&office, &office.worker(1), &asked).await?;

	// Nobody answers in time, so a person does. The one who asks cannot answer themselves.
	let (late, own) = (ask(&office, &bobs).await?, ask(&office, &office.person).await?);
	let past = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(5);
	for ask in [&late, &own] {
		let key = format!("{id}/{}", ask.id);
		let change = |doc: &mut serde_json::Value| doc["ask"]["escalates_at"] = past.to_string().into();
		guild.edit_due(("asks", "i.late"), &key, past, change).await?;
	}
	let over = async || Ok(Some(state(&office, &late.id).await?).filter(|ask| ask.to == alice));
	let moved = until("it goes to a person", 30, over).await?;
	assert_eq!((moved.escalated_from, moved.pass_reason), (Some(agent(&office, 1)), Some(PassReason::NoAnswerInTime)));
	let over = async || Ok(Some(state(&office, &own.id).await?).filter(|ask| ask.state != AskState::Open));
	let ended = until("it ends", 30, over).await?;
	assert_eq!((ended.state, ended.pass_reason), (AskState::Canceled, Some(PassReason::NoAnswerInTime)));
	let entries = office.person.list_inbox(&InboxQuery::default()).await?.items;
	assert!(entries.iter().any(|entry| entry.ask_id == Some(late.id.clone()) && entry.work_item_id.is_none()));
	answer(&office, &office.person, &late).await?;

	// A private coordinator answers its owner only.
	share(&office, 1, AgentAccess::Owner).await?;
	let asked = ask(&office, &bobs).await?;
	assert_eq!((&asked.to, &asked.escalated_from), (&alice, &Some(agent(&office, 1))));
	assert_eq!(asked.pass_reason, Some(PassReason::NoAccess));
	answer(&office, &office.person, &asked).await?;
	share(&office, 1, AgentAccess::Workspace).await?;

	// While it is switched off, a person stands in, but not for a question of their own.
	let switch = async |enabled| {
		let now = office.person.get_agent(id, &office.agents[1].id, &Default::default()).await?.revision;
		office.person.update_agent(id, &office.agents[1].id, now, &UpdateAgent { enabled }, &random()).await
	};
	switch(false).await?;
	assert_eq!(code(ask(&office, &office.person).await), Some(ErrorCode::InvalidState));
	let asked = ask(&office, &bobs).await?;
	assert_eq!((&asked.to, asked.pass_reason), (&alice, Some(PassReason::AgentStopped)));
	answer(&office, &office.person, &asked).await?;
	switch(true).await?;

	// Without a coordinator the open ones go to a person too.
	let asked = ask(&office, &bobs).await?;
	appoint(&office, None).await?;
	let moved = state(&office, &asked.id).await?;
	assert_eq!((moved.to, moved.pass_reason), (alice, Some(PassReason::NotCoordinator)));
	office.person.remove_member(id, &bob.subject).await?;
	assert_eq!(state(&office, &asked.id).await?.state, AskState::Canceled, "whoever asked is gone");

	appoint(&office, Some(1)).await?;
	let asked = ask(&office, &office.person).await?;
	change(&office, UpdateWorkspace { state: Some(Lifecycle::Archived), ..Default::default() }).await?;
	assert_eq!(state(&office, &asked.id).await?.state, AskState::Canceled);
	assert_eq!(code(ask(&office, &office.person).await), Some(ErrorCode::InvalidState));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_from_before_the_question_came_back_does_not_count() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	appoint(&office, Some(0)).await?;
	let first = ask(&office, &office.person).await?;
	appoint(&office, Some(1)).await?;
	appoint(&office, Some(0)).await?;
	let now = state(&office, &first.id).await?;
	assert_eq!((&now.to, now.state), (&first.to, AskState::Open));
	assert!(now.revision > first.revision);

	let day = jiff::tz::TimeZone::UTC.to_datetime(jiff::Timestamp::now()).date();
	let (from, to) = (Date(day.yesterday()?), Date(day.tomorrow()?));
	let query = UsageQuery { by: UsageBy::Workspace, from, to, id: None, limit: None, cursor: None };
	let used = async || Outcome::Ok(office.person.get_usage(id, &query).await?.items.remove(0).input_tokens);
	let old = AnswerAsk {
		answer: Answer::Question { text: "From before".into(), note: None },
		usage: Some(Usage { input_tokens: 9, ..Default::default() }),
	};
	let coordinator = office.worker(0);
	let key = random();
	for _ in 0..2 {
		let late = coordinator.answer_ask_at(id, &first.id, first.revision, &old, &key).await;
		let Err(Error::Refused(refusal)) = late else { return Err(format!("it counted: {late:?}").into()) };
		assert_eq!(refusal.problem.code, ErrorCode::RevisionMismatch);
		assert_eq!(refusal.problem.conflict.unwrap_or_default().revision, Some(now.revision));
		assert_eq!(refusal.problem.current, Some(serde_json::json!(now.revision)), "for the drafts");
	}
	assert_eq!(state(&office, &first.id).await?, now);
	assert_eq!(used().await?, 0);
	let done = coordinator.answer_ask_at(id, &first.id, now.revision, &old, &random()).await?;
	assert_eq!((done.state, used().await?), (AskState::Answered, 9));
	// Once it is over, that is the answer, whatever the revision.
	let over = coordinator.answer_ask_at(id, &first.id, first.revision, &old, &random()).await;
	assert_eq!(code(over), Some(ErrorCode::AlreadyAnswered));
	// Without the header, everything is as it was.
	let next = ask(&office, &office.person).await?;
	appoint(&office, Some(1)).await?;
	appoint(&office, Some(0)).await?;
	assert_eq!(answer(&office, &coordinator, &next).await?.state, AskState::Answered);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_coordinator_passes_a_question_on() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	add(&office, "bob", Role::Member).await?;
	let bobs = client(&guild.url, "dev-person-bob");
	let alice = Party::Member(office.workspace.escalation_contact.clone());
	appoint(&office, Some(0)).await?;
	let coordinator = office.worker(0);
	let spent = |spend_micros| Some(Usage { spend_micros, ..Default::default() });

	let asked = ask(&office, &bobs).await?;
	let body = PassAsk { reason: PassReason::CannotJudge, note: None, usage: spent(4) };
	let passed = coordinator.pass_ask(id, &asked.id, asked.revision, &body, &random()).await?;
	assert_eq!((&passed.to, &passed.escalated_from), (&alice, &Some(agent(&office, 0))));
	assert_eq!((passed.state, passed.pass_reason), (AskState::Open, Some(PassReason::CannotJudge)));
	assert_eq!(bobs.get_ask(id, &asked.id).await?, passed);
	answer(&office, &office.person, &asked).await?;

	// Only whoever asked could answer this one, so it ends, and they see why.
	let own = ask(&office, &office.person).await?;
	let body = PassAsk { reason: PassReason::NoModel, note: None, usage: spent(2) };
	let ended = coordinator.pass_ask(id, &own.id, own.revision, &body, &random()).await?;
	assert_eq!((ended.state, ended.pass_reason), (AskState::Canceled, Some(PassReason::NoModel)));
	assert_eq!((&ended.to, &ended.escalated_from), (&agent(&office, 0), &None));
	let events = office.person.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	let told = events.iter().filter_map(|event| match &event.body {
		EventBody::AskCanceled(told) if told.id == own.id => Some(told.pass_reason),
		_ => None,
	});
	assert_eq!(told.collect::<Vec<_>>(), [Some(PassReason::NoModel)]);
	let body = PassAsk { reason: PassReason::Other, note: None, usage: None };
	let again = coordinator.pass_ask(id, &own.id, ended.revision, &body, &random()).await;
	assert_eq!(code(again), Some(ErrorCode::AlreadyAnswered));

	let day = jiff::tz::TimeZone::UTC.to_datetime(jiff::Timestamp::now()).date();
	let (from, to) = (Date(day.yesterday()?), Date(day.tomorrow()?));
	let query = UsageQuery { by: UsageBy::Workspace, from, to, id: None, limit: None, cursor: None };
	assert_eq!(office.person.get_usage(id, &query).await?.items.remove(0).spend_micros, Some(6));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_starts_no_other_coordinator_past_the_limit_of_the_day() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_MAX_RUNS_PER_DAY", "1".into())]).await?;
	let office = open(&guild, 2).await?;
	add(&office, "bob", Role::Member).await?;
	appoint(&office, Some(0)).await?;
	let asked = ask(&office, &client(&guild.url, "dev-person-bob")).await?;
	appoint(&office, Some(1)).await?;
	let now = state(&office, &asked.id).await?;
	let alice = Party::Member(office.workspace.escalation_contact.clone());
	assert_eq!((&now.to, now.state), (&alice, AskState::Open), "a person answers it");
	guild.clean().await
}
