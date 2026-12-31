//! Values that a program can read: what a result must have, and which agents get such work.

mod support;

use std::collections::BTreeMap;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::*,
		error::ErrorCode,
		ids::*,
		lifecycle::Status,
		org::*,
		runtime::*,
		signing::{ID_HEADER, SIGNATURE_HEADER, Secret, TIMESTAMP_HEADER},
		trigger::*,
		values::*,
		work::*,
	},
};
use serde_json::{Value, json};
use support::*;

/// The first agent returns text only, and the others return values.
async fn open(guild: &Guild) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let mut office = Office::open_as(callers, Delivery::Stream, 3, 4).await?;
	for n in [1, 2] {
		office.agents[n] = supports(&office, n, &["expected_values"]).await?;
	}
	Ok(office)
}

async fn supports(office: &Office, n: usize, names: &[&str]) -> Outcome<Agent> {
	let agent = json!({
		"name": format!("worker {n}"), "owner": { "type": "person", "id": "alice" }, "max_concurrent_runs": 4,
		"supports": names,
	});
	let (id, agent) = (&office.workspace.id, serde_json::from_value(agent)?);
	Ok(office.runtime.put_agent(id, &office.runtime_id, &format!("w{n}"), &agent).await?)
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

/// The fields that the refusal names.
fn wrong<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Vec<String> {
	let Error::Refused(refusal) = outcome.expect_err("it must be refused") else { panic!("no refusal") };
	assert_eq!((refusal.problem.code, refusal.problem.run_ended), (ErrorCode::InvalidRequest, false));
	refusal.problem.errors.into_iter().map(|error| error.field).collect()
}

fn expects(list: Value) -> Outcome<Vec<ExpectedValue>> {
	Ok(serde_json::from_value(list)?)
}

fn amount() -> Outcome<Vec<ExpectedValue>> {
	expects(json!([{ "name": "amount", "type": "number", "required": true }]))
}

fn to(office: &Office, n: usize) -> Option<Assignee> {
	Some(Assignee::Agent(office.agents[n].id.clone()))
}

async fn create(office: &Office, change: impl FnOnce(&mut CreateWorkItem)) -> Result<WorkItem, Error> {
	let mut task = office.task(1);
	change(&mut task);
	office.person.create_work_item(&office.workspace.id, &task, &random()).await
}

async fn read(office: &Office, item: &WorkItem) -> Outcome<WorkItem> {
	Ok(office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?)
}

async fn update(office: &Office, item: &WorkItem, expected: Vec<ExpectedValue>) -> Result<WorkItem, Error> {
	let (id, person) = (&office.workspace.id, &office.person);
	let now = person.get_work_item(id, item.id.as_str()).await?.revision;
	let wanted = UpdateWorkItem { expected_values: Some(expected), ..Default::default() };
	person.update_work_item(id, &item.id, now, &wanted, &random()).await
}

async fn take(office: &Office, n: usize, item: &WorkItem) -> Result<Held, Error> {
	let id = &office.workspace.id;
	let briefing = office.worker(n).claim_work_item(id, &item.id, &claim(None), &random()).await?;
	Ok(Held::from(&briefing))
}

async fn submit(office: &Office, n: usize, run: &Held, output: Option<Value>) -> Result<WorkItem, Error> {
	let result = Submission { summary: "Done".into(), output };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	office.worker(n).submit_run(run, &submit, &random()).await
}

async fn open_ask(office: &Office, item: &WorkItem) -> Outcome<Ask> {
	let query = AskQuery { work_item_id: Some(item.id.clone()), state: Some(AskState::Open), ..Default::default() };
	let mut asks = office.person.list_asks(&office.workspace.id, &query).await?.items;
	assert_eq!(asks.len(), 1, "{asks:?}");
	Ok(asks.remove(0))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_needs_what_the_work_requires() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let id = &office.workspace.id;
	let list = expects(json!([
		{ "name": "amount", "type": "number", "required": true, "description": "In euros" },
		{ "name": "risk", "type": "choice", "choices": ["low", "high"] },
	]))?;
	let item = create(&office, |task| task.expected_values = list.clone()).await?;
	assert_eq!(item.expected_values, list);
	let briefing = office.worker(1).claim_work_item(id, &item.id, &claim(None), &random()).await?;
	assert_eq!(briefing.work_item.expected_values, list);
	let run = &Held::from(&briefing);

	let amount_only = ["/result/output/values/amount"];
	for output in [None, Some(json!({ "values": { "amount": null } })), Some(json!({ "values": { "amount": "12" } }))] {
		assert_eq!(wrong(submit(&office, 1, run, output).await), amount_only);
	}
	let both = submit(&office, 1, run, Some(json!({ "values": { "risk": "none" } }))).await;
	let sentence =
		"/result/output/values/amount: is required, /result/output/values/risk: must be one of the `choices`";
	assert!(both.as_ref().is_err_and(|error| error.to_string().contains(sentence)), "{both:?}");
	assert_eq!(wrong(both), ["/result/output/values/amount", "/result/output/values/risk"]);
	// Nothing of it was stored, and the run goes on.
	let beat = office.worker(1).heartbeat_run(run, &Heartbeat::default()).await?;
	assert_eq!((beat.state, beat.result), (RunState::Active, None));
	assert_eq!(read(&office, &item).await?.result, None);
	let output = json!({ "branch": "b", "values": { "amount": 12.5, "risk": null, "more": [1] } });
	let done = submit(&office, 1, run, Some(output.clone())).await?;
	assert_eq!((done.status, done.result.and_then(|result| result.output)), (Status::Completed, Some(output)));
	assert_eq!(code(update(&office, &item, vec![]).await), Some(ErrorCode::InvalidState));

	// A person is held to the same list.
	let alice = Assignee::Member(office.person.get_me().await?.memberships[0].member_id.clone());
	let own = create(&office, |task| (task.expected_values, task.assignee) = (list.clone(), Some(alice))).await?;
	let held = office.person.claim_work_item(id, &own.id, &claim(None), &random()).await?;
	let held = Held::from(&held);
	let result = Submission { summary: "Done".into(), output: None };
	let result = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	assert_eq!(wrong(office.person.submit_run(&held, &result, &random()).await), amount_only);
	// The list that counts is the one at the end. It is replaced as a whole.
	let yes = expects(json!([{ "name": "paid", "type": "boolean", "required": true }]))?;
	assert_eq!(update(&office, &own, yes.clone()).await?.expected_values, yes);
	let now = office.person.submit_run(&held, &result, &random()).await;
	assert_eq!(wrong(now), ["/result/output/values/paid"]);
	assert_eq!(update(&office, &own, vec![]).await?.expected_values, []);
	let done = office.person.submit_run(&held, &result, &random()).await?;
	assert_eq!(done.status, Status::Completed);
	let history = office.person.list_work_item_history(id, &own.id, &PageQuery::default()).await?.items;
	let edits = history.iter().filter(|entry| match &entry.change {
		HistoryChange::Edited { field, .. } => field == "expected_values",
		_ => false,
	});
	assert_eq!(edits.count(), 2);
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn numbers_and_strange_names_come_back_as_they_were_sent() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let sent = json!({
		"highest": u64::MAX, "lowest": i64::MIN, "fraction": 1.1, "large": 1e300, "zero": "a\u{0}b", "$oid": "x",
		"a.b": 1, "": [null, {}],
	});
	let extensions = Extensions(BTreeMap::from([("example.com/any".to_owned(), sent.clone())]));
	let (with, input) = (extensions.clone(), Some(sent.clone()));
	let item = create(&office, |wanted| (wanted.extensions, wanted.input) = (with, input)).await?;
	let run = take(&office, 1, &item).await?;
	submit(&office, 1, &run, Some(sent.clone())).await?;
	let item = read(&office, &item).await?;
	assert_eq!((item.input.as_ref(), &item.extensions), (Some(&sent), &extensions));
	assert_eq!(item.result.and_then(|result| result.output), Some(sent));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_nobody_could_fill_is_refused() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let item = create(&office, |task| task.start = false).await?;
	let text = |name: &str| json!({ "name": name, "type": "text" });
	let long = |bytes: usize| json!({ "name": "a", "type": "text", "description": "x".repeat(bytes) });
	let choices = |count: usize, length: usize| -> Vec<String> { vec!["x".repeat(length); count] };
	let choice = |name: usize, count: usize, length: usize| json!({ "name": name.to_string(), "type": "choice", "choices": choices(count, length) });
	let cases = [
		(json!([text("a"), text("b"), text("a")]), "/expected_values/2/name"),
		(json!([text("")]), "/expected_values/0/name"),
		(json!([text("an amount")]), "/expected_values/0/name"),
		(json!([text(&"a".repeat(65))]), "/expected_values/0/name"),
		(json!([{ "name": "a", "type": "choice" }]), "/expected_values/0/choices"),
		(json!([{ "name": "a", "type": "number", "choices": ["1"] }]), "/expected_values/0/choices"),
		(json!([choice(0, 51, 1)]), "/expected_values/0/choices"),
		(json!([choice(0, 1, 201)]), "/expected_values/0/choices/0"),
		(json!([long(501)]), "/expected_values/0/description"),
		(json!((0..31).map(|n| text(&format!("n{n}"))).collect::<Vec<_>>()), "/expected_values"),
	];
	for (list, field) in cases {
		assert_eq!(wrong(create(&office, |task| task.expected_values = expects(list.clone()).unwrap()).await), [field]);
		assert_eq!(wrong(update(&office, &item, expects(list)?).await), [field]);
	}
	let large = expects(json!((0..7).map(|n| choice(n, 50, 200)).collect::<Vec<_>>()))?;
	assert_eq!(code(update(&office, &item, large).await), Some(ErrorCode::PayloadTooLarge));
	// A newer client can know a type that this Guild does not.
	let new = expects(json!([{ "name": "a", "type": "date" }]))?;
	assert_eq!(new[0].kind, ValueType::Unknown("date".into()));
	assert_eq!(wrong(update(&office, &item, new).await), ["/expected_values/0/type"]);
	let most = expects(json!((0..30).map(|n| text(&"a".repeat(64 - n))).collect::<Vec<_>>()))?;
	assert_eq!(update(&office, &item, most.clone()).await?.expected_values, most);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_returns_text_only_gets_no_work_that_requires_a_value() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	assert_eq!((office.agents[0].supports.len(), &office.agents[1].supports[..]), (0, &["expected_values".into()][..]));

	let direct = create(&office, |task| (task.assignee, task.expected_values) = (to(&office, 0), amount().unwrap()));
	assert_eq!(wrong(direct.await), ["/assignee/id"]);
	let item = create(&office, |task| task.expected_values = amount().unwrap()).await?;
	let given = Assign { assignee: to(&office, 0), note: String::new() };
	let refused = person.assign_work_item(id, &item.id, &given, &random()).await;
	assert!(format!("{refused:?}").contains("returns text only, and this work requires a value"), "{refused:?}");
	assert_eq!(wrong(refused), ["/assignee/id"]);
	let run = take(&office, 1, &item).await?;
	let away = HandOff { to: to(&office, 0).unwrap(), note: "Yours".into(), usage: None };
	assert_eq!(wrong(office.worker(1).hand_off_run(&run, &away, &random()).await), ["/to/id"]);

	// Whoever chooses sees it before that.
	let look = async |item: &WorkItem| -> Outcome<Vec<(bool, Vec<StartObstacle>)>> {
		let query = AgentQuery { may_start_for: Some(StartFor::WorkItem(item.id.clone())), ..Default::default() };
		let agents = person.list_agents(id, &query).await?.items;
		let mut says = vec![];
		for agent in &office.agents {
			let may = agents.iter().find(|one| one.id == agent.id).and_then(|one| one.may_start.clone()).unwrap();
			says.push((may.allowed, may.obstacles));
		}
		Ok(says)
	};
	let (yes, no) = ((true, vec![]), (false, vec![StartObstacle::Values]));
	assert_eq!(look(&item).await?, [no, yes.clone(), yes.clone()]);

	// A part of it has a list of its own.
	let part = CreateWorkItem { parent_id: Some(item.id.clone()), ..office.task(0) };
	let part = office.worker(1).during(&run).create_work_item(id, &part, &random()).await?;
	assert_eq!((&part.expected_values[..], part.assignee.clone()), (&[][..], to(&office, 0)));
	assert_eq!(look(&part).await?, [yes.clone(), yes.clone(), yes.clone()]);

	// The first required value is refused while such an agent has the work, by name or with a run.
	let optional = expects(json!([{ "name": "amount", "type": "number" }]))?;
	let mine =
		create(&office, |task| (task.assignee, task.expected_values) = (to(&office, 0), optional.clone())).await?;
	assert_eq!(wrong(update(&office, &mine, amount()?).await), ["/expected_values"]);
	let held = take(&office, 0, &mine).await?;
	assert_eq!(wrong(update(&office, &mine, amount()?).await), ["/expected_values"]);
	// It never heard of the list. So nothing that is there by chance costs it the finished work.
	let done = submit(&office, 0, &held, Some(json!({ "values": { "amount": "12" } }))).await?;
	assert_eq!(done.status, Status::Completed);
	let short =
		create(&office, |task| (task.assignee, task.expected_values) = (to(&office, 0), optional.clone())).await?;
	let held = take(&office, 0, &short).await?;
	assert_eq!(submit(&office, 0, &held, None).await?.status, Status::Completed);
	// One that knows the list gives the right type or nothing.
	let short = create(&office, |task| task.expected_values = optional).await?;
	let held = take(&office, 1, &short).await?;
	let refused = submit(&office, 1, &held, Some(json!({ "values": { "amount": "12" } }))).await;
	assert_eq!(wrong(refused), ["/result/output/values/amount"]);
	assert_eq!(submit(&office, 1, &held, None).await?.status, Status::Completed);
	check_records(&guild).await?;
	guild.clean().await
}

/// Sends a signed message to the trigger. Answers with the work that it made.
async fn fire(guild: &Guild, made: &CreatedTrigger) -> Outcome<WorkItemId> {
	let secret = Secret::parse(&made.signing_secret.as_ref().ok_or("no secret")?.secret)?;
	let (id, now) = (random(), jiff::Timestamp::now().as_second());
	let answer = reqwest::Client::new()
		.post(format!("{}/v1/hooks/{}", guild.url, made.trigger.id))
		.header("content-type", "application/json")
		.header(ID_HEADER, &id)
		.header(TIMESTAMP_HEADER, now.to_string())
		.header(SIGNATURE_HEADER, secret.sign(&id, now, b"{}"))
		.body("{}")
		.send()
		.await?;
	let firing: Firing = serde_json::from_slice(&answer.bytes().await?)?;
	Ok(firing.work_item_id.ok_or("nothing was made")?)
}

fn department(office: &Office, name: &str, leader: usize, routing: Routing) -> CreateDepartment {
	let party = |n: usize| Party::Agent(office.agents[n].id.clone());
	CreateDepartment {
		name: name.into(),
		description: String::new(),
		instructions: String::new(),
		leader: leads(&party(leader)),
		members: vec![party(0), party(1)],
		roles: vec![],
		routing,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_refuses_incompatible_values_without_disturbing_the_active_run() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let item = create(&office, |task| task.assignee = to(&office, 0)).await?;
	let held = take(&office, 0, &item).await?;
	let before = read(&office, &item).await?;
	let change =
		UpdateWorkItem { on_failure: Some(OnFailure::End), expected_values: Some(amount()?), ..Default::default() };
	let edit =
		office.person.update_work_item(&office.workspace.id, &item.id, before.revision, &change, &random()).await;
	assert_eq!(code(edit), Some(ErrorCode::InvalidState));
	assert_eq!(read(&office, &item).await?, before);
	assert_eq!(submit(&office, 0, &held, None).await?.status, Status::Completed);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_checks_required_values_in_the_same_edit_and_on_return() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let pool = person.create_department(id, &department(&office, "Pool", 0, Routing::Open), &random()).await?.id;
	let item = create(&office, |task| task.assignee = Some(pool.into())).await?;
	let held = take(&office, 0, &item).await?;
	let until = WaitFor::Authorization { reason: "Grant access".into(), url: None };
	let pause = Pause { until, continuation: Some("next".into()), usage: None };
	office.worker(0).pause_run(&held, &pause, &random()).await?;
	let paused = read(&office, &item).await?;
	let change =
		UpdateWorkItem { on_failure: Some(OnFailure::End), expected_values: Some(amount()?), ..Default::default() };
	let patch = async |item: &WorkItem, change: &UpdateWorkItem| {
		person.update_work_item(id, &item.id, item.revision, change, &random()).await
	};
	assert_eq!(code(patch(&paused, &change).await), Some(ErrorCode::InvalidState));
	assert_eq!(read(&office, &item).await?, paused);
	let resume = Resume { run_id: None, note: String::new() };
	person.resume_work_item(id, &item.id, &resume, &random()).await?;
	update(&office, &item, amount()?).await?;
	let queued = read(&office, &item).await?;
	let policy = UpdateWorkItem { on_failure: Some(OnFailure::End), ..Default::default() };
	assert_eq!(code(patch(&queued, &policy).await), Some(ErrorCode::InvalidState));
	assert_eq!(read(&office, &item).await?, queued);
	assert_eq!(code(take(&office, 0, &item).await), Some(ErrorCode::NotClaimable));
	take(&office, 1, &item).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn on_failure_end_skips_a_revision_decision_when_the_holder_lost_value_support() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let id = &office.workspace.id;
	let reviewer = Party::Agent(office.agents[2].id.clone());
	let expected = amount()?;
	let item = create(&office, |task| {
		task.expected_values = expected;
		task.on_failure = Some(OnFailure::End);
		task.review = ReviewPolicy::Reviewer { reviewer: reviewer.clone() };
		task.limits.max_revisions = Some(1);
	})
	.await?;
	let held = take(&office, 1, &item).await?;
	let result = submit(&office, 1, &held, Some(json!({"values": {"amount": 12}}))).await?;
	let review = open_ask(&office, &item).await?;
	assert_eq!(review.to, reviewer);
	supports(&office, 1, &[]).await?;
	let answer = Answer::Review { verdict: Verdict::RequestChanges, feedback: "Check the total".into() };
	office.worker(2).answer_ask(id, &review.id, &AnswerAsk { answer, usage: None }, &random()).await?;
	let back = read(&office, &item).await?;
	assert_eq!(back.status, Status::Failed);
	assert_eq!(back.result, result.result);
	let query = AskQuery { work_item_id: Some(item.id), state: Some(AskState::Open), ..Default::default() };
	assert!(office.person.list_asks(id, &query).await?.items.is_empty());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn departments_leaders_and_triggers_keep_to_it() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let pool = person.create_department(id, &department(&office, "Pool", 0, Routing::Open), &random()).await?.id;
	let led = person.create_department(id, &department(&office, "Led", 2, Routing::Leader), &random()).await?.id;

	// Open to everyone, and then only to the one that returns values.
	let shared = create(&office, |task| task.assignee = Some(Assignee::from(pool.clone()))).await?;
	let offered = async |n: usize| -> Outcome<Vec<WorkItemId>> {
		let query = WorkItemQuery { claimable: Some(true), ..Default::default() };
		Ok(office.worker(n).list_work_items(id, &query).await?.items.into_iter().map(|item| item.id).collect())
	};
	assert_eq!((offered(0).await?, offered(1).await?), (vec![shared.id.clone()], vec![shared.id.clone()]));
	update(&office, &shared, amount()?).await?;
	assert_eq!((offered(0).await?, offered(1).await?), (vec![], vec![shared.id.clone()]));
	assert_eq!(code(take(&office, 0, &shared).await), Some(ErrorCode::NotClaimable));
	take(&office, 1, &shared).await?;

	// Nobody there can do it. It waits, and goes on as soon as someone can.
	let few = CreateDepartment { members: vec![], ..department(&office, "Few", 0, Routing::Open) };
	let few = person.create_department(id, &few, &random()).await?.id;
	let stuck = create(&office, |task| {
		(task.assignee, task.expected_values) = (Some(Assignee::from(few.clone())), amount().unwrap());
	})
	.await?;
	assert_eq!((stuck.status, &stuck.holds[..]), (Status::Queued, &[Hold::Capacity][..]));
	supports(&office, 0, &["expected_values"]).await?;
	assert_eq!((read(&office, &stuck).await?.holds.len(), offered(0).await?), (0, vec![stuck.id.clone()]));
	supports(&office, 0, &[]).await?;
	assert_eq!((read(&office, &stuck).await?.holds, offered(0).await?), (vec![Hold::Capacity], vec![]));

	let choose = async |leader: &Client, ask: &Ask, n: usize| {
		let answer = Answer::Routing { assignee: to(&office, n).unwrap(), note: String::new() };
		leader.answer_ask(id, &ask.id, &AnswerAsk { answer, usage: None }, &random()).await
	};
	let routed = create(&office, |task| {
		(task.assignee, task.expected_values) = (Some(Assignee::from(led.clone())), amount().unwrap());
	})
	.await?;
	let ask = open_ask(&office, &routed).await?;
	assert_eq!(wrong(choose(&office.worker(2), &ask, 0).await), ["/answer/assignee/id"]);
	choose(&office.worker(2), &ask, 1).await?;
	assert_eq!(read(&office, &routed).await?.assignee, to(&office, 1));

	// A trigger cannot name the first agent, and one that names an agent that changed later still makes its work.
	let hook = |n: usize| -> Outcome<CreateTrigger> {
		let template = json!({
			"title": "Test", "goal": "Hold", "assignee": to(&office, n),
			"expected_values": [{ "name": "amount", "type": "number", "required": true }],
		});
		Ok(serde_json::from_value(json!({ "name": "Hook", "source": { "type": "webhook" }, "template": template }))?)
	};
	assert_eq!(wrong(person.create_trigger(id, &hook(0)?, &random()).await), ["/template/assignee/id"]);
	let made_trigger = person.create_trigger(id, &hook(1)?, &random()).await?;
	assert_eq!(made_trigger.trigger.template.expected_values, amount()?);
	let made = fire(&guild, &made_trigger).await?;
	let made = person.get_work_item(id, made.as_str()).await?;
	assert_eq!((made.expected_values, made.assignee), (amount()?, to(&office, 1)));
	supports(&office, 1, &[]).await?;
	let made = fire(&guild, &made_trigger).await?;
	let made = person.get_work_item(id, made.as_str()).await?;
	assert_eq!((made.status, made.assignee.clone()), (Status::Waiting, None));
	let ask = open_ask(&office, &made).await?;
	assert!(matches!(ask.body, AskBody::Decision { reason: StopReason::AssigneeGone, .. }), "{ask:?}");
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_can_no_longer_return_values_keeps_its_run() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let led = person.create_department(id, &department(&office, "Led", 2, Routing::Leader), &random()).await?.id;
	let wanted = |task: &mut CreateWorkItem| task.expected_values = amount().unwrap();
	let running = create(&office, wanted).await?;
	let released = create(&office, wanted).await?;
	let paused = create(&office, wanted).await?;
	let queued = create(&office, wanted).await?;
	let in_led = create(&office, |task| {
		wanted(task);
		task.department_id = Some(led.clone());
	})
	.await?;
	let later = create(&office, |task| {
		wanted(task);
		task.start = false;
	})
	.await?;
	let free = create(&office, |_| {}).await?;
	let run = take(&office, 1, &running).await?;
	let other = take(&office, 1, &released).await?;
	let third = take(&office, 1, &paused).await?;
	let until = json!({ "until": { "type": "time", "until": "2099-01-01T00:00:00Z" } });
	let pause: Pause = serde_json::from_value(until)?;
	office.worker(1).pause_run(&third, &pause, &random()).await?;

	// An older version of the runtime does not send the field.
	let now = supports(&office, 1, &[]).await?;
	assert_eq!(now.supports, [] as [&str; 0]);
	assert_eq!(office.worker(1).heartbeat_run(&run, &Heartbeat::default()).await?.state, RunState::Active);
	// What waited in its queue went back, to a leader or to a person.
	let gone = async |item: &WorkItem| -> Outcome<Ask> {
		let now = read(&office, item).await?;
		assert_eq!((now.assignee, now.status), (None, Status::Waiting), "{}", item.id);
		open_ask(&office, item).await
	};
	assert!(matches!(gone(&queued).await?.body, AskBody::Decision { reason: StopReason::AssigneeGone, .. }));
	let ask = open_ask(&office, &in_led).await?;
	assert_eq!(ask.to, Party::Agent(office.agents[2].id.clone()));
	assert!(matches!(ask.body, AskBody::Routing { .. }), "{ask:?}");
	assert_eq!(read(&office, &in_led).await?.assignee, Some(Assignee::from(led)));
	// The rest stays until it would be offered again.
	for item in [&running, &released, &paused, &later, &free] {
		assert_eq!(read(&office, item).await?.assignee, to(&office, 1), "{}", item.id);
	}
	let back = Release { reason: "Busy".into(), counts: false, usage: None, continuation: None };
	office.worker(1).release_run(&other, &back, &random()).await?;
	gone(&released).await?;
	person.start_work_item(id, &later.id, &random()).await?;
	gone(&later).await?;
	person.resume_work_item(id, &paused.id, &Resume::default(), &random()).await?;
	gone(&paused).await?;
	take(&office, 1, &free).await?;

	// The run that had begun is held to the list as before.
	assert_eq!(wrong(submit(&office, 1, &run, None).await), ["/result/output/values/amount"]);
	let done = submit(&office, 1, &run, Some(json!({ "values": { "amount": 3 } }))).await?;
	assert_eq!(done.status, Status::Completed);
	// Names that Guild does not know are kept and do nothing.
	let odd = supports(&office, 1, &["new_in_v1_9"]).await?;
	assert_eq!(odd.supports, ["new_in_v1_9"]);
	let refused = create(&office, wanted).await;
	assert_eq!(wrong(refused), ["/assignee/id"]);
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_service_checks_addresses_and_commits() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let list = expects(json!([
		{"name":"page", "type":"url", "required":true},
		{"name":"revision", "type":"commit", "required":true}
	]))?;
	let item = create(&office, |task| task.expected_values = list).await?;
	let run = take(&office, 1, &item).await?;
	let result = |url: &str, id: &str| Some(json!({"values":{"page":url,"revision":id}}));
	let bad = submit(&office, 1, &run, result("https://user@example.org", "HEAD")).await;
	assert_eq!(wrong(bad), ["/result/output/values/page", "/result/output/values/revision"]);
	let done = submit(&office, 1, &run, result("https://example.org", &"a".repeat(64))).await?;
	assert_eq!(done.status, Status::Completed);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_future_type_survives_firing_a_trigger_and_claiming_its_item() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild).await?;
	let template = json!({
		"title":"Test", "goal":"Hold", "assignee":to(&office, 1),
		"expected_values":amount()?
	});
	let hook = serde_json::from_value(json!({"name":"Hook","source":{"type":"webhook"},"template":template}))?;
	let id = &office.workspace.id;
	let made = office.person.create_trigger(id, &hook, &random()).await?;
	let key = format!("{id}/{}", made.trigger.id);
	guild
		.edit("triggers", &key, |doc| {
			doc["trigger"]["template"]["expected_values"][0]["type"] = "decimal".into();
		})
		.await?;
	let item = office.person.get_work_item(id, fire(&guild, &made).await?.as_str()).await?;
	let run = take(&office, 1, &item).await?;
	let stored = guild.all("triggers").await?;
	assert_eq!(stored[0]["trigger"]["template"]["expected_values"][0]["type"], "decimal");
	assert_eq!(guild.all("work_items").await?[0]["item"]["expected_values"][0]["type"], "decimal");
	assert_eq!(serde_json::to_value(read(&office, &item).await?.expected_values)?[0]["type"], "decimal");
	let bad = submit(&office, 1, &run, Some(json!({"values":{"amount":123}}))).await;
	assert_eq!(wrong(bad), ["/result/output/values/amount"]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_type_lost_by_an_older_server_needs_a_new_list() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let item = create(&office, |task| task.expected_values = amount().unwrap()).await?;
	guild
		.edit("work_items", &format!("{}/{}", office.workspace.id, item.id), |doc| {
			doc["item"]["expected_values"][0]["type"] = "unknown".into();
		})
		.await?;
	let run = take(&office, 1, &item).await?;
	let output = Some(json!({"values":{"amount":42}}));
	let bad = submit(&office, 1, &run, output.clone()).await;
	assert!(bad.as_ref().is_err_and(|e| e.to_string().contains("unknown type")), "{bad:?}");
	assert_eq!(wrong(bad), ["/result/output/values/amount"]);
	update(&office, &item, amount()?).await?;
	assert_eq!(submit(&office, 1, &run, output).await?.status, Status::Completed);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_only_agent_cannot_supply_an_unknown_value() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild).await?;
	let optional = expects(json!([{"name":"a","type":"number"},{"name":"b","type":"number"}]))?;
	let item = create(&office, |task| (task.assignee, task.expected_values) = (to(&office, 0), optional)).await?;
	guild
		.edit("work_items", &format!("{}/{}", office.workspace.id, item.id), |doc| {
			doc["item"]["expected_values"][1]["type"] = "decimal".into();
		})
		.await?;
	let run = take(&office, 0, &item).await?;
	let bad = submit(&office, 0, &run, Some(json!({"values":{"a":"one","b":2}}))).await;
	assert_eq!(wrong(bad), ["/result/output/values/b"]);
	let done = submit(&office, 0, &run, Some(json!({"values":{"a":"one"}}))).await?;
	assert_eq!(done.status, Status::Completed);
	guild.clean().await
}
