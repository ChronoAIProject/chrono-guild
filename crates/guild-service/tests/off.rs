//! Nothing starts an agent that is paused or switched off, or that only gives work. What it had begun may end.

mod support;

use std::time::Duration;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*, common::*, error::ErrorCode, event::EventBody, inbox::InboxState, lifecycle::Status,
		operation::EventQuery, org::*, runtime::*, work::*,
	},
};
use support::*;

#[derive(Clone, Copy, Debug)]
enum Off {
	Paused,
	Switched,
	GivesOnly,
}

const ALL: [Off; 3] = [Off::Paused, Off::Switched, Off::GivesOnly];

/// An office whose escalation contact is Bob, so that a question of Alice can go to somebody else.
struct Place {
	office: Office,
	contact: Party,
	bob: Client,
}

impl Place {
	async fn new(guild: &Guild) -> Outcome<Self> {
		let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let office = Office::open_as(callers, Delivery::Stream, 3, 9).await?;
		let contact = office.other_contact().await?;
		Ok(Self { office, contact, bob: client(&guild.url, "dev-person-bob") })
	}

	fn agent(&self, n: usize) -> Party {
		Party::Agent(self.office.agents[n].id.clone())
	}

	fn as_registered(&self, n: usize) -> PutAgent {
		let agent = &self.office.agents[n];
		PutAgent {
			name: agent.name.clone(),
			description: agent.description.clone(),
			model: None,
			owner: NewAgentOwner::Person("alice".into()),
			access: Some(agent.access),
			state: None,
			takes_work: None,
			scopes: None,
			max_concurrent_runs: Some(agent.max_concurrent_runs),
			capabilities: vec![],
			supports: vec![],
			skills: vec![],
			resources: vec![],
			extensions: Default::default(),
		}
	}

	async fn register(&self, n: usize, wanted: &PutAgent) -> Result<Agent, Error> {
		let office = &self.office;
		let name = &office.agents[n].external_id;
		office.runtime.put_agent(&office.workspace.id, &office.runtime_id, name, wanted).await
	}

	async fn turn(&self, n: usize, how: Off, on: bool) -> Outcome {
		let (id, agent) = (&self.office.workspace.id, &self.office.agents[n].id);
		let now = self.office.person.get_agent(id, agent, &Default::default()).await?;
		match how {
			Off::Switched => {
				let change = UpdateAgent { enabled: on };
				self.office.person.update_agent(id, agent, now.revision, &change, &random()).await?;
			}
			Off::Paused => {
				let state = Some(if on { AgentState::Active } else { AgentState::Paused });
				self.register(n, &PutAgent { state, access: Some(now.access), ..self.as_registered(n) }).await?;
			}
			Off::GivesOnly => {
				let (takes_work, access) = (Some(on), Some(now.access));
				self.register(n, &PutAgent { takes_work, access, ..self.as_registered(n) }).await?;
			}
		}
		Ok(())
	}

	/// The first agent works on something and asks with the client.
	async fn asker(&self) -> Outcome<(WorkItem, Client)> {
		let item = self.office.assign(0).await?;
		let (_, asker) = self.hold(0, &item).await?;
		Ok((item, asker))
	}

	async fn hold(&self, n: usize, item: &WorkItem) -> Outcome<(Held, Client)> {
		let (id, worker) = (&self.office.workspace.id, self.office.worker(n));
		let held = Held::from(&worker.claim_work_item(id, &item.id, &claim(None), &random()).await?);
		Ok((held.clone(), worker.during(&held)))
	}

	async fn ask(&self, who: &Client, item: &WorkItem, n: usize) -> Result<Ask, Error> {
		who.create_ask(&self.office.workspace.id, &item.id, &question(self.agent(n)), &random()).await
	}

	async fn read(&self, ask: &Ask) -> Outcome<Ask> {
		Ok(self.office.person.get_ask(&self.office.workspace.id, &ask.id).await?)
	}

	async fn open_asks(&self, item: &WorkItem) -> Outcome<Vec<Ask>> {
		let query = AskQuery { work_item_id: Some(item.id.clone()), state: Some(AskState::Open), ..Default::default() };
		Ok(self.office.person.list_asks(&self.office.workspace.id, &query).await?.items)
	}

	/// Work of the first agent that is handed in and waits for this review.
	async fn handed_in(&self, review: ReviewPolicy, department: Option<&Department>) -> Outcome<WorkItem> {
		let mut task = self.office.task(0);
		task.review = review;
		task.department_id = department.map(|department| department.id.clone());
		let item = self.office.person.create_work_item(&self.office.workspace.id, &task, &random()).await?;
		let (held, _) = self.hold(0, &item).await?;
		submit(&self.office.worker(0), &held).await?;
		Ok(item)
	}

	async fn appoint(&self, n: Option<usize>) -> Outcome {
		let (id, alice) = (&self.office.workspace.id, &self.office.person);
		let coordinator = Some(n.map(|n| self.office.agents[n].id.clone()));
		let wanted = UpdateWorkspace { coordinator, coordinator_reads_all: n.is_some(), ..Default::default() };
		alice.update_workspace(id, alice.get_workspace(id).await?.revision, &wanted, &random()).await?;
		Ok(())
	}

	/// A department that the second agent leads.
	async fn led(&self) -> Outcome<Department> {
		let wanted = CreateDepartment {
			name: "Research".into(),
			description: String::new(),
			instructions: String::new(),
			leader: leads(&self.agent(1)),
			members: (0..3).map(|n| self.agent(n)).collect(),
			roles: vec![],
			routing: Routing::Leader,
			max_concurrent_runs: None,
			limits: Limits::default(),
			external_id: None,
			extensions: Default::default(),
		};
		Ok(self.office.person.create_department(&self.office.workspace.id, &wanted, &random()).await?)
	}

	/// All that anybody heard of this ask, in order.
	async fn told(&self, ask: &Ask) -> Outcome<Vec<(&'static str, Party, Option<Party>, Option<PassReason>)>> {
		let query = EventQuery { limit: Some(200), ..Default::default() };
		let events = self.office.person.list_events(&self.office.workspace.id, &query).await?.items;
		let told = events.into_iter().filter_map(|event| {
			let (what, ask) = match event.body {
				EventBody::AskCreated(told) if told.id == ask.id => ("created", told),
				EventBody::AskEscalated(told) if told.id == ask.id => ("escalated", told),
				EventBody::AskAnswered(told) if told.id == ask.id => ("answered", told),
				EventBody::AskCanceled(told) if told.id == ask.id => ("canceled", told),
				_ => return None,
			};
			Some((what, ask.to, ask.escalated_from, ask.pass_reason))
		});
		Ok(told.collect())
	}

	/// The ask went from this agent to the contact because the agent is off.
	fn check_moved(&self, before: &Ask, now: &Ask, n: usize) {
		let expected = Ask {
			revision: Revision(before.revision.0 + 1),
			to: self.contact.clone(),
			escalates_at: None,
			escalated_from: Some(self.agent(n)),
			pass_reason: Some(PassReason::AgentStopped),
			..before.clone()
		};
		assert_eq!(*now, expected);
	}
}

fn question(to: Party) -> CreateAsk {
	CreateAsk {
		to,
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	}
}

fn text(text: &str) -> AnswerAsk {
	AnswerAsk { answer: Answer::Question { text: text.into(), note: None }, usage: None }
}

fn verdict() -> AnswerAsk {
	AnswerAsk { answer: Answer::Review { verdict: Verdict::Approve, feedback: String::new() }, usage: None }
}

async fn submit(worker: &Client, held: &Held) -> Result<WorkItem, Error> {
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	worker.submit_run(held, &submit, &random()).await
}

fn code<T>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.err().and_then(|error| error.code())
}

#[track_caller]
fn refused_as_off(outcome: Result<Ask, Error>, how: Off) {
	let Err(Error::Refused(refusal)) = outcome else { panic!("{how:?}: {outcome:?}") };
	let word = match how {
		Off::Paused => "paused",
		Off::Switched => "switched off",
		Off::GivesOnly => {
			assert_eq!(refusal.problem.code, ErrorCode::InvalidRequest);
			assert_eq!(refusal.problem.errors[0].field, "/to/id");
			return assert_eq!(refusal.problem.errors[0].message, "is an agent that only gives work and takes none");
		}
	};
	assert_eq!(refusal.problem.code, ErrorCode::InvalidState);
	assert_eq!(refusal.problem.conflict.clone().and_then(|c| c.status).as_deref(), Some("paused"));
	assert_eq!(
		refusal.problem.detail,
		format!("This agent is {word}. Ask somebody else, or give it work, which waits until it is back.")
	);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_to_an_agent_that_is_off_is_refused() -> Outcome {
	let guild = Guild::start(2).await?;
	for how in ALL {
		let place = Place::new(&guild).await?;
		let (id, alice) = (&place.office.workspace.id, &place.office.person);
		let (item, asker) = place.asker().await?;
		place.turn(1, how, false).await?;
		refused_as_off(place.ask(&asker, &item, 1).await, how);
		refused_as_off(place.ask(alice, &item, 1).await, how);
		assert_eq!(place.open_asks(&item).await?, []);
		place.ask(&asker, &item, 2).await?;

		if matches!(how, Off::GivesOnly) {
			continue;
		}
		let waits = place.office.assign(1).await?;
		assert_eq!((waits.status, &waits.holds[..]), (Status::Queued, &[Hold::Capacity][..]));
		place.turn(1, how, true).await?;
		place.office.worker(1).claim_work_item(id, &waits.id, &claim(None), &random()).await?;
		assert_eq!(place.ask(&asker, &item, 1).await?.to, place.agent(1));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_question_goes_to_a_person_at_once() -> Outcome {
	let guild = Guild::start(2).await?;
	for how in ALL {
		let place = Place::new(&guild).await?;
		let (id, alice, helper) = (&place.office.workspace.id, &place.office.person, place.office.worker(1));
		let (item, asker) = place.asker().await?;
		let (by_agent, by_person) = (place.ask(&asker, &item, 1).await?, place.ask(alice, &item, 1).await?);
		let elsewhere = place.ask(&asker, &item, 2).await?;
		alice.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
		let by_contact = place.ask(&place.bob, &item, 1).await;
		// Only its owner starts a private agent.
		assert_eq!(code(by_contact), Some(ErrorCode::Forbidden));
		place.register(1, &PutAgent { access: Some(AgentAccess::Workspace), ..place.as_registered(1) }).await?;
		let by_contact = place.ask(&place.bob, &item, 1).await?;

		place.turn(1, how, false).await?;
		for ask in [&by_agent, &by_person] {
			let now = place.read(ask).await?;
			place.check_moved(ask, &now, 1);
			let (to, from) = (place.agent(1), place.contact.clone());
			let moved = ("escalated", from, Some(to.clone()), Some(PassReason::AgentStopped));
			assert_eq!(place.told(ask).await?, [("created", to, None, None), moved]);
		}
		assert_eq!(place.read(&by_contact).await?.state, AskState::Canceled, "{how:?}: nobody else is there to tell");
		assert_eq!(place.read(&elsewhere).await?, elsewhere);
		let inbox = place.bob.list_inbox(&Default::default()).await?.items;
		assert_eq!(inbox.iter().filter(|entry| entry.ask_id == Some(by_agent.id.clone())).count(), 1);

		// The agent has no say in it any more.
		let pass = PassAsk { reason: PassReason::AgentStopped, note: None, usage: None };
		for revision in [by_agent.revision, Revision(by_agent.revision.0 + 1)] {
			let passed = helper.pass_ask(id, &by_agent.id, revision, &pass, &random()).await;
			assert_eq!(code(passed), Some(ErrorCode::Forbidden));
		}

		// It does not come back.
		place.turn(1, how, true).await?;
		place.check_moved(&by_agent, &place.read(&by_agent).await?, 1);
		assert_eq!(
			code(helper.answer_ask(id, &by_agent.id, &text("Red"), &random()).await),
			Some(ErrorCode::Forbidden)
		);
		let answered = place.bob.answer_ask(id, &by_agent.id, &text("Green"), &random()).await?;
		assert_eq!((answered.state, answered.answered_by), (AskState::Answered, Some(place.contact.clone())));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_review_goes_to_a_person_while_the_reviewer_is_off() -> Outcome {
	let guild = Guild::start(2).await?;
	for how in ALL {
		let place = Place::new(&guild).await?;
		let id = &place.office.workspace.id;
		let named = || ReviewPolicy::Reviewer { reviewer: place.agent(1) };
		let led = place.led().await?;
		place.turn(1, how, false).await?;
		let mut handed_in = vec![place.handed_in(ReviewPolicy::Leader { role: None }, Some(&led)).await?];
		if !matches!(how, Off::GivesOnly) {
			handed_in.push(place.handed_in(named(), None).await?);
		}
		for item in handed_in {
			let ask = place.open_asks(&item).await?.remove(0);
			assert_eq!((&ask.to, &ask.escalated_from), (&place.contact, &Some(place.agent(1))), "{how:?}");
			assert_eq!(ask.pass_reason, Some(PassReason::AgentStopped), "{how:?}");
			place.bob.answer_ask(id, &ask.id, &verdict(), &random()).await?;
			let done = place.office.person.get_work_item(id, item.id.as_str()).await?;
			assert_eq!(done.status, Status::Completed);
		}
		place.turn(1, how, true).await?;
		let again = place.handed_in(named(), None).await?;
		assert_eq!(place.open_asks(&again).await?.remove(0).to, place.agent(1));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_review_goes_to_a_person_at_once() -> Outcome {
	let guild = Guild::start(2).await?;
	for how in ALL {
		let place = Place::new(&guild).await?;
		let item = place.handed_in(ReviewPolicy::Reviewer { reviewer: place.agent(1) }, None).await?;
		let open = place.open_asks(&item).await?.remove(0);
		assert_eq!(open.to, place.agent(1));
		place.turn(1, how, false).await?;
		place.check_moved(&open, &place.read(&open).await?, 1);
	}
	guild.clean().await
}

/// It says so with the revision that it read before. What it costs counts like any other answer.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_had_begun_still_counts() -> Outcome {
	let guild = Guild::start(2).await?;
	for how in ALL {
		let place = Place::new(&guild).await?;
		let (id, alice, helper) = (&place.office.workspace.id, &place.office.person, place.office.worker(1));
		let (item, asker) = place.asker().await?;
		let ask = place.ask(&asker, &item, 1).await?;
		let taken = place.ask(&asker, &item, 1).await?;
		let gone = place.ask(&asker, &item, 1).await?;
		let review = place.handed_in(ReviewPolicy::Reviewer { reviewer: place.agent(1) }, None).await?;
		let review = place.open_asks(&review).await?.remove(0);
		let mut task = place.office.task(0);
		task.assignee = Some(Assignee::from(place.led().await?.id));
		let routed = alice.create_work_item(id, &task, &random()).await?;
		let route = place.open_asks(&routed).await?.remove(0);
		place.appoint(Some(1)).await?;
		let of_all = alice
			.ask_coordinator(
				id,
				&AskCoordinator { text: "How is it?".into(), extensions: Default::default() },
				&random(),
			)
			.await?;
		assert_eq!([&review.to, &route.to, &of_all.to], [&place.agent(1); 3]);
		place.turn(1, how, false).await?;

		let moved = Revision(ask.revision.0 + 1);
		let answer =
			AnswerAsk { usage: Some(Usage { input_tokens: 7, spend_micros: 5, ..Default::default() }), ..text("Red") };
		let bare = helper.answer_ask(id, &ask.id, &answer, &random()).await;
		assert_eq!(code(bare), Some(ErrorCode::Forbidden), "it does not say that it had begun");
		let begun_later = helper.answer_ask_at(id, &ask.id, moved, &answer, &random()).await;
		assert_eq!(code(begun_later), Some(ErrorCode::Forbidden));
		let other = place.office.worker(2).answer_ask_at(id, &ask.id, ask.revision, &answer, &random()).await;
		assert_eq!(code(other), Some(ErrorCode::NotFound));
		let not_asked = asker.answer_ask_at(id, &ask.id, ask.revision, &answer, &random()).await;
		assert_eq!(code(not_asked), Some(ErrorCode::Forbidden), "it sees the question, but had no part in the answer");
		place.check_moved(&ask, &place.read(&ask).await?, 1);

		let key = random();
		let answered = helper.answer_ask_at(id, &ask.id, ask.revision, &answer, &key).await?;
		let expected = Ask {
			revision: Revision(moved.0 + 1),
			state: AskState::Answered,
			answer: Some(answer.answer.clone()),
			answered_by: Some(place.agent(1)),
			escalates_at: None,
			..ask.clone()
		};
		assert_eq!(Ask { answered_at: None, ..answered.clone() }, expected);
		assert_eq!(helper.answer_ask_at(id, &ask.id, ask.revision, &answer, &key).await?, answered);
		let usage = alice.get_work_item(id, item.id.as_str()).await?.usage;
		assert_eq!((usage.input_tokens, usage.spend_micros), (7, Some(5)));
		let told = place.told(&ask).await?;
		assert_eq!(told.last(), Some(&("answered", place.agent(1), None, None)), "{told:?}");
		let inbox = place.bob.list_inbox(&Default::default()).await?.items;
		let left =
			inbox.iter().filter(|entry| entry.ask_id == Some(ask.id.clone()) && entry.state != InboxState::Archived);
		assert_eq!(left.count(), 0, "Bob has nothing left to do");

		// Whoever is first answers.
		place.bob.answer_ask(id, &taken.id, &text("Green"), &random()).await?;
		asker.cancel_ask(id, &gone.id, &random()).await?;
		for late in [&taken, &gone] {
			let late = helper.answer_ask_at(id, &late.id, late.revision, &answer, &random()).await;
			assert_eq!(code(late), Some(ErrorCode::AlreadyAnswered));
		}

		helper.answer_ask_at(id, &review.id, review.revision, &verdict(), &random()).await?;
		let done = alice.get_work_item(id, review.work_item_id.as_ref().unwrap().as_str()).await?;
		assert_eq!(done.status, Status::Completed);
		let to = Answer::Routing { assignee: Assignee::Agent(place.office.agents[2].id.clone()), note: String::new() };
		let chosen = AnswerAsk { answer: to, usage: None };
		helper.answer_ask_at(id, &route.id, route.revision, &chosen, &random()).await?;
		place.hold(2, &routed).await?;
		let said = helper.answer_ask_at(id, &of_all.id, of_all.revision, &text("Well"), &random()).await?;
		assert_eq!((said.state, said.answered_by), (AskState::Answered, Some(place.agent(1))));
	}
	guild.clean().await
}

/// Whoever is no longer asked, or may no longer do it, does not answer either.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_had_begun_needs_the_same_rights() -> Outcome {
	let guild = Guild::start(2).await?;
	for (how, case) in ALL.into_iter().flat_map(|how| {
		["nothing", "archived", "access", "coordinator", "choice", "reviewer", "leader"].map(|case| (how, case))
	}) {
		let place = Place::new(&guild).await?;
		let (id, alice) = (&place.office.workspace.id, &place.office.person);
		alice.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
		let shared = PutAgent { access: Some(AgentAccess::Workspace), ..place.as_registered(1) };
		let led = place.led().await?;
		let (ask, answer) = match case {
			"coordinator" => {
				place.appoint(Some(1)).await?;
				let asked = AskCoordinator { text: "How is it?".into(), extensions: Default::default() };
				(alice.ask_coordinator(id, &asked, &random()).await?, text("Well"))
			}
			"choice" => {
				place.appoint(Some(1)).await?;
				let task = CreateWorkItem { assignee: None, ..place.office.task(0) };
				let item = alice.create_work_item(id, &task, &random()).await?;
				let assignee = Assignee::Agent(place.office.agents[2].id.clone());
				let answer = AnswerAsk { answer: Answer::Routing { assignee, note: String::new() }, usage: None };
				(place.open_asks(&item).await?.remove(0), answer)
			}
			"reviewer" | "leader" => {
				let named = ReviewPolicy::Reviewer { reviewer: place.agent(1) };
				let policy = if case == "leader" { ReviewPolicy::Leader { role: None } } else { named };
				let item = place.handed_in(policy, Some(&led)).await?;
				(place.open_asks(&item).await?.remove(0), verdict())
			}
			_ => {
				place.register(1, &shared).await?;
				let item = place.office.assign(0).await?;
				alice.put_member(id, "cara", &PutMember::new("Cara", Role::Admin)).await?;
				(place.ask(&client(&guild.url, "dev-person-cara"), &item, 1).await?, text("Red"))
			}
		};
		assert_eq!(ask.to, place.agent(1), "{case}");
		place.turn(1, how, false).await?;
		assert_eq!(place.read(&ask).await?.to, place.contact, "{case}");
		match case {
			"nothing" => {}
			"archived" => {
				place.office.runtime.archive_agent(id, &place.office.runtime_id, "w1").await?;
			}
			"access" => {
				let state = matches!(how, Off::Paused).then_some(AgentState::Paused);
				let access = Some(AgentAccess::Owner);
				let takes_work = matches!(how, Off::GivesOnly).then_some(false);
				place.register(1, &PutAgent { state, takes_work, access, ..place.as_registered(1) }).await?;
			}
			"coordinator" | "choice" => place.appoint(None).await?,
			"reviewer" => {
				let item = ask.work_item_id.as_ref().ok_or("no work")?;
				let now = alice.get_work_item(id, item.as_str()).await?.revision;
				let review = Some(ReviewPolicy::Reviewer { reviewer: place.agent(2) });
				let change = UpdateWorkItem { review, ..Default::default() };
				alice.update_work_item(id, item, now, &change, &random()).await?;
			}
			"leader" => {
				let change = UpdateDepartment { leader: Some(leads(&place.agent(2))), ..Default::default() };
				alice.update_department(id, &led.id, led.revision, &change, &random()).await?;
			}
			_ => unreachable!(),
		}
		let before = place.read(&ask).await?;
		let late = place.office.worker(1).answer_ask_at(id, &ask.id, ask.revision, &answer, &random()).await;
		if case == "nothing" {
			assert_eq!(late?.answered_by, Some(place.agent(1)));
			continue;
		}
		// A new reviewer or leader gets a new ask.
		let over = ["reviewer", "leader"].contains(&case);
		assert_eq!(before.state, if over { AskState::Canceled } else { AskState::Open }, "{how:?}, {case}");
		let expected = if over { ErrorCode::AlreadyAnswered } else { ErrorCode::Forbidden };
		assert_eq!(code(late), Some(expected), "{how:?}, {case}");
		assert_eq!(place.read(&ask).await?, before);
	}
	guild.clean().await
}

/// The agent had not heard of it yet, so it cannot have begun to answer it.
#[tokio::test(flavor = "multi_thread")]
async fn an_ask_that_a_stop_held_back_goes_to_a_person() -> Outcome {
	let guild = Guild::start(2).await?;
	let root = client(&guild.url, "dev-person-root");
	let (mut knew, mut never_knew) = (0, 0);
	for round in 0..8 {
		let place = Place::new(&guild).await?;
		let id = &place.office.workspace.id;
		let mut task = place.office.task(0);
		task.review = ReviewPolicy::Reviewer { reviewer: place.agent(1) };
		let item = place.office.person.create_work_item(id, &task, &random()).await?;
		let (held, _) = place.hold(0, &item).await?;
		root.stop_workspace(id, &StopWorkspace { reason: "A test".into() }).await?;
		submit(&place.office.worker(0), &held).await?;
		let ask = place.open_asks(&item).await?.remove(0);
		assert_eq!((&ask.to, place.told(&ask).await?.len()), (&place.agent(1), 0));
		root.resume_workspace(id).await?;
		// A replica tells everyone now, and the switch comes before that or after it.
		tokio::time::sleep(Duration::from_millis(if round < 4 { 0 } else { 1500 })).await;
		place.turn(1, ALL[round % 3], false).await?;
		let told = until("somebody hears of it", 30, async || {
			Ok(Some(place.told(&ask).await?).filter(|told| !told.is_empty()))
		});
		let told = told.await?;
		let now = place.read(&ask).await?;
		assert_eq!((&now.to, now.pass_reason), (&place.contact, Some(PassReason::AgentStopped)));
		let late = place.office.worker(1).answer_ask_at(id, &ask.id, ask.revision, &verdict(), &random()).await;
		let moved = (place.contact.clone(), Some(place.agent(1)), Some(PassReason::AgentStopped));
		if told[0].1 == place.agent(1) {
			knew += 1;
			assert_eq!(told[1..], [("escalated", moved.0, moved.1, moved.2)]);
			assert_eq!(late?.state, AskState::Answered);
		} else {
			never_knew += 1;
			assert_eq!(told, [("created", moved.0, moved.1, moved.2)]);
			assert_eq!(code(late), Some(ErrorCode::Forbidden));
		}
	}
	println!("the agent had heard of {knew} and not of {never_knew}");
	guild.clean().await
}

/// An older version left them with the agent. They keep their time, and everybody can still answer or pass them on.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_from_before_the_update_keeps_its_time() -> Outcome {
	let guild = Guild::start(2).await?;
	let place = Place::new(&guild).await?;
	let (id, helper) = (&place.office.workspace.id, place.office.worker(1));
	let (item, asker) = place.asker().await?;
	let (first, second) = (place.ask(&asker, &item, 1).await?, place.ask(&asker, &item, 1).await?);
	for ask in [&first, &second] {
		let forget = |doc: &mut serde_json::Value| drop(doc.as_object_mut().unwrap().remove("begun"));
		guild.edit("asks", &format!("{id}/{}", ask.id), forget).await?;
	}
	let agent = format!("{id}/{}", place.office.agents[1].id);
	guild.edit("agents", &agent, |doc| doc["agent"]["enabled"] = false.into()).await?;
	assert_eq!([place.read(&first).await?, place.read(&second).await?], [first.clone(), second.clone()]);
	let pass = PassAsk { reason: PassReason::AgentStopped, note: None, usage: None };
	let passed = helper.pass_ask(id, &first.id, first.revision, &pass, &random()).await?;
	place.check_moved(&first, &passed, 1);
	let answered = helper.answer_ask(id, &second.id, &text("Red"), &random()).await?;
	assert_eq!(answered.answered_by, Some(place.agent(1)));
	guild.clean().await
}

/// Two replicas, one of which stores the question while the other one switches the agent off.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_and_the_switch_at_the_same_moment() -> Outcome {
	let guild = Guild::start(2).await?;
	let place = Place::new(&guild).await?;
	let id = &place.office.workspace.id;
	let (item, _) = place.asker().await?;
	let there = client(guild.replicas[1].url.as_str(), "dev-person-alice");
	let (mut asked_first, mut off_first) = (0, 0);
	for round in 0..30 {
		let how = ALL[round % 3];
		let after = async |most| tokio::time::sleep(Duration::from_millis(pick(most) as u64)).await;
		let ask = async {
			after(12).await;
			place.ask(&there, &item, 1).await
		};
		let turn = async {
			after(12).await;
			place.turn(1, how, false).await
		};
		let (asked, turned) = tokio::join!(ask, turn);
		turned?;
		match asked {
			Ok(ask) => {
				asked_first += 1;
				place.check_moved(&ask, &place.read(&ask).await?, 1);
				place.bob.answer_ask(id, &ask.id, &text("Green"), &random()).await?;
			}
			Err(error) => {
				off_first += 1;
				refused_as_off(Err(error), how);
			}
		}
		assert_eq!(place.open_asks(&item).await?, []);
		place.turn(1, how, true).await?;
	}
	println!("the question was first {asked_first} times, the switch {off_first} times");
	guild.clean().await
}

/// The agent finishes its answer while the contact gives theirs.
#[tokio::test(flavor = "multi_thread")]
async fn one_of_two_answers_counts() -> Outcome {
	let guild = Guild::start(2).await?;
	let place = Place::new(&guild).await?;
	let id = &place.office.workspace.id;
	let (item, asker) = place.asker().await?;
	let there = client(guild.replicas[1].url.as_str(), "dev-person-bob");
	for round in 0..20 {
		let ask = place.ask(&asker, &item, 1).await?;
		place.turn(1, ALL[round % 3], false).await?;
		let helper = place.office.worker(1);
		let (red, green, first, second) = (text("Red"), text("Green"), random(), random());
		let (late, theirs) = tokio::join!(
			helper.answer_ask_at(id, &ask.id, ask.revision, &red, &first),
			there.answer_ask(id, &ask.id, &green, &second),
		);
		let now = place.read(&ask).await?;
		let (won, lost) = if late.is_ok() { (late, theirs) } else { (theirs, late) };
		assert_eq!(won?, now);
		assert_eq!(code(lost), Some(ErrorCode::AlreadyAnswered));
		assert_eq!(place.told(&ask).await?.iter().filter(|told| told.0 == "answered").count(), 1);
		place.turn(1, ALL[round % 3], true).await?;
	}
	guild.clean().await
}
