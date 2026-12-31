//! Work and reviews for a role go to whoever has it, in the department or below it, and nobody checks what they did.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*, common::*, error::ErrorCode, event::*, lifecycle::Status, operation::*, org::*, runtime::*, work::*,
	},
};
use support::*;

/// The main department and two below it, each led by a member of the one above. Agents 0, 2 and 5 lead, and nobody
/// else is in more than one of them.
struct House {
	guild: Guild,
	office: Office,
	main: Department,
	below: Department,
	lowest: Department,
}

fn role(name: &str, members: Vec<Party>) -> DepartmentRole {
	DepartmentRole { name: name.into(), description: format!("What a {name} does"), members }
}

fn agent(office: &Office, n: usize) -> Party {
	Party::Agent(office.agents[n].id.clone())
}

fn for_role(department: &Department, role: &str) -> Option<Assignee> {
	Some(Assignee::Department { id: department.id.clone(), role: Some(role.into()) })
}

fn done() -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

fn by_role(role: &str) -> ReviewPolicy {
	ReviewPolicy::Leader { role: Some(role.into()) }
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

/// The fields that a refusal names, with what is wrong.
fn wrong<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Vec<(String, String)> {
	let Err(Error::Refused(refusal)) = outcome else { panic!("it must be refused: {outcome:?}") };
	refusal.problem.errors.into_iter().map(|error| (error.field, error.message)).collect()
}

async fn department(
	office: &Office,
	name: &str,
	members: &[usize],
	routing: Routing,
	roles: Vec<DepartmentRole>,
) -> Result<Department, Error> {
	let wanted = CreateDepartment {
		name: name.into(),
		description: String::new(),
		instructions: String::new(),
		leader: leads(&agent(office, members[0])),
		members: members.iter().map(|n| agent(office, *n)).collect(),
		roles,
		routing,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	office.person.create_department(&office.workspace.id, &wanted, &random()).await
}

impl House {
	/// Send an explicit null even when the typed client would leave the field out.
	async fn patch<T: serde::de::DeserializeOwned>(
		&self,
		path: &str,
		at: Revision,
		body: serde_json::Value,
	) -> Outcome<T> {
		let url = format!("{}/v1/workspaces/{}/{path}", self.guild.url, self.office.workspace.id);
		let response = reqwest::Client::new()
			.patch(url)
			.bearer_auth("dev-person-alice")
			.header("if-match", format!("\"{}\"", at.0))
			.header("idempotency-key", random())
			.header("content-type", "application/json")
			.body(body.to_string())
			.send()
			.await?
			.error_for_status()?;
		Ok(serde_json::from_slice(&response.bytes().await?)?)
	}

	async fn open() -> Outcome<Self> {
		Self::with_capacity(1).await
	}

	async fn with_capacity(capacity: u32) -> Outcome<Self> {
		let guild = Guild::start(2).await?;
		let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let office = Office::open_as(callers, Delivery::Stream, 8, capacity).await?;
		let is = |n| agent(&office, n);
		let open = vec![role("Builder", vec![]), role("Tester", vec![])];
		let main = department(&office, "Product", &[0, 1, 2], Routing::Open, open).await?;
		let staff = vec![role("Builder", vec![is(3)]), role("Tester", vec![is(4)])];
		let below = department(&office, "Backend", &[2, 3, 4, 5], Routing::Leader, staff).await?;
		let lowest = department(&office, "Storage", &[5, 6], Routing::Open, vec![role("TESTER", vec![is(6)])]).await?;
		Ok(Self { guild, office, main, below, lowest })
	}

	async fn create(&self, change: impl FnOnce(&mut CreateWorkItem)) -> Result<WorkItem, Error> {
		let mut task = self.office.task(0);
		change(&mut task);
		self.office.person.create_work_item(&self.office.workspace.id, &task, &random()).await
	}

	async fn give(&self, department: &Department, role: &str) -> Result<WorkItem, Error> {
		self.create(|task| task.assignee = for_role(department, role)).await
	}

	async fn read(&self, item: &WorkItem) -> Outcome<WorkItem> {
		Ok(self.office.person.get_work_item(&self.office.workspace.id, item.id.as_str()).await?)
	}

	/// The agents that can claim it now, each by its own list.
	async fn takers(&self, item: &WorkItem) -> Outcome<Vec<usize>> {
		let query = WorkItemQuery { claimable: Some(true), ..Default::default() };
		let mut found = vec![];
		for n in 0..self.office.agents.len() {
			let theirs = self.office.worker(n).list_work_items(&self.office.workspace.id, &query).await?.items;
			if theirs.iter().any(|one| one.id == item.id) {
				found.push(n);
			}
		}
		Ok(found)
	}

	async fn claim(&self, n: usize, item: &WorkItem) -> Result<Briefing, Error> {
		self.office.worker(n).claim_work_item(&self.office.workspace.id, &item.id, &claim(None), &random()).await
	}

	async fn submit(&self, n: usize, briefing: &Briefing) -> Result<WorkItem, Error> {
		self.office.worker(n).submit_run(&Held::from(briefing), &done(), &random()).await
	}

	async fn assign(&self, caller: &Client, item: &WorkItem, assignee: Option<Assignee>) -> Result<WorkItem, Error> {
		let wanted = Assign { assignee, note: String::new() };
		caller.assign_work_item(&self.office.workspace.id, &item.id, &wanted, &random()).await
	}

	async fn set_failure(&self, item: &WorkItem, policy: OnFailure) -> Result<WorkItem, Error> {
		let change = UpdateWorkItem { on_failure: Some(policy), ..Default::default() };
		self.office
			.person
			.update_work_item(&self.office.workspace.id, &item.id, item.revision, &change, &random())
			.await
	}

	async fn cannot_set_end(&self, item: &WorkItem) -> Outcome {
		let before = self.read(item).await?;
		let asks = self.asks(item).await?;
		assert_eq!(code(self.set_failure(&before, OnFailure::End).await), Some(ErrorCode::InvalidState));
		assert_eq!(self.read(item).await?, before);
		assert_eq!(self.asks(item).await?, asks);
		Ok(())
	}

	async fn return_to_queue(&self, n: usize, run: &Briefing) -> Outcome<WorkItem> {
		if run.work_item.review == ReviewPolicy::None {
			let pause =
				Pause { until: WaitFor::Children { or_failed: false }, continuation: Some("next".into()), usage: None };
			return Ok(self.office.worker(n).pause_run(&Held::from(run), &pause, &random()).await?);
		}
		let result = self.submit(n, run).await?;
		self.review(7, &result, Verdict::RequestChanges).await
	}

	async fn change(&self, department: &Department, wanted: UpdateDepartment) -> Result<Department, Error> {
		let (id, alice) = (&self.office.workspace.id, &self.office.person);
		let now = alice.get_department(id, &department.id).await?.revision;
		alice.update_department(id, &department.id, now, &wanted, &random()).await
	}

	async fn switch(&self, n: usize, enabled: bool) -> Outcome {
		let (id, Agent { id: agent, .. }) = (&self.office.workspace.id, &self.office.agents[n]);
		let now = self.office.person.get_agent(id, agent, &Default::default()).await?.revision;
		self.office.person.update_agent(id, agent, now, &UpdateAgent { enabled }, &random()).await?;
		Ok(())
	}

	/// This agent did the work, and somebody with the role reviews it.
	async fn handed_in(&self, n: usize, department: &Department, role: &str) -> Outcome<WorkItem> {
		let item = self.create(|task| {
			task.assignee = Some(Assignee::Agent(self.office.agents[n].id.clone()));
			task.department_id = Some(department.id.clone());
			task.review = by_role(role);
		});
		let item = item.await?;
		let done = self.submit(n, &self.claim(n, &item).await?).await?;
		assert_eq!(done.status, Status::InReview);
		Ok(done)
	}

	/// This agent answers the newest ask about it.
	async fn review(&self, n: usize, item: &WorkItem, verdict: Verdict) -> Outcome<WorkItem> {
		let ask = self.asks(item).await?.pop().expect("somebody is asked");
		assert_eq!((&ask.to, ask.state), (&agent(&self.office, n), AskState::Open));
		let answer = AnswerAsk { answer: Answer::Review { verdict, feedback: "The door is red".into() }, usage: None };
		self.office.worker(n).answer_ask(&self.office.workspace.id, &ask.id, &answer, &random()).await?;
		self.read(item).await
	}

	/// All asks about it, the oldest first.
	async fn asks(&self, item: &WorkItem) -> Outcome<Vec<Ask>> {
		let query = AskQuery { work_item_id: Some(item.id.clone()), ..Default::default() };
		let mut asks = self.office.person.list_asks(&self.office.workspace.id, &query).await?.items;
		asks.sort_by(|a, b| (a.created_at.0, &a.id).cmp(&(b.created_at.0, &b.id)));
		Ok(asks)
	}

	/// To whom each ask about it went, and how it is now.
	async fn asked(&self, item: &WorkItem) -> Outcome<Vec<(Party, AskState)>> {
		Ok(self.asks(item).await?.into_iter().map(|ask| (ask.to, ask.state)).collect())
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_offers_a_pause_only_to_the_holder_even_for_an_open_department_or_role() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	for (role, holder, other) in [(None, 1, 2), (Some("Tester".into()), 4, 6)] {
		let item = house
			.create(|task| {
				task.assignee = Some(Assignee::Department { id: main.id.clone(), role });
				task.on_failure = Some(OnFailure::End);
			})
			.await?;
		assert!(house.takers(&item).await?.contains(&other));
		let held = Held::from(&house.claim(holder, &item).await?);
		let worker = office.worker(holder);
		let saved = Heartbeat { continuation: Some("next step".into()), ..Default::default() };
		worker.heartbeat_run(&held, &saved).await?;
		let pause = Pause { until: WaitFor::Children { or_failed: false }, continuation: None, usage: None };
		worker.pause_run(&held, &pause, &random()).await?;
		assert_eq!(house.takers(&item).await?, [holder]);
		assert_eq!(code(house.claim(other, &item).await), Some(ErrorCode::NotClaimable));
		let to = Some(Assignee::Agent(office.agents[other].id.clone()));
		assert_eq!(code(house.assign(&office.worker(0), &item, to).await), Some(ErrorCode::InvalidState));
		let back = house.claim(holder, &item).await?;
		assert_eq!(back.continuation, saved.continuation);
		worker.pause_run(&Held::from(&back), &pause, &random()).await?;
		let no = Decline { reason: "Cannot finish".into() };
		let end = worker.decline_work_item(&office.workspace.id, &item.id, &no, &random()).await?;
		assert_eq!(end.status, Status::Failed);
		assert!(house.asks(&item).await?.is_empty());
	}
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_set_during_a_pause_keeps_the_worker_that_paused() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let (id, person) = (&office.workspace.id, &office.person);
	let missing = house.give(main, "Tester").await?;
	let held = Held::from(&house.claim(6, &missing).await?);
	let wait = WaitFor::Children { or_failed: false };
	let pause = Pause { until: wait, continuation: None, usage: None };
	let queued = office.worker(6).pause_run(&held, &pause, &random()).await?;
	house.cannot_set_end(&queued).await?;
	let item = house.give(main, "Tester").await?;
	let held = Held::from(&house.claim(4, &item).await?);
	let until = WaitFor::Authorization { reason: "Grant access".into(), url: None };
	let pause = Pause { until, continuation: Some("next step".into()), usage: None };
	let paused = office.worker(4).pause_run(&held, &pause, &random()).await?;
	house.set_failure(&paused, OnFailure::End).await?;
	let resume = Resume { run_id: None, note: String::new() };
	person.resume_work_item(id, &item.id, &resume, &random()).await?;
	assert_eq!(house.takers(&item).await?, [4]);
	assert_eq!(house.claim(4, &item).await?.continuation, pause.continuation);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_returns_review_changes_only_to_the_submitter() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	for (role, holder, other) in [(None, 1, 2), (Some("Tester".into()), 4, 6)] {
		let item = house
			.create(|task| {
				task.assignee = Some(Assignee::Department { id: main.id.clone(), role });
				task.on_failure = Some(OnFailure::End);
				task.review = ReviewPolicy::Reviewer { reviewer: agent(office, 7) };
			})
			.await?;
		assert!(house.takers(&item).await?.contains(&other));
		let first = house.claim(holder, &item).await?;
		let submit = Submit { continuation: Some("revise".into()), ..done() };
		let result = office.worker(holder).submit_run(&Held::from(&first), &submit, &random()).await?;
		let back = house.review(7, &result, Verdict::RequestChanges).await?;
		assert_eq!(house.takers(&back).await?, [holder]);
		assert_eq!(code(house.claim(other, &back).await), Some(ErrorCode::NotClaimable));
		let named = Some(Assignee::Agent(office.agents[holder].id.clone()));
		assert_eq!(first.work_item.assignee, named);
		assert_eq!(result.assignee, named);
		let again = house.claim(holder, &back).await?;
		assert_eq!(again.continuation, submit.continuation);
		let revised = house.submit(holder, &again).await?;
		assert_eq!(house.review(7, &revised, Verdict::Approve).await?.status, Status::Completed);
	}
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_allows_approval_but_fails_changes_after_the_holder_leaves() -> Outcome {
	let house = House::open().await?;
	let House { office, below, .. } = &house;
	let id = &office.workspace.id;
	for (n, verdict, limit) in
		[(3, Verdict::Approve, None), (4, Verdict::RequestChanges, None), (5, Verdict::RequestChanges, Some(1))]
	{
		let item = house
			.create(|task| {
				task.department_id = Some(below.id.clone());
				task.assignee = Some(Assignee::Agent(office.agents[n].id.clone()));
				task.on_failure = Some(OnFailure::End);
				task.review = ReviewPolicy::Reviewer { reviewer: agent(office, 7) };
				task.limits.max_revisions = limit;
			})
			.await?;
		let result = house.submit(n, &house.claim(n, &item).await?).await?;
		office.runtime.archive_agent(id, &office.runtime_id, &format!("w{n}")).await?;
		assert_eq!(house.read(&item).await?.status, Status::InReview);
		let reviewed = house.review(7, &result, verdict).await?;
		if verdict == Verdict::Approve {
			assert_eq!(reviewed.status, Status::Completed);
		} else {
			assert_eq!(reviewed.status, Status::Failed);
			let history = office.person.list_work_item_history(id, &item.id, &PageQuery::default()).await?;
			assert!(history.items.last().unwrap().note.as_ref().is_some_and(|note| !note.is_empty()));
		}
		assert_eq!(reviewed.result, result.result);
		assert_eq!(house.asked(&item).await?, [(agent(office, 7), AskState::Answered)]);
	}
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_keeps_the_holder_through_a_revision_decision() -> Outcome {
	let house = House::open().await?;
	let House { office, main, below, .. } = &house;
	let (id, person) = (&office.workspace.id, &office.person);
	for (n, choice) in [(1, Choice::Continue), (2, Choice::Accept)] {
		let item = house
			.create(|task| {
				task.assignee = Some(main.id.clone().into());
				task.on_failure = Some(OnFailure::End);
				task.review = ReviewPolicy::Reviewer { reviewer: agent(office, 7) };
				task.limits.max_revisions = Some(1);
			})
			.await?;
		let result = house.submit(n, &house.claim(n, &item).await?).await?;
		let stopped = house.review(7, &result, Verdict::RequestChanges).await?;
		let Some(WaitFor::Decision { ask_id }) = &stopped.waiting_for else { panic!("expected a decision") };
		let other = Some(below.id.clone().into());
		assert_eq!(code(house.assign(person, &item, other.clone()).await), Some(ErrorCode::InvalidState));
		let ask = person.get_ask(id, ask_id).await?;
		assert_eq!(ask.state, AskState::Open);
		let AskBody::Decision { options, .. } = ask.body else { panic!("expected a decision") };
		assert!(!options.contains(&Choice::Reassign));
		let answer = async |choice, assignee| {
			let answer = Answer::Decision { choice, assignee, note: String::new() };
			person.answer_ask(id, ask_id, &AnswerAsk { answer, usage: None }, &random()).await
		};
		assert_eq!(code(answer(Choice::Reassign, other).await), Some(ErrorCode::InvalidRequest));
		assert_eq!(house.read(&item).await?, stopped);
		if choice == Choice::Accept {
			office.runtime.archive_agent(id, &office.runtime_id, "w2").await?;
		}
		answer(choice, None).await?;
		if choice == Choice::Continue {
			assert_eq!(house.takers(&item).await?, [n]);
			house.claim(n, &item).await?;
		} else {
			assert_eq!(house.read(&item).await?.status, Status::Completed);
		}
	}
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_set_after_a_claim_follows_the_latest_holder_through_review() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	for at in [Status::Working, Status::InReview, Status::Queued, Status::Backlog] {
		let item = house
			.create(|task| {
				task.assignee = for_role(main, "Tester");
				task.review = ReviewPolicy::Reviewer { reviewer: agent(office, 7) };
			})
			.await?;
		let first = house.submit(4, &house.claim(4, &item).await?).await?;
		house.review(7, &first, Verdict::RequestChanges).await?;
		let second = house.claim(6, &item).await?;
		if at == Status::Working {
			house.set_failure(&second.work_item, OnFailure::End).await?;
		}
		let result = house.submit(6, &second).await?;
		if at == Status::InReview {
			house.set_failure(&result, OnFailure::End).await?;
		}
		let mut back = house.review(7, &result, Verdict::RequestChanges).await?;
		let id = &office.workspace.id;
		if at == Status::Backlog {
			back = office.person.shelve_work_item(id, &item.id, &random()).await?;
		}
		if matches!(at, Status::Queued | Status::Backlog) {
			back = house.set_failure(&back, OnFailure::End).await?;
		}
		assert_eq!(code(house.set_failure(&back, OnFailure::Ask).await), Some(ErrorCode::InvalidState));
		if at == Status::Backlog {
			office.person.start_work_item(id, &item.id, &random()).await?;
		}
		assert_eq!(house.takers(&item).await?, [6], "{at:?}");
		assert_eq!(code(house.claim(4, &item).await), Some(ErrorCode::NotClaimable));
		let revised = house.submit(6, &house.claim(6, &item).await?).await?;
		house.review(7, &revised, Verdict::Approve).await?;
	}
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_keeps_the_blocker_decision_after_a_pause() -> Outcome {
	blocker_after_claim(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_keeps_the_blocker_decision_after_review() -> Outcome {
	blocker_after_claim(true).await
}

async fn blocker_after_claim(review: bool) -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let (id, person) = (&office.workspace.id, &office.person);
	for early in [false, true] {
		for policy in [Some(BlockerFailed::Cancel), None] {
			let item = house
				.create(|task| {
					task.assignee = Some(main.id.clone().into());
					task.on_failure = Some(OnFailure::End);
					task.blocker_failed = policy;
					if review {
						task.review = ReviewPolicy::Reviewer { reviewer: agent(office, 7) };
					}
				})
				.await?;
			let run = house.claim(1, &item).await?;
			let blocker = office.assign(3).await?;
			person.put_blocker(id, &item.id, &blocker.id).await?;
			let held = Held::from(&house.claim(3, &blocker).await?);
			let fail = async || {
				let failure = Failure { code: "interrupted".into(), message: String::new() };
				office.worker(3).fail_run(&held, &Fail { failure, retryable: false, usage: None }, &random()).await
			};
			if early {
				fail().await?;
			}
			let back = house.return_to_queue(1, &run).await?;
			if !early {
				assert_eq!(back.holds, [Hold::Blocked]);
				fail().await?;
			}
			let stopped = house.read(&item).await?;
			if policy == Some(BlockerFailed::Cancel) {
				assert_eq!(stopped.status, Status::Canceled);
				assert!(house.asks(&item).await?.iter().all(|ask| ask.state != AskState::Open));
				continue;
			}
			assert_eq!(stopped.status, Status::Waiting);
			let Some(WaitFor::Decision { ask_id }) = &stopped.waiting_for else { panic!("expected a decision") };
			let ask = person.get_ask(id, ask_id).await?;
			let mut options = vec![Choice::Continue, Choice::Cancel];
			if review {
				options.push(Choice::Accept);
			}
			assert_eq!(ask.body, AskBody::Decision { reason: StopReason::BlockerFailed, options, detail: None });
			let answer = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
			person.answer_ask(id, ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
			assert!(house.read(&item).await?.blocked_by.is_empty());
			assert_eq!(house.takers(&item).await?, [1]);
			let again = house.claim(1, &item).await?;
			if !review {
				assert_eq!(again.continuation.as_deref(), Some("next"));
			}
			house.submit(1, &again).await?;
		}
	}
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_when_a_blocker_decision_loses_its_holder() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let (id, person) = (&office.workspace.id, &office.person);
	for (n, submitted) in [(1, true), (2, false)] {
		let item = house
			.create(|task| {
				task.assignee = Some(main.id.clone().into());
				task.on_failure = Some(OnFailure::End);
				if submitted {
					task.review = ReviewPolicy::Reviewer { reviewer: agent(office, 7) };
				}
			})
			.await?;
		let run = house.claim(n, &item).await?;
		let blocker = office.assign(3).await?;
		person.put_blocker(id, &item.id, &blocker.id).await?;
		let held = Held::from(&house.claim(3, &blocker).await?);
		let failure = Failure { code: "interrupted".into(), message: String::new() };
		office.worker(3).fail_run(&held, &Fail { failure, retryable: false, usage: None }, &random()).await?;
		let stopped = house.return_to_queue(n, &run).await?;
		assert_eq!(stopped.result.is_some(), submitted);
		let Some(WaitFor::Decision { ask_id }) = &stopped.waiting_for else { panic!("expected a decision") };
		let ask = person.get_ask(id, ask_id).await?;
		assert!(matches!(ask.body, AskBody::Decision { reason: StopReason::BlockerFailed, .. }));
		office.runtime.archive_agent(id, &office.runtime_id, &format!("w{n}")).await?;
		if submitted {
			let answer = Answer::Decision { choice: Choice::Accept, assignee: None, note: String::new() };
			person.answer_ask(id, ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
			assert_eq!(house.read(&item).await?.status, Status::Completed);
		} else {
			let closed = house.read(&item).await?;
			assert_eq!(closed.status, Status::Failed);
			assert!(closed.waiting_for.is_none());
			assert_eq!(person.get_ask(id, ask_id).await?.state, AskState::Canceled);
			let query = EventQuery { work_item_id: Some(item.id), ..Default::default() };
			let events = person.list_events(id, &query).await?;
			let canceled =
				events.items.iter().filter(|e| matches!(&e.body, EventBody::AskCanceled(a) if a.id == *ask_id));
			assert_eq!(canceled.count(), 1);
		}
	}
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_when_a_direct_holder_becomes_a_viewer() -> Outcome {
	let house = House::open().await?;
	let (id, person) = (&house.office.workspace.id, &house.office.person);
	let set = async |role| person.put_member(id, "holder", &PutMember::new("Holder", role)).await;
	let member = set(Role::Member).await?;
	let holder = client(&house.guild.url, "dev-person-holder");
	let item = house
		.create(|task| {
			task.assignee = Some(Assignee::Member(member.id));
			task.on_failure = Some(OnFailure::End);
		})
		.await?;
	let run = holder.claim_work_item(id, &item.id, &claim(None), &random()).await?;
	let pause = Pause { until: WaitFor::Children { or_failed: false }, continuation: Some("next".into()), usage: None };
	assert_eq!(holder.pause_run(&Held::from(&run), &pause, &random()).await?.status, Status::Queued);
	set(Role::Viewer).await?;
	assert_eq!(house.read(&item).await?.status, Status::Failed);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_refuses_a_new_assignment_even_if_the_holder_could_take_it() -> Outcome {
	let house = House::open().await?;
	let House { office, main, below, .. } = &house;
	for review in [false, true] {
		let item = house
			.create(|task| {
				task.assignee = if review {
					Some(Assignee::Agent(office.agents[1].id.clone()))
				} else {
					Some(main.id.clone().into())
				};
				if review {
					task.review = ReviewPolicy::Reviewer { reviewer: agent(office, 7) };
				}
			})
			.await?;
		house.return_to_queue(1, &house.claim(1, &item).await?).await?;
		for to in [for_role(main, "Tester"), for_role(below, "Tester"), Some(main.id.clone().into())] {
			let assigned = house.assign(&office.person, &item, to).await?;
			assert_eq!(assigned.status, Status::Queued);
			let before = house.takers(&item).await?;
			assert!(!before.is_empty());
			house.cannot_set_end(&item).await?;
			assert_eq!(house.takers(&item).await?, before);
		}
		let next = house.claim(2, &item).await?;
		let changed = house.set_failure(&next.work_item, OnFailure::End).await?;
		assert_eq!(changed.assignee, Some(Assignee::Agent(office.agents[2].id.clone())));
		house.submit(2, &next).await?;
	}
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_needs_a_known_assignment_for_an_older_claim() -> Outcome {
	let house = House::open().await?;
	let House { guild, office, main, .. } = &house;
	let item = house.give(main, "Tester").await?;
	house.return_to_queue(4, &house.claim(4, &item).await?).await?;
	let key = format!("{}/{}", office.workspace.id, item.id);
	guild.edit("work_items", &key, |doc| drop(doc.as_object_mut().unwrap().remove("claimed_as"))).await?;
	house.cannot_set_end(&item).await?;
	assert_eq!(house.takers(&item).await?, [4, 6]);
	let next = house.claim(6, &item).await?;
	house.set_failure(&next.work_item, OnFailure::End).await?;
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_requires_membership_in_the_claimed_role() -> Outcome {
	let house = House::open().await?;
	let House { office, main, below, .. } = &house;
	let item = house.give(main, "Tester").await?;
	house.return_to_queue(4, &house.claim(4, &item).await?).await?;
	let roles = Some(vec![role("Tester", vec![])]);
	house.change(below, UpdateDepartment { roles, ..Default::default() }).await?;
	assert_eq!(house.takers(&item).await?, [6]);
	house.cannot_set_end(&item).await?;
	house.claim(6, &item).await?;

	let shared = house.create(|task| task.assignee = Some(main.id.clone().into())).await?;
	house.return_to_queue(1, &house.claim(1, &shared).await?).await?;
	let members = Some(vec![agent(office, 0), agent(office, 2)]);
	house.change(main, UpdateDepartment { members, ..Default::default() }).await?;
	assert_eq!(house.takers(&shared).await?, [0, 2]);
	house.cannot_set_end(&shared).await?;
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_withdraws_a_queued_offer_when_the_role_is_removed_below() -> Outcome {
	let house = House::open().await?;
	let House { main, below, .. } = &house;
	let item = house
		.create(|task| {
			task.assignee = for_role(main, "Tester");
			task.on_failure = Some(OnFailure::End);
		})
		.await?;
	house.return_to_queue(4, &house.claim(4, &item).await?).await?;
	assert_eq!(house.takers(&item).await?, [4]);
	let roles = Some(vec![role("Tester", vec![])]);
	house.change(below, UpdateDepartment { roles, ..Default::default() }).await?;
	assert_eq!(house.read(&item).await?.status, Status::Failed);
	assert!(house.takers(&item).await?.is_empty());
	assert_eq!(code(house.claim(4, &item).await), Some(ErrorCode::NotClaimable));
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_rechecks_the_claimed_role_after_resuming_and_before_a_revision() -> Outcome {
	let house = House::open().await?;
	let House { office, main, below, .. } = &house;
	let item = house.give(main, "Tester").await?;
	let held = Held::from(&house.claim(4, &item).await?);
	let until = WaitFor::Authorization { reason: "Grant access".into(), url: None };
	let pause = Pause { until, continuation: Some("next".into()), usage: None };
	let paused = office.worker(4).pause_run(&held, &pause, &random()).await?;
	house.set_failure(&paused, OnFailure::End).await?;
	let review = house
		.create(|task| {
			task.assignee = for_role(main, "Tester");
			task.on_failure = Some(OnFailure::End);
			task.review = ReviewPolicy::Reviewer { reviewer: agent(office, 7) };
			task.limits.max_revisions = Some(1);
		})
		.await?;
	let result = house.submit(4, &house.claim(4, &review).await?).await?;
	let roles = Some(vec![role("Tester", vec![])]);
	house.change(below, UpdateDepartment { roles, ..Default::default() }).await?;
	let resume = Resume { run_id: None, note: String::new() };
	let back = office.person.resume_work_item(&office.workspace.id, &item.id, &resume, &random()).await?;
	assert_eq!(back.status, Status::Failed);
	assert!(house.takers(&item).await?.is_empty());
	let changed = house.review(7, &result, Verdict::RequestChanges).await?;
	assert_eq!(changed.status, Status::Failed);
	assert_eq!(house.asked(&review).await?, [(agent(office, 7), AskState::Answered)]);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_refuses_a_holder_who_now_has_the_work_to_check() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let original = office.assign(3).await?;
	let make = async |policy| {
		house
			.create(|task| {
				task.assignee = Some(main.id.clone().into());
				task.checks_id = Some(original.id.clone());
				task.on_failure = policy;
				task.review = ReviewPolicy::Reviewer { reviewer: agent(office, 7) };
				task.limits.max_revisions = Some(1);
			})
			.await
	};
	let check = make(None).await?;
	let result = house.submit(1, &house.claim(1, &check).await?).await?;
	let queued = house
		.create(|task| {
			task.assignee = Some(main.id.clone().into());
			task.checks_id = Some(original.id.clone());
		})
		.await?;
	house.return_to_queue(1, &house.claim(1, &queued).await?).await?;
	let pinned = make(Some(OnFailure::End)).await?;
	let submitted = house.submit(1, &house.claim(1, &pinned).await?).await?;
	let to = Some(Assignee::Agent(office.agents[1].id.clone()));
	house.assign(&office.person, &original, to).await?;
	let back = house.review(7, &submitted, Verdict::RequestChanges).await?;
	assert_eq!(back.status, Status::Failed);
	assert_eq!(house.asked(&pinned).await?, [(agent(office, 7), AskState::Answered)]);
	house.cannot_set_end(&result).await?;
	house.cannot_set_end(&queued).await?;
	assert_eq!(house.takers(&queued).await?, [0, 2]);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_cannot_turn_a_release_or_retry_into_a_continuation() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let worker = office.worker(1);
	for retry in [false, true] {
		let item = house.create(|task| task.assignee = Some(main.id.clone().into())).await?;
		let held = Held::from(&house.claim(1, &item).await?);
		let queued = if retry {
			let failure = Failure { code: "interrupted".into(), message: String::new() };
			worker.fail_run(&held, &Fail { failure, retryable: true, usage: None }, &random()).await?
		} else {
			let release =
				Release { reason: String::new(), counts: false, continuation: Some("saved".into()), usage: None };
			worker.release_run(&held, &release, &random()).await?
		};
		assert_eq!(queued.status, Status::Queued);
		house.cannot_set_end(&queued).await?;
	}
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_never_strands_a_routing_ask() -> Outcome {
	let house = House::open().await?;
	let House { office, below, .. } = &house;
	let id = &office.workspace.id;
	for (stage, n) in [("unclaimed", 3), ("archived", 4), ("declined", 5)] {
		let item = house
			.create(|task| {
				task.department_id = Some(below.id.clone());
				task.assignee = if stage == "unclaimed" {
					Some(below.id.clone().into())
				} else {
					Some(Assignee::Agent(office.agents[n].id.clone()))
				};
			})
			.await?;
		if stage == "unclaimed" {
			let end = house.set_failure(&item, OnFailure::End).await?;
			let ask = house.set_failure(&end, OnFailure::Ask).await?;
			house.set_failure(&ask, OnFailure::End).await?;
		} else {
			let held = Held::from(&house.claim(n, &item).await?);
			if stage == "archived" {
				office.runtime.archive_agent(id, &office.runtime_id, &format!("w{n}")).await?;
			} else {
				let until = WaitFor::Children { or_failed: false };
				let pause = Pause { until, continuation: Some("saved".into()), usage: None };
				let worker = office.worker(n);
				worker.pause_run(&held, &pause, &random()).await?;
				let no = Decline { reason: "Cannot finish".into() };
				worker.decline_work_item(id, &item.id, &no, &random()).await?;
			}
			let routed = house.read(&item).await?;
			assert_eq!(routed.holds, [Hold::Unrouted]);
			house.cannot_set_end(&routed).await?;
		}
		let ask = house.asks(&item).await?.pop().unwrap();
		assert!(matches!(ask.body, AskBody::Routing { .. }));
		let answer = Answer::Routing { assignee: Assignee::Agent(office.agents[1].id.clone()), note: String::new() };
		office.worker(2).answer_ask(id, &ask.id, &AnswerAsk { answer, usage: None }, &random()).await?;
		house.submit(1, &house.claim(1, &item).await?).await?;
	}
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_cannot_change_an_open_decision_after_a_pause() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let item = house
		.create(|task| {
			task.assignee = Some(main.id.clone().into());
			task.limits.max_returns = Some(1);
		})
		.await?;
	let held = Held::from(&house.claim(1, &item).await?);
	let pause =
		Pause { until: WaitFor::Children { or_failed: false }, continuation: Some("saved".into()), usage: None };
	let stopped = office.worker(1).pause_run(&held, &pause, &random()).await?;
	assert!(matches!(&stopped.waiting_for, Some(WaitFor::Decision { .. })));
	house.cannot_set_end(&stopped).await?;
	let to = Some(Assignee::Agent(office.agents[2].id.clone()));
	let assigned = house.assign(&office.person, &stopped, to).await?;
	assert_eq!(assigned.on_failure, OnFailure::Ask);
	house.cannot_set_end(&assigned).await?;
	house.claim(2, &assigned).await?;
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_keeps_the_member_who_submitted_for_a_department() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let (id, person) = (&office.workspace.id, &office.person);
	let member = person.get_me().await?.memberships[0].member_id.clone();
	let mut members = main.members.clone();
	members.push(Party::Member(member.clone()));
	house.change(main, UpdateDepartment { members: Some(members), ..Default::default() }).await?;
	let item = house
		.create(|task| {
			task.assignee = Some(main.id.clone().into());
			task.review = ReviewPolicy::Reviewer { reviewer: agent(office, 7) };
		})
		.await?;
	let run = person.claim_work_item(id, &item.id, &claim(None), &random()).await?;
	let result = person.submit_run(&Held::from(&run), &done(), &random()).await?;
	let changed = house.set_failure(&result, OnFailure::End).await?;
	assert_eq!(changed.assignee, Some(Assignee::Member(member)));
	let back = house.review(7, &result, Verdict::RequestChanges).await?;
	assert!(house.takers(&back).await?.is_empty());
	person.claim_work_item(id, &item.id, &claim(None), &random()).await?;
	house.guild.clean().await
}

/// An earlier client replaces the template after reading only the department id.
#[tokio::test(flavor = "multi_thread")]
async fn editing_a_trigger_keeps_the_role_of_the_same_department() -> Outcome {
	use guild_client::contract::trigger::*;
	use serde_json::json;

	let house = House::open().await?;
	let House { office, main, below, .. } = &house;
	let (alice, id) = (&office.person, &office.workspace.id);
	let assignee = for_role(main, "Builder");
	let template = serde_json::from_value(json!({"title": "Build", "goal": "A result", "assignee": assignee}))?;
	let wanted = CreateTrigger { name: "Build".into(), source: TriggerSource::Webhook, template };
	let made = alice.create_trigger(id, &wanted, &random()).await?.trigger;
	let edit = async |trigger: &Trigger, target| {
		let mut template = trigger.template.clone();
		template.title = "New title".into();
		template.assignee = target;
		let body = UpdateTrigger { template: Some(template), ..Default::default() };
		alice.update_trigger(id, &trigger.id, trigger.revision, &body, &random()).await
	};
	let edited = edit(&made, Some(main.id.clone().into())).await?;
	assert_eq!(edited.template.assignee, assignee);
	assert_eq!(edited.template.title, "New title");

	// Null clears a role. A different department never inherits it.
	let mut body = json!({"template": edited.template});
	body["template"]["assignee"]["role"] = json!(null);
	let cleared: Trigger = house.patch(&format!("triggers/{}", edited.id), edited.revision, body).await?;
	assert_eq!(cleared.template.assignee, Some(main.id.clone().into()));
	let again = edit(&cleared, assignee).await?;
	let other = edit(&again, Some(below.id.clone().into())).await?;
	assert_eq!(other.template.assignee, Some(below.id.clone().into()));
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_role_points_to_the_directory() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let name = "Round table reader";
	let roles = Some(vec![role(name, vec![agent(office, 1)])]);
	house.change(main, UpdateDepartment { roles, ..Default::default() }).await?;
	let team = office.person.get_team(&office.workspace.id, &AgentQuery::default()).await?;
	let shown = team.departments.iter().find(|one| one.id == main.id).unwrap();
	assert_eq!(shown.roles[0].name, name);
	let check = |result: Result<WorkItem, Error>, field: &str| {
		let Err(Error::Refused(refusal)) = result else { panic!("expected an unknown role") };
		assert!(!serde_json::to_string(&refusal.problem).unwrap().contains(name));
		let [problem]: [_; 1] = refusal.problem.errors.try_into().expect("one field");
		assert_eq!(problem.field, field);
		assert!(problem.message.contains("directory"));
	};
	check(house.give(main, "Reader").await, "/assignee/role");
	let unknown = house.create(|task| {
		task.department_id = Some(main.id.clone());
		task.review = by_role("Reader");
	});
	check(unknown.await, "/review/role");
	assert_eq!(house.guild.logged(name), 0);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_has_the_role_gets_the_work_also_far_below() -> Outcome {
	let house = House::open().await?;
	let House { office, main, below, lowest, .. } = &house;

	let item = house.give(main, "tester").await?;
	assert_eq!((&item.assignee, &item.department_id), (&for_role(main, "tester"), &Some(main.id.clone())));
	assert_eq!((item.status, item.holds.as_slice()), (Status::Queued, [].as_slice()));
	assert_eq!(house.takers(&item).await?, [4, 6]);
	for n in [0, 1, 2, 3, 5, 7] {
		assert!(matches!(code(house.claim(n, &item).await), Some(ErrorCode::NotClaimable | ErrorCode::NotFound)));
	}
	let briefing = house.claim(6, &item).await?;
	assert_eq!(briefing.work_item.assignee, for_role(main, "tester"));
	assert_eq!(briefing.department.as_ref().map(|department| &department.id), Some(&main.id));
	assert_eq!(house.submit(6, &briefing).await?.status, Status::Completed);
	assert!(house.asks(&item).await?.is_empty());

	// A department looks below and never above, and without a role only at itself.
	assert_eq!(house.takers(&house.give(below, "Tester").await?).await?, [4, 6]);
	assert_eq!(house.takers(&house.give(lowest, "Tester").await?).await?, [6]);
	let whole = house.create(|task| task.assignee = Some(main.id.clone().into())).await?;
	assert_eq!(house.takers(&whole).await?, [0, 1, 2]);

	let refused = |outcome| {
		let [(pointer, detail)]: [_; 1] = wrong(outcome).try_into().expect("one field is wrong");
		assert_eq!(pointer, "/assignee/role");
		detail
	};
	assert!(refused(house.give(main, "Writer").await).contains("directory"));
	assert!(refused(house.give(lowest, "Builder").await).contains("directory"));
	refused(house.assign(&office.person, &whole, for_role(main, "Writer")).await);
	let moved = house.assign(&office.person, &whole, for_role(main, "Builder")).await?;
	assert_eq!((moved.assignee, house.takers(&whole).await?), (for_role(main, "Builder"), vec![3]));

	// An archived department is not below any more.
	house.change(lowest, UpdateDepartment { state: Some(Lifecycle::Archived), ..Default::default() }).await?;
	assert_eq!(house.takers(&house.give(main, "Tester").await?).await?, [4]);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_leader_is_asked_at_once_and_only_while_nobody_can_take_it() -> Outcome {
	let house = House::open().await?;
	let House { office, main, below, lowest, .. } = &house;
	let open = |n| (agent(office, n), AskState::Open);
	let over = |n| (agent(office, n), AskState::Canceled);

	// Whoever is only busy is waited for, and nobody is asked, whatever the routing is.
	let first = house.give(below, "Builder").await?;
	let run = house.claim(3, &first).await?;
	let second = house.give(below, "Builder").await?;
	assert_eq!((second.holds.as_slice(), house.asked(&second).await?), ([Hold::Capacity].as_slice(), vec![]));
	house.submit(3, &run).await?;
	assert_eq!(house.takers(&second).await?, [3]);

	// Nobody has it, so the leader of the department that got the work is asked, although its routing is `open`.
	house.switch(4, false).await?;
	house.switch(6, false).await?;
	let test = house.give(main, "Tester").await?;
	assert_eq!((test.holds.as_slice(), &test.assignee), ([Hold::Unrouted].as_slice(), &for_role(main, "Tester")));
	assert_eq!(house.asked(&test).await?, [open(0)]);

	// Two levels below, somebody has it again. Then the work goes there and nobody needs to choose.
	house.switch(6, true).await?;
	assert_eq!((house.asked(&test).await?, house.takers(&test).await?), (vec![over(0)], vec![6]));
	assert_eq!(house.read(&test).await?.holds, []);

	// The same when the department below loses them, and when another one is made.
	house.change(lowest, UpdateDepartment { roles: Some(vec![]), ..Default::default() }).await?;
	assert_eq!((house.asked(&test).await?, house.takers(&test).await?), (vec![over(0), open(0)], vec![]));
	department(office, "Quality", &[1, 7], Routing::Leader, vec![role("Tester", vec![agent(office, 7)])]).await?;
	assert_eq!((house.asked(&test).await?, house.takers(&test).await?), (vec![over(0), over(0)], vec![7]));

	// Now its leader is no member of the main department any more, so it is not below it.
	let members = Some(vec![agent(office, 0), agent(office, 2)]);
	house.change(main, UpdateDepartment { members, ..Default::default() }).await?;
	assert_eq!((house.asked(&test).await?.last(), house.takers(&test).await?), (Some(&open(0)), vec![]));

	// The leader can name anybody, also without the role.
	let ask = house.asks(&test).await?.pop().unwrap();
	let answer = Answer::Routing { assignee: Assignee::Agent(office.agents[5].id.clone()), note: String::new() };
	let answer = AnswerAsk { answer, usage: None };
	office.worker(0).answer_ask(&office.workspace.id, &ask.id, &answer, &random()).await?;
	house.claim(5, &test).await?;
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_for_a_role_that_nobody_takes_goes_to_the_leader_and_keeps_the_role() -> Outcome {
	let house = House::open().await?;
	let item = house.give(&house.main, "Tester").await?;
	assert!(item.unclaimed_until.is_some());
	let (id, alice) = (&house.office.workspace.id, &house.office.person);
	let key = format!("{id}/{}", item.id);
	house.guild.edit("work_items", &key, |doc| doc["offered_since_ms"] = 1.into()).await?;
	let urgent = UpdateWorkItem { priority: Some(Priority::Urgent), ..Default::default() };
	alice.update_work_item(id, &item.id, item.revision, &urgent, &random()).await?;
	let ask = house.asks(&item).await?.pop().expect("the leader is asked");
	assert_eq!(ask.to, agent(&house.office, 0));
	assert_eq!(ask.body, AskBody::Routing { declined_reason: None, unclaimed: true });
	let item = house.read(&item).await?;
	assert_eq!((&item.assignee, item.returns), (&for_role(&house.main, "Tester"), 1));

	// It is the leader's now, also if somebody new has the role.
	let roles = Some(vec![role("Tester", vec![agent(&house.office, 1)])]);
	house.change(&house.main, UpdateDepartment { roles, ..Default::default() }).await?;
	assert_eq!((house.takers(&item).await?, house.asks(&item).await?.len()), (vec![], 1));
	// Giving it to the role again puts it on offer again.
	house.assign(alice, &item, for_role(&house.main, "Tester")).await?;
	assert_eq!(house.takers(&item).await?, [1, 4, 6]);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_roles_of_one_department_can_build_and_check() -> Outcome {
	let house = House::open().await?;
	let House { main, office, .. } = &house;
	let build = house.give(main, "Builder").await?;
	let check = house
		.create(|task| {
			task.assignee = for_role(main, "Tester");
			task.checks_id = Some(build.id.clone());
			task.blocked_by = vec![build.id.clone()];
		})
		.await?;
	assert_eq!(check.holds, [Hold::Blocked]);
	house.submit(3, &house.claim(3, &build).await?).await?;
	assert_eq!(house.takers(&check).await?, [4, 6]);

	// The department can also get the original after the check is on offer.
	let original = house.create(|task| task.assignee = None).await?;
	let later = house
		.create(|task| {
			task.assignee = for_role(main, "Tester");
			task.checks_id = Some(original.id.clone());
		})
		.await?;
	house.assign(&office.person, &original, for_role(main, "Builder")).await?;
	let run = house.claim(4, &later).await?;
	assert_eq!(run.work_item.assignee, for_role(main, "Tester"));
	assert!(house.asks(&later).await?.is_empty());
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_queue_of_checks_is_rebuilt_and_runs_in_batches() -> Outcome {
	use mongodb::bson::{Document, doc};
	let house = House::open().await?;
	let House { office, main, guild, .. } = &house;
	let original = house.create(|task| task.assignee = None).await?;
	let make = || {
		house.create(|task| {
			task.assignee = for_role(main, "Tester");
			task.checks_id = Some(original.id.clone());
		})
	};
	let checks = few_at_a_time((0..105).map(|_| make())).await?;
	let items = guild.data().await?.collection::<Document>("work_items");
	let old = doc! { "_id": format!("{}/{}", office.workspace.id, checks[0].id) };
	items.update_one(old, doc! { "$set": { "i.v": 4_i64 }, "$unset": { "i.queued_for": "" } }).await?;
	let queued = doc! { "i.queued_for": original.id.as_str() };
	until("every check is in the queue again", 30, async || {
		Ok((items.count_documents(queued.clone()).await? == 105).then_some(()))
	})
	.await?;
	let worker = &office.agents[6].id;
	house.assign(&office.person, &original, Some(Assignee::Agent(worker.clone()))).await?;
	let count = async |n: usize| {
		let mut find = queued.clone();
		find.insert("i.candidate", office.agents[n].id.as_str());
		items.count_documents(find).await
	};
	until("all batches have settled", 30, async || Ok((count(6).await? == 0).then_some(()))).await?;
	assert_eq!(count(4).await?, 105);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn changing_the_original_or_a_part_refreshes_its_checks_before_any_claim() -> Outcome {
	let house = House::open().await?;
	let House { office, lowest, .. } = &house;
	let named = |n: usize| Some(Assignee::Agent(office.agents[n].id.clone()));
	let original = house.create(|task| task.assignee = named(6)).await?;
	let check = house
		.create(|task| {
			task.assignee = for_role(lowest, "Tester");
			task.checks_id = Some(original.id.clone());
		})
		.await?;
	let led = async |state| {
		let last = house.asks(&check).await?.pop().expect("a routing ask");
		assert_eq!((last.to, last.state), (agent(office, 5), state));
		Outcome::Ok(())
	};
	led(AskState::Open).await?;
	house.assign(&office.person, &original, named(7)).await?;
	assert_eq!(house.takers(&check).await?, [6]);
	led(AskState::Canceled).await?;
	let held = Held::from(&house.claim(7, &original).await?);
	let part = CreateWorkItem { parent_id: Some(original.id.clone()), ..office.task(6) };
	let worker = office.worker(7).during(&held);
	let part = worker.create_work_item(&office.workspace.id, &part, &random()).await?;
	assert!(house.takers(&check).await?.is_empty());
	led(AskState::Open).await?;
	house.assign(&office.person, &part, named(1)).await?;
	assert_eq!(house.takers(&check).await?, [6]);
	led(AskState::Canceled).await?;
	house.assign(&office.person, &part, named(6)).await?;
	assert!(house.takers(&check).await?.is_empty());
	led(AskState::Open).await?;
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_reserves_nobody_for_later_work() -> Outcome {
	let house = House::with_capacity(2).await?;
	let House { main, lowest, .. } = &house;
	let pair = async |wait| {
		let original = house.give(lowest, "Tester").await?;
		let check = house
			.create(|task| {
				task.assignee = for_role(main, "Tester");
				task.checks_id = Some(original.id.clone());
				if wait {
					task.blocked_by = vec![original.id.clone()];
				}
			})
			.await?;
		Outcome::Ok((original, check))
	};
	let (original, check) = pair(false).await?;
	assert!(check.holds.is_empty());
	let first = house.claim(6, &check).await?;
	let next = house.claim(6, &original).await?;
	assert_eq!(first.run.holder, next.run.holder);
	house.submit(6, &first).await?;
	house.submit(6, &next).await?;

	let (original, check) = pair(false).await?;
	let build = house.claim(6, &original).await?;
	assert_eq!(code(house.claim(6, &check).await), Some(ErrorCode::NotClaimable));
	house.submit(6, &build).await?;

	let (original, check) = pair(false).await?;
	let (build, checking) = tokio::join!(house.claim(6, &original), house.claim(6, &check));
	let build = build?;
	match checking {
		Ok(held) => {
			assert_eq!(held.run.holder, build.run.holder);
			house.submit(6, &held).await?;
		}
		Err(error) => assert_eq!(error.code(), Some(ErrorCode::NotClaimable)),
	}
	house.submit(6, &build).await?;

	let (original, check) = pair(true).await?;
	assert_eq!(check.holds, [Hold::Blocked]);
	assert!(house.takers(&check).await?.is_empty());
	house.submit(6, &house.claim(6, &original).await?).await?;
	assert_eq!(house.takers(&check).await?, [4]);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_departments_can_lead_each_other_and_reach_a_third_twice() -> Outcome {
	let house = House::open().await?;
	let House { office, main, below, .. } = &house;
	let (id, alice) = (&office.workspace.id, &office.person);
	alice.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let bob = client(&house.guild.url, "dev-person-bob");
	let is = |n| agent(office, n);
	// Everyone except agent 7 works for Bob too.
	for agent in &office.agents[..7] {
		let wanted = serde_json::json!({
			"name": agent.name, "owner": {"type": "person", "id": "alice"}, "access": "workspace"
		});
		office.runtime.put_agent(id, &office.runtime_id, &agent.external_id, &serde_json::from_value(wanted)?).await?;
	}
	let mut top = main.members.clone();
	top.extend([is(5), is(7)]);
	let roles = Some(vec![role("Tester", vec![is(1), is(7)])]);
	house.change(main, UpdateDepartment { members: Some(top), roles, ..Default::default() }).await?;
	let mut members = below.members.clone();
	members.push(is(0));
	house
		.change(
			below,
			UpdateDepartment {
				members: Some(members),
				routing: Some(Routing::Open),
				max_concurrent_runs: Some(1),
				..Default::default()
			},
		)
		.await?;
	let give =
		async |assignee| bob.create_work_item(id, &CreateWorkItem { assignee, ..office.task(0) }, &random()).await;
	let item = give(for_role(below, "Tester")).await?;
	assert_eq!(house.takers(&item).await?, [1, 4, 6]);
	let other = give(for_role(main, "Tester")).await?;
	assert_eq!(house.takers(&other).await?, [1, 4, 6]);
	let events = alice.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	for one in [&item, &other] {
		let offers: Vec<_> = events
			.iter()
			.filter_map(|event| match &event.body {
				EventBody::WorkItemOffered(offer) if offer.work_item.id == one.id => Some(offer),
				_ => None,
			})
			.collect();
		assert_eq!(offers.len(), 1);
		assert_eq!(offers[0].candidates.len(), 3);
		assert!(house.asks(one).await?.is_empty());
	}
	let plain = give(Some(below.id.clone().into())).await?;
	assert_eq!(house.takers(&plain).await?, [0, 2, 3, 4, 5]);
	house.change(below, UpdateDepartment { members: Some(below.members.clone()), ..Default::default() }).await?;
	assert_eq!(house.takers(&item).await?, [4, 6]);
	assert_eq!(code(house.claim(1, &item).await), Some(ErrorCode::NotClaimable));
	office.worker(1).get_work_item(id, item.id.as_str()).await?;
	assert_eq!(code(office.worker(7).get_work_item(id, item.id.as_str()).await), Some(ErrorCode::NotFound));
	let run = house.claim(6, &item).await?;
	assert_eq!(house.read(&plain).await?.holds, [Hold::Capacity]);
	house.submit(6, &run).await?;
	assert!(house.read(&plain).await?.holds.is_empty());
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_checks_what_they_worked_on() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let (id, alice) = (&office.workspace.id, &office.person);
	let is = |n: usize| Some(Assignee::Agent(office.agents[n].id.clone()));

	// Agent 6 does a part of the work of agent 1.
	let whole = house.create(|task| task.assignee = is(1)).await?;
	let run = house.claim(1, &whole).await?;
	let part = CreateWorkItem { parent_id: Some(whole.id.clone()), ..office.task(6) };
	let part = office.worker(1).during(&Held::from(&run)).create_work_item(id, &part, &random()).await?;
	house.submit(6, &house.claim(6, &part).await?).await?;
	house.submit(1, &run).await?;

	let check = |assignee| {
		let checks_id = Some(whole.id.clone());
		house.create(move |task| (task.assignee, task.checks_id) = (assignee, checks_id))
	};
	let test = check(for_role(main, "Tester")).await?;
	assert_eq!((&test.checks_id, house.takers(&test).await?), (&Some(whole.id.clone()), vec![4]));
	assert!(code(house.claim(6, &test).await).is_some());
	for n in [1, 6] {
		assert_eq!(code(check(is(n)).await), Some(ErrorCode::NotIndependent));
		assert_eq!(code(house.assign(alice, &test, is(n)).await), Some(ErrorCode::NotIndependent));
		let start = AgentQuery { may_start_for: Some(StartFor::WorkItem(test.id.clone())), ..Default::default() };
		let start = alice.get_agent(id, &office.agents[n].id, &start).await?.may_start.unwrap();
		assert_eq!((start.allowed, start.obstacles), (false, vec![StartObstacle::WorkedOnIt]));
	}
	assert_eq!(check(is(3)).await?.status, Status::Queued);

	// Whoever gets a part of it later cannot check it either, although it was on offer to them before.
	let later = house.create(|task| task.assignee = None).await?;
	let checks = |assignee| {
		let checks_id = Some(later.id.clone());
		house.create(move |task| (task.assignee, task.checks_id) = (assignee, checks_id))
	};
	let (open, named) = (checks(for_role(main, "Tester")).await?, checks(is(6)).await?);
	assert_eq!(house.takers(&open).await?, [4, 6]);
	house.assign(alice, &later, is(6)).await?;
	assert_eq!(house.takers(&open).await?, [4]);
	assert_eq!(code(house.claim(6, &open).await), Some(ErrorCode::NotClaimable));
	assert_eq!(house.takers(&open).await?, [4]);
	assert_eq!(code(house.claim(6, &named).await), Some(ErrorCode::NotClaimable));
	// Nobody chooses for work in no department here, so a person does.
	let named = house.read(&named).await?;
	assert!(matches!(named.waiting_for, Some(WaitFor::Decision { .. })), "{named:?}");

	// What is above it cannot be what it checks, and neither can what the caller does not see.
	let within = |checks: &WorkItem| CreateWorkItem {
		parent_id: Some(later.id.clone()),
		checks_id: Some(checks.id.clone()),
		..office.task(3)
	};
	let refused = wrong(alice.create_work_item(id, &within(&later), &random()).await);
	assert_eq!(refused[0].0, "/checks_id");
	let run = Held::from(&house.claim(6, &later).await?);
	let refused = office.worker(6).during(&run).create_work_item(id, &within(&test), &random()).await;
	assert_eq!(wrong(refused)[0].0, "/checks_id");
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_department_role_does_not_let_a_viewer_take_work_or_repeat_a_claim() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let (id, alice) = (&office.workspace.id, &office.person);
	let bob = client(&house.guild.url, "dev-person-bob");
	let set = async |role| alice.put_member(id, "bob", &PutMember::new("Bob", role)).await;
	let person = Party::Member(set(Role::Member).await?.id);
	let mut members = main.members.clone();
	members.push(person.clone());
	let roles = Some(vec![role("Writer", vec![person, agent(office, 1)])]);
	house.change(main, UpdateDepartment { members: Some(members), roles, ..Default::default() }).await?;
	let first = house.give(main, "Writer").await?;
	let key = random();
	let take = async || bob.claim_work_item(id, &first.id, &claim(None), &key).await;
	let run = Held::from(&take().await?);
	let next = house.give(main, "Writer").await?;
	let offered = async || {
		let query = WorkItemQuery { claimable: Some(true), ..Default::default() };
		Outcome::Ok(bob.list_work_items(id, &query).await?.items.iter().any(|i| i.id == next.id))
	};
	assert!(offered().await?);
	set(Role::Viewer).await?;
	assert!(!offered().await?);
	assert_eq!(code(take().await), Some(ErrorCode::Forbidden));
	let fresh = bob.claim_work_item(id, &next.id, &claim(None), &random()).await;
	assert_eq!(code(fresh), Some(ErrorCode::Forbidden));
	bob.heartbeat_run(&run, &Heartbeat::default()).await?;
	house.claim(1, &next).await?;
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_members_have_roles_and_who_leaves_loses_them() -> Outcome {
	let house = House::open().await?;
	let House { office, below, .. } = &house;
	let (id, alice) = (&office.workspace.id, &office.person);
	let is = |n| agent(office, n);

	let with = |roles| UpdateDepartment { roles: Some(roles), ..Default::default() };
	for (roles, pointer) in [
		(vec![role("Tester", vec![]), role("tester", vec![])], "/roles/1/name"),
		(vec![role("Two\nlines", vec![])], "/roles/0/name"),
		(vec![role("Tester", vec![is(3), is(7)])], "/roles/0/members/1/id"),
	] {
		assert_eq!(wrong(house.change(below, with(roles.clone())).await)[0].0, pointer);
		assert_eq!(wrong(department(office, "New", &[2, 3], Routing::Open, roles).await)[0].0, pointer);
	}
	let same = house.change(below, with(below.roles.clone())).await?;
	assert_eq!(same.revision, below.revision);
	let twice = house.change(below, with(vec![role("Tester", vec![is(4), is(2), is(4)])])).await?;
	assert_eq!(twice.roles, [role("Tester", vec![is(4), is(2)])]);
	let team = alice.get_team(id, &AgentQuery::default()).await?;
	let shown = team.departments.iter().find(|department| department.id == below.id).unwrap();
	assert_eq!(shown.roles, twice.roles);

	// A client that does not know roles sends the members only, and whoever stays keeps theirs.
	let members = Some(vec![is(2), is(3)]);
	let fewer = house.change(below, UpdateDepartment { members, ..Default::default() }).await?;
	assert_eq!(fewer.roles, [role("Tester", vec![is(2)])]);
	let events = alice.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	let updated = |event: Event| match event.body {
		EventBody::DepartmentUpdated(changed) => Some(changed.change.fields),
		_ => None,
	};
	assert_eq!(
		events.into_iter().filter_map(updated).next_back(),
		Some(vec!["members".to_owned(), "roles".to_owned()])
	);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_cannot_review_for_a_role_or_repeat_a_review() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let (id, alice) = (&office.workspace.id, &office.person);
	let set = async |role| alice.put_member(id, "bob", &PutMember::new("Bob", role)).await;
	let reviewer = Party::Member(set(Role::Member).await?.id);
	let mut members = main.members.clone();
	members.push(reviewer.clone());
	let roles = Some(vec![role("Reader", vec![reviewer.clone()])]);
	house.change(main, UpdateDepartment { members: Some(members), roles, ..Default::default() }).await?;
	let next = async || {
		let work = house.handed_in(1, main, "Reader").await?;
		Outcome::Ok(house.asks(&work).await?.pop().expect("a review"))
	};
	let bob = client(&house.guild.url, "dev-person-bob");
	let answer =
		AnswerAsk { answer: Answer::Review { verdict: Verdict::Approve, feedback: String::new() }, usage: None };
	let first = next().await?;
	let key = random();
	let approve = async || bob.answer_ask(id, &first.id, &answer, &key).await;
	approve().await?;
	let open = next().await?;
	assert_eq!(open.to, reviewer);
	set(Role::Viewer).await?;
	assert_eq!(code(approve().await), Some(ErrorCode::Forbidden));
	assert_eq!(code(bob.answer_ask(id, &open.id, &answer, &random()).await), Some(ErrorCode::Forbidden));
	let moved = alice.get_ask(id, &open.id).await?;
	assert_eq!(moved.to, Party::Member(office.workspace.escalation_contact.clone()));
	alice.answer_ask(id, &moved.id, &answer, &random()).await?;
	assert_eq!(next().await?.to, agent(office, 0));
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_by_role_counts_a_persons_active_work_and_open_asks() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let (id, alice) = (&office.workspace.id, &office.person);
	let a = office.workspace.escalation_contact.clone();
	let b = alice.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?.id;
	let bob = client(&house.guild.url, "dev-person-bob");
	let (first, next) = (Party::Member(a.clone()), Party::Member(b.clone()));
	let mut members = main.members.clone();
	members.extend([first.clone(), next.clone()]);
	let roles =
		vec![role("Reader", vec![first.clone(), next.clone()]), role("Pair", vec![first.clone(), agent(office, 0)])];
	house.change(main, UpdateDepartment { members: Some(members), roles: Some(roles), ..Default::default() }).await?;
	let take = async |person: &Client, who| {
		let item = house.create(|task| task.assignee = Some(Assignee::Member(who))).await?;
		Outcome::Ok(Held::from(&person.claim_work_item(id, &item.id, &claim(None), &random()).await?))
	};
	let held = take(alice, a.clone()).await?;
	let reading = house.handed_in(1, main, "Reader").await?;
	assert_eq!(house.asked(&reading).await?, [(next.clone(), AskState::Open)]);
	let pair = house.handed_in(1, main, "Pair").await?;
	assert_eq!(house.asked(&pair).await?, [(agent(office, 0), AskState::Open)]);
	alice.submit_run(&held, &done(), &random()).await?;
	let other = house.handed_in(1, main, "Reader").await?;
	assert_eq!(house.asked(&other).await?, [(first, AskState::Open)]);
	let held = take(&bob, b).await?;
	let ask = house.asks(&reading).await?.pop().unwrap();
	let again = Answer::Review { verdict: Verdict::RequestChanges, feedback: "Try again".into() };
	bob.answer_ask(id, &ask.id, &AnswerAsk { answer: again, usage: None }, &random()).await?;
	house.submit(1, &house.claim(1, &reading).await?).await?;
	assert_eq!(house.asked(&reading).await?.last(), Some(&(next, AskState::Open)));
	bob.submit_run(&held, &done(), &random()).await?;
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_by_role_stays_with_the_contact_after_a_pass() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let item = house.handed_in(1, main, "Tester").await?;
	let first = house.asks(&item).await?.pop().unwrap();
	let pass = PassAsk { reason: PassReason::NeedsPerson, note: None, usage: None };
	let id = &office.workspace.id;
	let passed = office.worker(4).pass_ask(id, &first.id, first.revision, &pass, &random()).await?;
	assert_eq!(passed.to, Party::Member(office.workspace.escalation_contact.clone()));
	for change in [
		UpdateDepartment { routing: Some(Routing::Leader), ..Default::default() },
		UpdateDepartment { leader: Some(leads(&agent(office, 7))), ..Default::default() },
	] {
		house.change(main, change).await?;
		let [still]: [_; 1] = house.asks(&item).await?.try_into().expect("one ask in this round");
		assert_eq!(
			(&still.id, still.revision, still.state, &still.to),
			(&passed.id, passed.revision, AskState::Open, &passed.to)
		);
	}
	let change = UpdateWorkItem { review: Some(by_role("Builder")), ..Default::default() };
	office.person.update_work_item(id, &item.id, house.read(&item).await?.revision, &change, &random()).await?;
	assert_eq!(house.asked(&item).await?, [(passed.to, AskState::Canceled), (agent(office, 3), AskState::Open)]);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leader_who_passes_a_review_is_different_from_one_who_was_switched_off() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	house.switch(3, false).await?;
	let pass = house.handed_in(1, main, "Builder").await?;
	let paused = house.handed_in(1, main, "Builder").await?;
	let first = house.asks(&pass).await?.pop().unwrap();
	let body = PassAsk { reason: PassReason::AgentStopped, note: None, usage: None };
	let passed = office.worker(0).pass_ask(&office.workspace.id, &first.id, first.revision, &body, &random()).await?;
	house.switch(0, false).await?;
	let contact = Party::Member(office.workspace.escalation_contact.clone());
	assert_eq!(passed.to, contact);
	assert_eq!(house.asked(&paused).await?, [(contact.clone(), AskState::Open)]);
	house.change(main, UpdateDepartment { leader: Some(leads(&agent(office, 7))), ..Default::default() }).await?;
	assert_eq!(house.asks(&pass).await?, [passed]);
	assert_eq!(house.asked(&paused).await?, [(contact, AskState::Canceled), (agent(office, 7), AskState::Open)]);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_by_role_uses_membership_at_the_start_of_each_round() -> Outcome {
	let house = House::open().await?;
	let House { office, main, below, .. } = &house;
	let item = house.handed_in(1, main, "Tester").await?;
	house.change(below, UpdateDepartment { roles: Some(vec![]), ..Default::default() }).await?;
	house.change(main, UpdateDepartment { leader: Some(leads(&agent(office, 7))), ..Default::default() }).await?;
	assert_eq!(house.asked(&item).await?, [(agent(office, 4), AskState::Open)]);
	house.review(4, &item, Verdict::RequestChanges).await?;
	house.submit(1, &house.claim(1, &item).await?).await?;
	assert_eq!(house.asked(&item).await?, [(agent(office, 4), AskState::Answered), (agent(office, 6), AskState::Open)]);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn somebody_with_the_role_reviews_who_did_not_do_the_work() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let open = |n| (agent(office, n), AskState::Open);
	let over = |n| (agent(office, n), AskState::Answered);

	// Both have nothing to do, then each has one review, and then agent 4 also has work.
	let first = house.handed_in(1, main, "tester").await?;
	let second = house.handed_in(1, main, "Tester").await?;
	assert_eq!((house.asked(&first).await?, house.asked(&second).await?), (vec![open(4)], vec![open(6)]));
	let own = house.create(|task| task.assignee = Some(Assignee::Agent(office.agents[4].id.clone()))).await?;
	let run = house.claim(4, &own).await?;
	let third = house.handed_in(1, main, "Tester").await?;
	assert_eq!(house.asked(&third).await?, [open(6)]);

	// Whoever sent it back looks at it again, although the other one has less to do now.
	assert_eq!(house.review(4, &first, Verdict::RequestChanges).await?.status, Status::Queued);
	for item in [&second, &third] {
		assert_eq!(house.review(6, item, Verdict::Approve).await?.status, Status::Completed);
	}
	house.submit(1, &house.claim(1, &first).await?).await?;
	assert_eq!(house.asked(&first).await?, [over(4), open(4)]);
	let fourth = house.handed_in(1, main, "Tester").await?;
	assert_eq!(house.asked(&fourth).await?, [open(6)]);
	house.review(6, &fourth, Verdict::Approve).await?;
	assert_eq!(house.review(4, &first, Verdict::Approve).await?.status, Status::Completed);
	house.submit(4, &run).await?;

	// Nobody reviews their own work. Here agent 4 did it, and agent 6 did a part of the next one.
	let theirs = house.handed_in(4, main, "Tester").await?;
	assert_eq!(house.asked(&theirs).await?, [open(6)]);
	let whole = house.create(|task| {
		task.assignee = Some(Assignee::Agent(office.agents[4].id.clone()));
		(task.department_id, task.review) = (Some(main.id.clone()), by_role("Tester"));
	});
	let whole = whole.await?;
	let run = house.claim(4, &whole).await?;
	let part = CreateWorkItem { parent_id: Some(whole.id.clone()), ..office.task(6) };
	let id = &office.workspace.id;
	let part = office.worker(4).during(&Held::from(&run)).create_work_item(id, &part, &random()).await?;
	house.submit(6, &house.claim(6, &part).await?).await?;
	house.submit(4, &run).await?;
	// Then the rules for a leader hold.
	assert_eq!(house.asked(&whole).await?, [open(0)]);
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_coordinator_can_review_when_the_leader_did_the_work() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let (id, person) = (&office.workspace.id, &office.person);
	house.switch(3, false).await?;
	let change = UpdateWorkspace {
		coordinator: Some(Some(office.agents[7].id.clone())),
		coordinator_reads_all: true,
		..Default::default()
	};
	person.update_workspace(id, person.get_workspace(id).await?.revision, &change, &random()).await?;
	for who in [agent(office, 7), Party::Member(office.workspace.escalation_contact.clone())] {
		let item = house.handed_in(0, main, "Builder").await?;
		let [ask]: [_; 1] = house.asks(&item).await?.try_into().expect("one review");
		assert_eq!(ask.to, who);
		assert_eq!(ask.escalated_from, Some(agent(office, 0)));
		assert_eq!(ask.pass_reason, Some(PassReason::NotIndependent));
		house.switch(7, false).await?;
	}
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_leader_reviews_only_while_nobody_with_the_role_can() -> Outcome {
	let house = House::open().await?;
	let House { office, main, .. } = &house;
	let (id, alice) = (&office.workspace.id, &office.person);
	let open = |n| (agent(office, n), AskState::Open);
	let over = |n| (agent(office, n), AskState::Canceled);

	let tested = house.handed_in(1, main, "Tester").await?;
	house.switch(3, false).await?;
	let built = house.handed_in(1, main, "Builder").await?;
	assert_eq!((house.asked(&tested).await?, house.asked(&built).await?), (vec![open(4)], vec![open(0)]));
	// If the leader did the work, the escalation contact is asked, as without a role.
	let own = house.handed_in(0, main, "Builder").await?;
	let contact = [(Party::Member(office.workspace.escalation_contact.clone()), AskState::Open)];
	assert_eq!(house.asked(&own).await?, contact);

	// These agents are for Alice's work only, and this is Bob's.
	let wanted = PutMember { display_name: "Bob".into(), role: Role::Member, new_owner: None };
	let him = alice.put_member(id, "bob", &wanted).await?.id;
	let bob = client(&house.guild.url, "dev-person-bob");
	let mut task = CreateWorkItem { assignee: Some(Assignee::Member(him)), ..office.task(0) };
	(task.department_id, task.review) = (Some(main.id.clone()), by_role("Tester"));
	let his = bob.create_work_item(id, &task, &random()).await?;
	let run = Held::from(&bob.claim_work_item(id, &his.id, &claim(None), &random()).await?);
	bob.submit_run(&run, &done(), &random()).await?;
	assert_eq!(house.asked(&his).await?, contact);

	// The leader also keeps the default for work stored before reviews by role.
	let key = format!("{id}/{}", built.id);
	house.guild.edit("work_items", &key, |doc| drop(doc.as_object_mut().unwrap().remove("keep_reviewer"))).await?;
	// A new leader gets what the old one had, and takes nothing from whoever has the role.
	let leader = Some(leads(&agent(office, 1)));
	house.change(main, UpdateDepartment { leader, ..Default::default() }).await?;
	assert_eq!(house.asked(&tested).await?, [open(4)]);
	let leader = Some(leads(&agent(office, 7)));
	house.change(main, UpdateDepartment { leader, ..Default::default() }).await?;
	assert_eq!(house.asked(&built).await?.last(), Some(&open(7)));

	// A person names another role during the review.
	house.switch(3, true).await?;
	let named = async |item: &WorkItem, role: &str| {
		let review = UpdateWorkItem { review: Some(by_role(role)), ..Default::default() };
		alice.update_work_item(id, &item.id, house.read(item).await.unwrap().revision, &review, &random()).await
	};
	named(&tested, "builder").await?;
	assert_eq!(house.asked(&tested).await?, [over(4), open(3)]);
	assert_eq!(wrong(named(&tested, "Writer").await)[0].0, "/review/role");
	assert_eq!(house.asked(&tested).await?.last(), Some(&open(3)));

	let nowhere = house.create(|task| task.review = by_role("Tester")).await;
	assert_eq!(wrong(nowhere)[0].0, "/review/type");
	let unknown = house.create(|task| {
		(task.department_id, task.review) = (Some(house.lowest.id.clone()), by_role("Builder"));
	});
	let [(pointer, detail)]: [_; 1] = wrong(unknown.await).try_into().expect("one field is wrong");
	assert!(pointer == "/review/role" && detail.contains("directory"), "{pointer} {detail}");
	house.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn editing_a_leader_review_keeps_an_omitted_role() -> Outcome {
	use guild_client::contract::trigger::*;
	use serde_json::json;

	let house = House::open().await?;
	let House { office, main, below, .. } = &house;
	let (alice, id) = (&office.person, &office.workspace.id);
	let review = by_role("Tester");
	let leader = ReviewPolicy::Leader { role: None };
	let template = serde_json::from_value(json!({
		"title": "Build", "goal": "A result", "review": review, "assignee": Assignee::from(main.id.clone())
	}))?;
	let wanted = CreateTrigger { name: "Build".into(), source: TriggerSource::Webhook, template };
	let made = alice.create_trigger(id, &wanted, &random()).await?.trigger;
	let edit = async |trigger: &Trigger, department: &Department| {
		let mut template = trigger.template.clone();
		template.title = "New title".into();
		template.review = leader.clone();
		template.assignee = Some(department.id.clone().into());
		let body = UpdateTrigger { template: Some(template), ..Default::default() };
		alice.update_trigger(id, &trigger.id, trigger.revision, &body, &random()).await
	};
	let edited = edit(&made, main).await?;

	// The same edit to work in review must leave the open ask with its reviewer.
	let result = house.handed_in(1, main, "Tester").await?;
	let before = house.asks(&result).await?;
	assert_eq!(before.len(), 1);
	let change = UpdateWorkItem { title: Some("Changed".into()), review: Some(leader.clone()), ..Default::default() };
	let updated = alice.update_work_item(id, &result.id, result.revision, &change, &random()).await?;
	assert_eq!((&edited.template.review, &updated.review), (&review, &review));
	assert_eq!(house.asks(&updated).await?, before);

	let cleared: WorkItem = house
		.patch(
			&format!("work-items/{}", updated.id),
			updated.revision,
			json!({
				"review": {"type": "leader", "role": null}
			}),
		)
		.await?;
	assert_eq!(cleared.review, leader);
	let moved = edit(&edited, below).await?;
	assert_eq!(moved.template.review, leader);
	let again = UpdateTrigger { template: Some(made.template), ..Default::default() };
	let reset = alice.update_trigger(id, &edited.id, moved.revision, &again, &random()).await?;
	let mut body = json!({"template": reset.template});
	body["template"]["review"]["role"] = json!(null);
	let changed: Trigger = house.patch(&format!("triggers/{}", edited.id), reset.revision, body).await?;
	assert_eq!(changed.template.review, leader);
	house.guild.clean().await
}
