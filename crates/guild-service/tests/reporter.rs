//! A service reports what the runs of others cost.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{ask::*, common::*, error::ErrorCode, ids::*, lifecycle::Status, org::*, runtime::*, usage::*, work::*},
};
use support::*;

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn spent(spend_micros: u64) -> Option<Usage> {
	Some(Usage { input_tokens: 1, output_tokens: 2, spend_micros })
}

fn bill(on: SpendOn, payer: &str, spend_micros: u64) -> ReportSpend {
	ReportSpend { on, payer: payer.into(), spend_micros }
}

fn submit(usage: Option<Usage>) -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage, continuation: None }
}

struct Desk {
	guild: Guild,
	office: Office,
	costs: Client,
}

impl Desk {
	async fn open(reporter: Option<&str>) -> Outcome<Self> {
		let guild = Guild::start(2).await?;
		let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let office = Office::open_as(callers, Delivery::Stream, 2, 9).await?;
		let costs = client(&guild.url, "dev-service-costs");
		let desk = Self { guild, office, costs };
		if let Some(name) = reporter {
			desk.name(Some(name)).await?;
		}
		Ok(desk)
	}

	fn id(&self) -> &WorkspaceId {
		&self.office.workspace.id
	}

	async fn name(&self, reporter: Option<&str>) -> Result<Connection, Error> {
		let wanted = PutConnection {
			spend_reporter: Some(reporter.map(Into::into)),
			..PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform])
		};
		self.office.person.put_connection(self.id(), &self.office.runtime_id, &wanted).await
	}

	async fn take(&self, agent: usize, item: &WorkItem) -> Result<Briefing, Error> {
		self.office.worker(agent).claim_work_item(self.id(), &item.id, &claim(None), &random()).await
	}

	async fn start(&self, limits: Limits) -> Outcome<(WorkItem, Held)> {
		let wanted = CreateWorkItem { limits, ..self.office.task(0) };
		let item = self.office.person.create_work_item(self.id(), &wanted, &random()).await?;
		let held = Held::from(&self.take(0, &item).await?);
		Ok((item, held))
	}

	async fn report(&self, run: &Held, total: u64) -> Result<u64, Error> {
		let body = bill(SpendOn::Run(run.run_id.clone()), "alice", total);
		Ok(self.costs.report_spend(self.id(), &body).await?.spend_micros)
	}

	async fn beat(&self, held: &Held, usage: Option<Usage>) -> Result<Run, Error> {
		self.office.worker(0).heartbeat_run(held, &Heartbeat { usage, ..Default::default() }).await
	}

	/// Of the run, of its work item, and in the total of the workspace with the runs of unknown cost. No other work item
	/// has one of these here, so both count the same.
	async fn costs(&self, item: &WorkItem, run: &RunId) -> Outcome<([Option<u64>; 3], u64)> {
		let alice = &self.office.person;
		let run = alice.get_run(self.id(), run).await?;
		let item = alice.get_work_item(self.id(), item.id.as_str()).await?;
		let day = jiff::tz::TimeZone::UTC.to_datetime(jiff::Timestamp::now()).date();
		let (from, to) = (Date(day.yesterday()?), Date(day.tomorrow()?));
		let query = UsageQuery { by: UsageBy::Workspace, from, to, id: None, limit: None, cursor: None };
		let row = alice.get_usage(self.id(), &query).await?.items.remove(0);
		assert_eq!(
			(run.usage.runs_of_unknown_cost, item.usage.runs_of_unknown_cost),
			(None, Some(row.runs_of_unknown_cost))
		);
		let spend = [run.usage.spend_micros, item.usage.spend_micros, row.spend_micros];
		Ok((spend, row.runs_of_unknown_cost))
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_total_counts_once_however_often_and_late_it_comes() -> Outcome {
	let desk = Desk::open(Some("costs")).await?;
	let (item, held) = desk.start(Limits::default()).await?;
	let run = desk.office.person.get_run(desk.id(), &held.run_id).await?;
	assert_eq!((run.spend_reporter.as_deref(), run.spend_source), (Some("costs"), SpendSource::Unknown));
	assert_eq!(desk.costs(&item, &run.id).await?, ([Some(0); 3], 1));

	// Two at once through both replicas, a repeated one, and an older one.
	let (a, b) = tokio::join!(desk.report(&held, 30), desk.report(&held, 50));
	assert!([30, 50].contains(&a?) && b? == 50);
	assert_eq!(desk.report(&held, 50).await?, 50);
	assert_eq!(desk.report(&held, 20).await?, 50, "it hears what Guild has");
	assert_eq!(desk.costs(&item, &run.id).await?, ([Some(50); 3], 0));

	// The holder goes on with its tokens, and its spend is refused with all that came with it.
	let wrong = Heartbeat { usage: spent(1), progress: Some("nearly".into()), ..Default::default() };
	let refused = desk.office.worker(0).heartbeat_run(&held, &wrong).await;
	assert_eq!(code(refused), Some(ErrorCode::InvalidRequest));
	assert_eq!(desk.office.person.get_run(desk.id(), &run.id).await?.progress, None);
	let beat = desk.beat(&held, spent(0)).await?;
	assert_eq!((beat.usage.input_tokens, beat.usage.spend_micros), (1, Some(50)));

	let worker = desk.office.worker(0);
	assert_eq!(code(worker.submit_run(&held, &submit(spent(9)), &random()).await), Some(ErrorCode::InvalidRequest));
	worker.submit_run(&held, &submit(spent(0)), &random()).await?;
	assert_eq!(desk.report(&held, 80).await?, 80, "prices are often final only then");
	assert_eq!(desk.costs(&item, &run.id).await?, ([Some(80); 3], 0));
	let after = desk.office.person.get_run(desk.id(), &run.id).await?;
	assert_eq!((after.state, after.spend_source), (RunState::Submitted, SpendSource::Reporter));
	assert_eq!(desk.office.person.get_work_item(desk.id(), item.id.as_str()).await?.status, Status::Completed);
	desk.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_can_be_free_and_its_cost_can_be_unknown() -> Outcome {
	let desk = Desk::open(Some("costs")).await?;
	let (item, held) = desk.start(Limits::default()).await?;
	desk.report(&held, 0).await?;
	assert_eq!(desk.costs(&item, &held.run_id).await?, ([Some(0); 3], 0));
	let source =
		async |held: &Held| Outcome::Ok(desk.office.person.get_run(desk.id(), &held.run_id).await?.spend_source);
	assert_eq!(source(&held).await?, SpendSource::Reporter);

	// The first report can come long after the end of the run.
	let (late, run) = desk.start(Limits::default()).await?;
	desk.office.worker(0).submit_run(&run, &submit(spent(0)), &random()).await?;
	assert_eq!(desk.costs(&late, &run.run_id).await?, ([Some(0); 3], 1));
	desk.report(&run, 0).await?;
	assert_eq!(desk.costs(&late, &run.run_id).await?, ([Some(0); 3], 0));

	desk.name(None).await?;
	let (_, own) = desk.start(Limits::default()).await?;
	desk.beat(&own, spent(0)).await?;
	assert_eq!(source(&own).await?, SpendSource::Unknown);
	desk.beat(&own, spent(3)).await?;
	assert_eq!(source(&own).await?, SpendSource::Holder);
	desk.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn everyone_else_learns_nothing() -> Outcome {
	let desk = Desk::open(Some("costs")).await?;
	let (item, held) = desk.start(Limits::default()).await?;
	let run = SpendOn::Run(held.run_id.clone());
	let elsewhere = Office::open_as(
		[client(&desk.guild.url, "dev-person-alice"), client(&desk.guild.url, "dev-service-svc")],
		Delivery::Stream,
		1,
		1,
	)
	.await?
	.workspace
	.id;
	let no_run = SpendOn::Run(random_run());
	let other = |name: &str| client(&desk.guild.url, name);
	let mut answers = vec![];
	for (who, workspace, on, payer) in [
		(&desk.costs, desk.id(), &no_run, "alice"),
		(&desk.costs, desk.id(), &run, "bob"),
		(&desk.costs, &elsewhere, &run, "alice"),
		(&other("dev-service-other-costs"), desk.id(), &run, "alice"),
		(&other("dev-service-svc"), desk.id(), &run, "alice"),
		(&desk.office.person, desk.id(), &run, "alice"),
	] {
		let Err(Error::Refused(refusal)) = who.report_spend(workspace, &bill(on.clone(), payer, 5)).await else {
			panic!("{payer} at {on:?} must be refused");
		};
		let problem = refusal.problem;
		answers.push((problem.code, problem.detail, problem.errors.len()));
	}
	answers.dedup();
	assert_eq!(answers.len(), 1, "{answers:?}");
	assert_eq!(answers[0].0, ErrorCode::NotFound);
	assert_eq!(desk.costs(&item, &held.run_id).await?, ([Some(0); 3], 1));

	// It can report and nothing else.
	assert_eq!(code(desk.costs.get_run(desk.id(), &held.run_id).await), Some(ErrorCode::NotFound));
	assert_eq!(code(desk.costs.get_work_item(desk.id(), item.id.as_str()).await), Some(ErrorCode::NotFound));
	assert_eq!(code(desk.costs.get_workspace(desk.id()).await), Some(ErrorCode::NotFound));
	desk.guild.clean().await
}

fn random_run() -> RunId {
	RunId::try_from("run_00000000000000000000000001".to_owned()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_keeps_the_reporter_it_was_claimed_with() -> Outcome {
	let desk = Desk::open(None).await?;
	let other = client(&desk.guild.url, "dev-service-other-costs");
	let on = |held: &Held, total| bill(SpendOn::Run(held.run_id.clone()), "alice", total);
	let (_, first) = desk.start(Limits::default()).await?;

	assert_eq!(desk.name(Some("costs")).await?.spend_reporter.as_deref(), Some("costs"));
	let (second_item, second) = desk.start(Limits::default()).await?;
	desk.beat(&first, spent(4)).await?;
	assert_eq!(code(desk.report(&first, 9).await), Some(ErrorCode::NotFound), "its holder reports it");

	desk.name(Some("other-costs")).await?;
	let (_, third) = desk.start(Limits::default()).await?;
	assert_eq!(desk.report(&second, 7).await?, 7);
	assert_eq!(code(other.report_spend(desk.id(), &on(&second, 9)).await), Some(ErrorCode::NotFound));
	assert_eq!(other.report_spend(desk.id(), &on(&third, 8)).await?.spend_micros, 8);
	assert_eq!(code(desk.report(&third, 9).await), Some(ErrorCode::NotFound));

	desk.name(None).await?;
	let (_, fourth) = desk.start(Limits::default()).await?;
	desk.beat(&fourth, spent(5)).await?;
	assert_eq!(code(desk.beat(&second, spent(5)).await), Some(ErrorCode::InvalidRequest));
	assert_eq!(desk.report(&second, 10).await?, 10);
	assert_eq!(desk.costs(&second_item, &second.run_id).await?.0, [Some(10), Some(10), Some(4 + 10 + 8 + 5)]);

	// A change of scopes by a client that does not know the field leaves the reporter alone.
	desk.name(Some("costs")).await?;
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate];
	let person = &desk.office.person;
	let connection = person.put_connection(desk.id(), &desk.office.runtime_id, &PutConnection::new(scopes)).await?;
	assert_eq!(connection.spend_reporter.as_deref(), Some("costs"));
	assert_eq!(code(desk.name(Some("nobody")).await), Some(ErrorCode::InvalidRequest));

	// This one was on the list of the installation once.
	let key = format!("{}/{}", desk.id(), desk.office.runtime_id);
	desk.guild.edit("connections", &key, |doc| doc["connection"]["spend_reporter"] = "gone".into()).await?;
	let item = desk.office.assign(0).await?;
	assert_eq!(code(desk.take(0, &item).await), Some(ErrorCode::Forbidden));
	desk.name(None).await?;
	desk.take(0, &item).await?;
	desk.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_stops_work_at_the_limits() -> Outcome {
	let desk = Desk::open(Some("costs")).await?;
	let (id, alice) = (desk.id(), &desk.office.person);
	let read = async |item: &WorkItem| Outcome::Ok(alice.get_work_item(id, item.id.as_str()).await?);
	let limits = Limits { max_spend_micros_per_root: Some(100), ..Default::default() };
	let (root, held) = desk.start(limits.clone()).await?;
	desk.report(&held, 99).await?;
	assert_eq!(read(&root).await?.status, Status::Working);
	desk.report(&held, 100).await?;
	assert_eq!(read(&root).await?.status, Status::Waiting);
	assert_eq!(alice.get_run(id, &held.run_id).await?.state, RunState::Revoked);
	let ended = desk.beat(&held, None).await.expect_err("the run is over");
	assert!(ended.ends_run(), "{ended}");

	// After the end it holds what is queued. The result and the run of another stay.
	let (root, held) = desk.start(limits).await?;
	let part = CreateWorkItem { parent_id: Some(root.id.clone()), ..desk.office.task(1) };
	let done = alice.create_work_item(id, &part, &random()).await?;
	let queued = alice.create_work_item(id, &part, &random()).await?;
	let ended = Held::from(&desk.take(1, &done).await?);
	desk.report(&ended, 10).await?;
	desk.office.worker(1).submit_run(&ended, &submit(spent(0)), &random()).await?;
	assert_eq!(read(&queued).await?.holds, [], "it is on offer");
	desk.report(&ended, 100).await?;
	assert_eq!(read(&queued).await?.holds, [Hold::Limit]);
	let done = read(&done).await?;
	assert_eq!((done.status, done.usage.spend_micros), (Status::Completed, Some(100)));
	desk.beat(&held, None).await?;
	assert_eq!(read(&root).await?.status, Status::Working);

	// A period of the workspace, too.
	let limits = WorkspaceLimits {
		ceilings: Limits { max_spend_micros_per_period: Some(1000), ..Default::default() },
		period_seconds: Some(3600),
	};
	let wanted = UpdateWorkspace { limits: Some(limits.into()), ..Default::default() };
	alice.update_workspace(id, alice.get_workspace(id).await?.revision, &wanted, &random()).await?;
	let (item, held) = desk.start(Limits::default()).await?;
	desk.report(&held, 1000).await?;
	assert_eq!(read(&item).await?.status, Status::Waiting);
	desk.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn it_reports_answers_too() -> Outcome {
	let desk = Desk::open(Some("costs")).await?;
	let (id, alice) = (desk.id(), &desk.office.person);
	let (item, held) = desk.start(Limits::default()).await?;
	desk.report(&held, 1).await?;
	let to = Party::Agent(desk.office.agents[1].id.clone());
	let question = CreateAsk {
		to,
		text: "Why?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = alice.create_ask(id, &item.id, &question, &random()).await?;
	assert_eq!(ask.spend_reporter.as_deref(), Some("costs"));
	let answer = |usage| AnswerAsk { answer: Answer::Question { text: "So".into(), note: None }, usage };
	let worker = desk.office.worker(1);
	assert_eq!(
		code(worker.answer_ask(id, &ask.id, &answer(spent(4)), &random()).await),
		Some(ErrorCode::InvalidRequest)
	);
	worker.answer_ask(id, &ask.id, &answer(spent(0)), &random()).await?;
	assert_eq!(desk.costs(&item, &held.run_id).await?, ([Some(1); 3], 1));
	let on = SpendOn::Ask(ask.id.clone());
	assert_eq!(code(desk.costs.report_spend(id, &bill(on.clone(), "bob", 6)).await), Some(ErrorCode::NotFound));
	for total in [6, 6, 5] {
		assert_eq!(desk.costs.report_spend(id, &bill(on.clone(), "alice", total)).await?.spend_micros, 6);
	}
	assert_eq!(desk.costs(&item, &held.run_id).await?, ([Some(1), Some(7), Some(7)], 0));

	// A question to the coordinator belongs to no work item.
	let appoint = UpdateWorkspace {
		coordinator: Some(Some(desk.office.agents[1].id.clone())),
		coordinator_reads_all: true,
		..Default::default()
	};
	alice.update_workspace(id, alice.get_workspace(id).await?.revision, &appoint, &random()).await?;
	let asked = alice
		.ask_coordinator(
			id,
			&AskCoordinator { text: "How is it going?".into(), extensions: Default::default() },
			&random(),
		)
		.await?;
	desk.costs.report_spend(id, &bill(SpendOn::Ask(asked.id), "alice", 20)).await?;
	assert_eq!(desk.costs(&item, &held.run_id).await?, ([Some(1), Some(7), Some(27)], 0));
	desk.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_owned_the_agent_at_the_claim_pays_also_after_it_got_another_owner() -> Outcome {
	let mut desk = Desk::open(Some("costs")).await?;
	let alice = &desk.office.person;
	let id = desk.office.workspace.id.clone();
	alice.put_member(&id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let product = CreateRuntime {
		name: "Product".into(),
		principal: Some("svc".into()),
		visibility: Some(RuntimeVisibility::Public),
		delivery: Delivery::Stream,
		external_id: None,
	};
	desk.office.runtime_id = alice.create_runtime(&product, &random()).await?.runtime.id;
	desk.name(Some("costs")).await?;
	let belongs_to = async |owner: &str, access| {
		let wanted = PutAgent {
			name: "worker".into(),
			description: String::new(),
			model: None,
			owner: NewAgentOwner::Person(owner.into()),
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
		desk.office.runtime.put_agent(&id, &desk.office.runtime_id, "shared", &wanted).await
	};
	let agent = belongs_to("alice", AgentAccess::Workspace).await?;
	let start = async || {
		let task = CreateWorkItem { assignee: Some(Assignee::Agent(agent.id.clone())), ..desk.office.task(0) };
		let item = desk.office.person.create_work_item(&id, &task, &random()).await?;
		let worker = desk.office.runtime.as_agent(&agent.id);
		Outcome::Ok((item.clone(), Held::from(&worker.claim_work_item(&id, &item.id, &claim(None), &random()).await?)))
	};
	let pays = async |payer: &str, run: &Held, total| {
		let bill = bill(SpendOn::Run(run.run_id.clone()), payer, total);
		desk.costs.report_spend(&id, &bill).await.map(|reported| reported.spend_micros)
	};
	let state = async |run: &Held| Outcome::Ok(desk.office.person.get_run(&id, &run.run_id).await?.state);
	let (first_item, first) = start().await?;
	assert_eq!(pays("alice", &first, 10).await?, 10);

	// The run goes on, and stays Alice's. Only the next one is Bob's.
	belongs_to("bob", AgentAccess::Workspace).await?;
	assert_eq!(state(&first).await?, RunState::Active);
	assert_eq!(code(pays("bob", &first, 90).await), Some(ErrorCode::NotFound));
	assert_eq!(pays("alice", &first, 30).await?, 30);
	let (second_item, second) = start().await?;
	assert_eq!(code(pays("alice", &second, 90).await), Some(ErrorCode::NotFound));
	assert_eq!(pays("bob", &second, 5).await?, 5);

	// Now Bob's agent may no longer do what Alice gave it, so both runs end before the last reports.
	belongs_to("bob", AgentAccess::Owner).await?;
	assert_ne!(state(&first).await?, RunState::Active);
	assert_eq!(code(pays("bob", &first, 90).await), Some(ErrorCode::NotFound));
	assert_eq!(pays("alice", &first, 40).await?, 40);
	assert_eq!(pays("bob", &second, 7).await?, 7);
	assert_eq!(desk.costs(&first_item, &first.run_id).await?.0, [Some(40), Some(40), Some(47)]);
	assert_eq!(desk.costs(&second_item, &second.run_id).await?.0, [Some(7), Some(7), Some(47)]);
	desk.guild.clean().await
}
