//! What a workspace used on which day, and who may see what it cost.

mod support;

use std::collections::BTreeMap;

use guild_client::{
	Client, Error, Heard, Held,
	contract::{
		ask::*,
		common::*,
		error::ErrorCode,
		event::EventBody,
		ids::*,
		lifecycle::Status,
		operation::{EventQuery, StreamQuery},
		org::*,
		request::Received,
		runtime::*,
		usage::*,
		work::*,
	},
};
use mongodb::bson::{Document, doc};
use support::*;

fn today() -> jiff::civil::Date {
	jiff::tz::TimeZone::UTC.to_datetime(jiff::Timestamp::now()).date()
}

/// From yesterday, so that a test at midnight finds all of its use.
fn by(by: UsageBy) -> UsageQuery {
	let (from, to) = (Date(today().yesterday().unwrap()), Date(today().tomorrow().unwrap()));
	UsageQuery { by, from, to, id: None, limit: None, cursor: None }
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn used(input_tokens: u64, output_tokens: u64, spend_micros: u64) -> Option<Usage> {
	Some(Usage { input_tokens, output_tokens, spend_micros })
}

/// Runs, runs of unknown cost, tokens in and out, spend.
type Row = (u64, u64, u64, u64, Option<u64>);

async fn rows(who: &Client, id: &WorkspaceId, query: UsageQuery) -> Outcome<BTreeMap<String, Row>> {
	let report = who.get_usage(id, &query).await?;
	assert_eq!(report.next_cursor, None);
	let row = |r: UsageRow| (r.id, (r.runs, r.runs_of_unknown_cost, r.input_tokens, r.output_tokens, r.spend_micros));
	Ok(report.items.into_iter().map(row).collect())
}

async fn take(worker: &Client, id: &WorkspaceId, item: &WorkItem) -> Outcome<Held> {
	Ok(Held::from(&worker.claim_work_item(id, &item.id, &claim(None), &random()).await?))
}

/// After a release, once it is on offer again.
async fn take_again(worker: &Client, id: &WorkspaceId, item: &WorkItem) -> Outcome<Held> {
	until("it is on offer again", 30, async || {
		Ok(worker.get_work_item(id, item.id.as_str()).await?.holds.is_empty().then_some(()))
	})
	.await?;
	take(worker, id, item).await
}

async fn report(worker: &Client, held: &Held, usage: Option<Usage>) -> Outcome<Run> {
	Ok(worker.heartbeat_run(held, &Heartbeat { usage, ..Default::default() }).await?)
}

struct Place {
	office: Office,
	bob: Client,
	vera: Client,
	department: DepartmentId,
	/// The second agent has the root, and the first one, which is Alice's, the part of it.
	root: WorkItem,
	part: WorkItem,
	/// Only the second agent works on this, in the department.
	own: WorkItem,
	runs: [Held; 3],
}

/// The first agent is Alice's, who owns the workspace. The second is Bob's, who is a member of it.
async fn place(guild: &Guild) -> Outcome<Place> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let mut office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	let id = office.workspace.id.clone();
	for (name, role) in [("bob", Role::Member), ("vera", Role::Viewer)] {
		office.person.put_member(&id, name, &PutMember::new(name, role)).await?;
	}
	// Only a public runtime takes the agents of others.
	let runtime = office.person.get_runtime(&office.runtime_id).await?;
	let public = UpdateRuntime { visibility: Some(RuntimeVisibility::Public), ..Default::default() };
	office.person.update_runtime(&runtime.id, runtime.revision, &public, &random()).await?;
	let wanted = PutAgent {
		name: "Bob's".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("bob".into()),
		access: Some(AgentAccess::Workspace),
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
	office.agents.push(office.runtime.put_agent(&id, &office.runtime_id, "bobs", &wanted).await?);
	let theirs = Party::Agent(office.agents[1].id.clone());
	let department = CreateDepartment {
		name: "Research".into(),
		description: String::new(),
		instructions: String::new(),
		leader: leads(&theirs),
		members: vec![theirs],
		roles: vec![],
		routing: Routing::Leader,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let department = office.person.create_department(&id, &department, &random()).await?.id;
	let root = office.assign(1).await?;
	let part = CreateWorkItem { parent_id: Some(root.id.clone()), title: "A part".into(), ..office.task(0) };
	let part = office.person.create_work_item(&id, &part, &random()).await?;
	let own = CreateWorkItem { department_id: Some(department.clone()), title: "Bob's".into(), ..office.task(1) };
	let own = office.person.create_work_item(&id, &own, &random()).await?;
	let runs = [
		take(&office.worker(1), &id, &root).await?,
		take(&office.worker(0), &id, &part).await?,
		take(&office.worker(1), &id, &own).await?,
	];
	let [bob, vera] = ["bob", "vera"].map(|name| client(&guild.url, &format!("dev-person-{name}")));
	Ok(Place { office, bob, vera, department, root, part, own, runs })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rows_say_what_was_used_and_agree_with_the_limits_and_the_work() -> Outcome {
	let guild = Guild::start(2).await?;
	let Place { office, department, root, part, own, runs, .. } = place(&guild).await?;
	let (id, alice) = (&office.workspace.id, &client(&guild.replicas[1].url, "dev-person-alice"));
	let [first, second] = [0, 1].map(|n| office.agents[n].id.to_string());
	report(&office.worker(1), &runs[0], used(1, 2, 30)).await?;
	// The same total again, an older one, and more.
	for spend in [30, 20, 50] {
		report(&office.worker(1), &runs[0], used(1, 2, spend)).await?;
	}
	report(&office.worker(0), &runs[1], used(10, 20, 7)).await?;
	assert_eq!(
		rows(alice, id, by(UsageBy::Workspace)).await?,
		BTreeMap::from([(id.to_string(), (3, 1, 11, 22, Some(57)))]),
		"one run has said nothing of its cost"
	);
	report(&office.worker(1), &runs[2], used(100, 200, 0)).await?;
	assert_eq!(rows(alice, id, by(UsageBy::Workspace)).await?[id.as_str()], (3, 1, 111, 222, Some(57)));
	report(&office.worker(1), &runs[2], used(100, 200, 9)).await?;

	assert_eq!(rows(alice, id, by(UsageBy::Workspace)).await?[id.as_str()], (3, 0, 111, 222, Some(66)));
	assert_eq!(
		rows(alice, id, by(UsageBy::Department)).await?,
		BTreeMap::from([(department.to_string(), (1, 0, 100, 200, Some(9)))])
	);
	assert_eq!(
		rows(alice, id, by(UsageBy::Root)).await?,
		BTreeMap::from([
			(root.id.to_string(), (2, 0, 11, 22, Some(57))),
			(own.id.to_string(), (1, 0, 100, 200, Some(9))),
		])
	);
	let of_agents = BTreeMap::from([(first, (1, 0, 10, 20, Some(7))), (second, (2, 0, 101, 202, Some(59)))]);
	assert_eq!(rows(alice, id, by(UsageBy::Agent)).await?, of_agents);
	let mut spent = 0;
	for (item, spend) in [(&root, 50), (&part, 7), (&own, 9)] {
		assert_eq!(alice.get_work_item(id, item.id.as_str()).await?.usage.spend_micros, Some(spend));
		spent += spend;
	}
	let limits = alice.get_period_use(id, &PeriodUseQuery::default()).await?.limits;
	let of = |reason| limits.iter().find(|limit| limit.reason == reason).and_then(|limit| limit.used);
	assert_eq!((of(StopReason::RunsPerPeriod), of(StopReason::SpendPerPeriod)), (Some(3), Some(spent)));

	// Names come with the rows.
	let report = alice.get_usage(id, &by(UsageBy::Root)).await?;
	let named: Vec<_> = report.items.iter().map(|row| (&*row.name, row.key.as_deref())).collect();
	assert_eq!(named, [(&*root.title, Some(&*root.key)), ("Bob's", Some(&*own.key))]);
	assert_eq!(report.counted_since, alice.get_workspace(id).await?.created_at);
	assert_eq!(alice.get_usage(id, &by(UsageBy::Department)).await?.items[0].name, "Research");

	// Pages of one, and one row by its id.
	let (mut paged, mut query) = (vec![], UsageQuery { limit: Some(1), ..by(UsageBy::Root) });
	loop {
		let page = alice.get_usage(id, &query).await?;
		assert!(page.items.len() <= 1);
		paged.extend(page.items);
		query.cursor = page.next_cursor;
		if query.cursor.is_none() {
			break;
		}
	}
	assert_eq!(paged, report.items);
	let one = UsageQuery { id: Some(own.id.to_string()), ..by(UsageBy::Root) };
	assert_eq!(alice.get_usage(id, &one).await?.items, report.items[1..]);
	assert_eq!(rows(alice, id, UsageQuery { id: Some(part.id.to_string()), ..by(UsageBy::Root) }).await?, [].into());
	guild.clean().await
}

/// Each work item counts its own runs and the asks about it, and what the root and its part count is what the row of
/// the root says.
#[tokio::test(flavor = "multi_thread")]
async fn a_work_item_says_how_many_of_its_runs_have_an_unknown_cost() -> Outcome {
	let guild = Guild::start(2).await?;
	let place = place(&guild).await?;
	let Place { office, bob, vera, root, part, own, runs, .. } = &place;
	let (id, alice) = (&office.workspace.id, &office.person);
	let counts = async || {
		let listed = alice.list_work_items(id, &WorkItemQuery::default()).await?.items;
		let mut counts = vec![];
		for item in [root, part, own] {
			let usage = alice.get_work_item(id, item.id.as_str()).await?.usage;
			assert_eq!(listed.iter().find(|one| one.id == item.id).ok_or("not listed")?.usage, usage);
			counts.push(usage.runs_of_unknown_cost.ok_or("it is not counted")?);
		}
		let of_roots = rows(alice, id, by(UsageBy::Root)).await?;
		assert_eq!(counts[0] + counts[1], of_roots[root.id.as_str()].1, "the root and its part");
		assert_eq!(counts[2], of_roots[own.id.as_str()].1);
		Outcome::Ok(counts)
	};
	let new = alice.create_work_item(id, &office.task(0), &random()).await?;
	assert_eq!(new.usage.runs_of_unknown_cost, Some(0), "nothing ran yet");
	assert_eq!(counts().await?, [1, 1, 1]);
	// Everyone who reads the work item reads it, also without the spend.
	for who in [bob, vera, &office.worker(1)] {
		let usage = who.get_work_item(id, part.id.as_str()).await?.usage;
		assert_eq!((usage.runs_of_unknown_cost, usage.spend_micros.is_some()), (Some(1), false));
	}

	// Tokens say nothing of the cost, and the first spend does.
	report(&office.worker(1), &runs[0], used(1, 2, 0)).await?;
	assert_eq!(counts().await?, [1, 1, 1]);
	for spend in [30, 50] {
		report(&office.worker(1), &runs[0], used(1, 2, spend)).await?;
		assert_eq!(counts().await?, [0, 1, 1]);
	}

	// A run that ends without a report stays counted, and the next one counts too.
	let (worker, no) =
		(office.worker(0), Release { reason: String::new(), counts: false, continuation: None, usage: None });
	worker.release_run(&runs[1], &no, &random()).await?;
	assert_eq!(counts().await?, [0, 1, 1]);
	let again = take_again(&worker, id, part).await?;
	assert_eq!(counts().await?, [0, 2, 1]);
	let result = Submission { summary: "Done".into(), output: None };
	let done = Submit { result, artifacts: vec![], model: None, usage: used(1, 1, 7), continuation: None };
	worker.submit_run(&again, &done, &random()).await?;
	assert_eq!(counts().await?, [0, 1, 1]);

	// An ask to an agent counts until it is answered with a spend. One to a person never does.
	let about = |to: Party| CreateAsk {
		to,
		text: "Why?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let answer =
		|spend| AnswerAsk { answer: Answer::Question { text: "So".into(), note: None }, usage: used(1, 1, spend) };
	let first = Party::Agent(office.agents[0].id.clone());
	let asks = [
		alice.create_ask(id, &own.id, &about(first.clone()), &random()).await?,
		alice.create_ask(id, &own.id, &about(first), &random()).await?,
	];
	assert_eq!(counts().await?, [0, 1, 3]);
	let person = Party::Member(office.workspace.escalation_contact.clone());
	bob.create_ask(id, &own.id, &about(person), &random()).await?;
	assert_eq!(counts().await?, [0, 1, 3]);
	worker.answer_ask(id, &asks[0].id, &answer(4), &random()).await?;
	assert_eq!(counts().await?, [0, 1, 2]);
	worker.answer_ask(id, &asks[1].id, &answer(0), &random()).await?;
	assert_eq!(counts().await?, [0, 1, 2], "nobody said what it cost");

	// A person's work costs nothing that somebody has to report.
	let mine = CreateWorkItem {
		assignee: Some(Assignee::Member(office.workspace.escalation_contact.clone())),
		..office.task(0)
	};
	let mine = alice.create_work_item(id, &mine, &random()).await?;
	alice.claim_work_item(id, &mine.id, &claim(None), &random()).await?;
	assert_eq!(alice.get_work_item(id, mine.id.as_str()).await?.usage.runs_of_unknown_cost, Some(0));
	guild.clean().await
}

/// An older version stores no such count, and drops it from a work item that it changes. Then nobody knows all of it
/// any more, whatever comes later.
#[tokio::test(flavor = "multi_thread")]
async fn a_work_item_of_an_older_version_is_never_counted() -> Outcome {
	let guild = Guild::start(2).await?;
	let Place { office, own, runs, .. } = place(&guild).await?;
	let (id, alice, worker) = (&office.workspace.id, &office.person, office.worker(1));
	let key = format!("{id}/{}", own.id);
	guild
		.edit("work_items", &key, |doc| {
			let usage = doc["item"]["usage"].as_object_mut().unwrap();
			assert_eq!(usage.remove("runs_of_unknown_cost"), Some(1.into()));
		})
		.await?;
	let usage = async || Outcome::Ok(alice.get_work_item(id, own.id.as_str()).await?.usage);
	assert_eq!(usage().await?.runs_of_unknown_cost, None);
	report(&worker, &runs[2], used(1, 1, 9)).await?;
	assert_eq!((usage().await?.runs_of_unknown_cost, usage().await?.spend_micros), (None, Some(9)));
	let no = Release { reason: String::new(), counts: false, continuation: None, usage: None };
	worker.release_run(&runs[2], &no, &random()).await?;
	take_again(&worker, id, &own).await?;
	assert_eq!(usage().await?.runs_of_unknown_cost, None);
	assert_eq!(rows(alice, id, by(UsageBy::Root)).await?[own.id.as_str()].1, 1, "the totals still know");
	guild.clean().await
}

/// What each page shows of the spend: the item, its runs and the rows of the totals.
async fn seen(place: &Place, who: &Client) -> Outcome<Vec<(&'static str, Option<u64>)>> {
	let id = &place.office.workspace.id;
	let [theirs, bobs] = [0, 1].map(|n| place.office.agents[n].id.to_string());
	let mut seen = vec![];
	let listed = who.list_work_items(id, &WorkItemQuery::default()).await?.items;
	for (name, item, held) in [
		("root", &place.root, &place.runs[0]),
		("part", &place.part, &place.runs[1]),
		("own", &place.own, &place.runs[2]),
	] {
		let read = who.get_work_item(id, item.id.as_str()).await?.usage;
		assert_eq!(listed.iter().find(|one| one.id == item.id).ok_or("not listed")?.usage, read);
		assert!(read.input_tokens > 0, "everyone sees the tokens");
		let run = who.get_run(id, &held.run_id).await?.usage;
		assert_eq!(who.list_runs(id, &item.id, &PageQuery::default()).await?.items[0].usage, run);
		assert!(run.input_tokens > 0);
		seen.extend([(name, read.spend_micros), ("its run", run.spend_micros)]);
	}
	let roots = rows(who, id, by(UsageBy::Root)).await?;
	let agents = rows(who, id, by(UsageBy::Agent)).await?;
	assert!(roots.values().chain(agents.values()).all(|row| row.0 > 0 && row.2 > 0), "everyone sees runs and tokens");
	seen.extend([
		("all of root", roots[place.root.id.as_str()].4),
		("all of own", roots[place.own.id.as_str()].4),
		("Alice's agent", agents[&theirs].4),
		("Bob's agent", agents[&bobs].4),
		("department", rows(who, id, by(UsageBy::Department)).await?[place.department.as_str()].4),
		("workspace", rows(who, id, by(UsageBy::Workspace)).await?[id.as_str()].4),
	]);
	Ok(seen)
}

/// The spend in the events, by the agent that held the run.
async fn told(place: &Place, who: &Client) -> Outcome<Vec<(usize, Option<u64>)>> {
	let id = &place.office.workspace.id;
	let place_of = |holder: &Party| {
		let is = |agent: &Agent| Party::Agent(agent.id.clone()) == *holder;
		place.office.agents.iter().position(is).unwrap()
	};
	let spend = |body: EventBody| match body {
		EventBody::WorkItemMoved(e) => e.run.map(|run| (place_of(&run.holder), run.usage.spend_micros)),
		EventBody::RunProgressedEvent(e) => Some((place_of(&e.run.holder), e.run.usage.spend_micros)),
		_ => None,
	};
	let slice = who.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
	let count = slice.items.len();
	let listed: Vec<_> = slice.items.into_iter().filter_map(|event| spend(event.body)).collect();
	let mut stream =
		who.stream_events(id, &StreamQuery { after: Some(Default::default()), ..Default::default() }).await?;
	let mut streamed = vec![];
	let mut heard = 0;
	while heard < count {
		match tokio::time::timeout(std::time::Duration::from_secs(10), stream.next()).await?? {
			Some(Heard::Event(Received::Known(event))) => {
				heard += 1;
				streamed.extend(spend(event.body));
			}
			Some(Heard::Alive) => {}
			other => return Err(format!("{other:?}").into()),
		}
	}
	assert_eq!(listed, streamed);
	Ok(listed)
}

#[tokio::test(flavor = "multi_thread")]
async fn only_owners_admins_and_the_owner_of_an_agent_see_what_it_cost() -> Outcome {
	let guild = Guild::start(1).await?;
	let place = place(&guild).await?;
	let (office, id) = (&place.office, &place.office.workspace.id);
	for (n, spend) in [(1, 50), (0, 7), (1, 9)].into_iter().enumerate().map(|(i, (n, spend))| ((n, i), spend)) {
		let beat = Heartbeat { usage: used(1, 2, spend), progress: Some("On my way".into()), ..Default::default() };
		let run = office.worker(n.0).heartbeat_run(&place.runs[n.1], &beat).await?;
		assert_eq!(run.usage.spend_micros, Some(spend), "whoever reported it knows it");
	}
	let all = seen(&place, &office.person).await?;
	let expected = |of: [Option<u64>; 12]| -> Vec<Option<u64>> { of.into() };
	let spends = |seen: Vec<(&str, Option<u64>)>| seen.into_iter().map(|(_, spend)| spend).collect::<Vec<_>>();
	let [some, none] = [Some, |_| None];
	assert_eq!(
		spends(all),
		expected([
			some(50),
			some(50),
			some(7),
			some(7),
			some(9),
			some(9),
			some(57),
			some(9),
			some(7),
			some(59),
			some(9),
			some(66)
		])
	);
	// The root's own spend is all of Bob's agent, and what is below it is not.
	assert_eq!(
		spends(seen(&place, &place.bob).await?),
		expected([
			some(50),
			some(50),
			none(7),
			none(7),
			some(9),
			some(9),
			none(57),
			some(9),
			none(7),
			some(59),
			some(9),
			none(66)
		])
	);
	assert_eq!(spends(seen(&place, &place.vera).await?), [None; 12]);

	let everything = told(&place, &office.person).await?;
	assert!(everything.iter().all(|(_, spend)| spend.is_some()) && everything.contains(&(0, Some(7))));
	let hide = |own: fn(usize) -> bool| {
		everything.iter().map(|(n, spend)| (*n, spend.filter(|_| own(*n)))).collect::<Vec<_>>()
	};
	assert_eq!(told(&place, &place.bob).await?, hide(|n| n == 1));
	assert_eq!(told(&place, &place.vera).await?, hide(|_| false));

	// An agent sees what it reported itself, and not what others did.
	let read = |n: usize, item: &WorkItem| {
		let (worker, item) = (office.worker(n), item.id.to_string());
		async move { Outcome::Ok(worker.get_work_item(id, &item).await?.usage.spend_micros) }
	};
	assert_eq!((read(1, &place.root).await?, read(1, &place.part).await?), (Some(50), None));

	// The rule looks at who owns the agent and has which role now.
	office.person.put_member(id, "vera", &PutMember::new("Vera", Role::Admin)).await?;
	assert_eq!(seen(&place, &place.vera).await?, seen(&place, &office.person).await?);
	assert_eq!(told(&place, &place.vera).await?, everything);

	assert_eq!(code(office.worker(1).get_usage(id, &by(UsageBy::Agent)).await), Some(ErrorCode::Forbidden));
	let stranger = client(&guild.url, "dev-person-mallory");
	assert_eq!(code(stranger.get_usage(id, &by(UsageBy::Agent)).await), Some(ErrorCode::NotFound));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_count_too_and_a_question_to_the_coordinator_is_in_no_root() -> Outcome {
	let guild = Guild::start(1).await?;
	let Place { office, bob, root, .. } = place(&guild).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let coordinator = office.agents[0].id.clone();
	let revision = alice.get_workspace(id).await?.revision;
	let appoint = UpdateWorkspace {
		coordinator: Some(Some(coordinator.clone())),
		coordinator_reads_all: true,
		..Default::default()
	};
	alice.update_workspace(id, revision, &appoint, &random()).await?;
	let before = rows(alice, id, by(UsageBy::Root)).await?;
	let mine = Party::Agent(coordinator.clone());
	let about_root = CreateAsk {
		to: mine,
		text: "Why?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let asks = [
		alice
			.ask_coordinator(
				id,
				&AskCoordinator { text: "How is it going?".into(), extensions: Default::default() },
				&random(),
			)
			.await?,
		alice.create_ask(id, &root.id, &about_root, &random()).await?,
	];
	let row = rows(alice, id, by(UsageBy::Agent)).await?[coordinator.as_str()];
	assert_eq!((row.0, row.1), (3, 3), "its run and two asks, and nobody knows their cost");
	for (ask, spend) in asks.iter().zip([5, 6]) {
		let answer =
			AnswerAsk { answer: Answer::Question { text: "Well".into(), note: None }, usage: used(1, 1, spend) };
		office.worker(0).answer_ask(id, &ask.id, &answer, &random()).await?;
	}
	assert_eq!(rows(alice, id, by(UsageBy::Agent)).await?[coordinator.as_str()], (3, 1, 2, 2, Some(11)));
	let after = rows(alice, id, by(UsageBy::Root)).await?;
	let (old, new) = (before[root.id.as_str()], after[root.id.as_str()]);
	assert_eq!((new.0 - old.0, new.2, new.4), (1, 1, Some(6)), "only the ask about it");
	assert_eq!(rows(alice, id, by(UsageBy::Workspace)).await?[id.as_str()].4, Some(11));
	// Bob's agent holds the root, and the answer was from Alice's.
	assert_eq!(bob.get_work_item(id, root.id.as_str()).await?.usage.spend_micros, None);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn no_number_grows_beyond_what_every_reader_can_hold() -> Outcome {
	let guild = Guild::start(1).await?;
	let Place { office, root, runs, .. } = place(&guild).await?;
	let (id, alice, worker) = (&office.workspace.id, &office.person, office.worker(1));
	let refused = report(&worker, &runs[0], used(1, HIGHEST + 1, 0)).await.unwrap_err();
	assert!(refused.to_string().starts_with("invalid_request (400): /usage"), "{refused}");
	let asked = CreateAsk {
		to: Party::Agent(office.agents[0].id.clone()),
		text: "Why?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let answered = async || {
		let ask = alice.create_ask(id, &root.id, &asked, &random()).await?.id;
		let answer = AnswerAsk { answer: Answer::Question { text: "So".into(), note: None }, usage: used(2, 1, 0) };
		office.worker(0).answer_ask(id, &ask, &answer, &random()).await?;
		let usage = alice.get_work_item(id, root.id.as_str()).await?.usage;
		Outcome::Ok((usage.input_tokens, usage.output_tokens))
	};
	assert_eq!(answered().await?, (2, 1));
	assert_eq!(report(&worker, &runs[0], used(HIGHEST, 7, 0)).await?.usage.input_tokens, HIGHEST);
	assert_eq!(alice.get_work_item(id, root.id.as_str()).await?.usage.input_tokens, HIGHEST);
	assert_eq!(answered().await?, (HIGHEST, 9));
	let row = rows(alice, id, by(UsageBy::Workspace)).await?[id.as_str()];
	assert_eq!((row.2, row.3), (HIGHEST, 9));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn days_are_added_up_over_months_and_old_ones_go() -> Outcome {
	let guild = Guild::start(1).await?;
	let Place { office, bob, root, runs, .. } = place(&guild).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	report(&office.worker(1), &runs[0], used(1, 2, 3)).await?;

	// The same month of use, as if it had been in others.
	let totals = guild.data().await?.collection::<Document>("totals");
	let now = guild.all("totals").await?.into_iter().find(|doc| doc["by"] == "root").ok_or("no total")?;
	let days = |days: &[i8]| {
		let amount =
			|spend: i8| serde_json::json!({ "runs": 1, "unknown": 0, "input": 1, "output": 1, "spend": spend });
		days.iter().map(|day| (day.to_string(), amount(*day))).collect::<serde_json::Map<_, _>>()
	};
	for (month, which) in
		[("2026-01", &[30, 31][..]), ("2026-02", &[1, 28]), ("2026-04", &[1]), ("2026-05", &[1, 2, 3])]
	{
		let mut body = now.clone();
		body["month"] = format!("{month}-01").into();
		body["days"] = days(which).into();
		let row = doc! {
			"_id": format!("{id}/root/{}/{month}", root.id), "b": body.to_string(),
			"i": { "month": format!("{id}/root/{month}") },
		};
		totals.insert_one(row).await?;
	}
	let between = |from: &str, to: &str| UsageQuery {
		from: Date(from.parse().unwrap()),
		to: Date(to.parse().unwrap()),
		..by(UsageBy::Root)
	};
	for (from, to, runs, spend) in [
		("2026-01-31", "2026-05-02", 6, 31 + 1 + 28 + 1 + 1 + 2),
		("2026-01-31", "2026-01-31", 1, 31),
		("2026-02-02", "2026-04-01", 2, 28 + 1),
	] {
		let row = rows(alice, id, between(from, to)).await?[root.id.as_str()];
		assert_eq!((row.0, row.4), (runs, Some(spend)), "{from} to {to}");
	}
	assert_eq!(rows(alice, id, between("2026-02-02", "2026-02-27")).await?, [].into(), "nothing on these days");
	for wrong in [between("2026-01-30", "2026-05-02"), between("2026-02-02", "2026-02-01")] {
		assert_eq!(code(alice.get_usage(id, &wrong).await), Some(ErrorCode::InvalidRequest));
	}

	// The database deletes each month 13 months after it ends.
	let stored = totals.find_one(doc! { "i.expires": { "$exists": true } }).await?.ok_or("nothing expires")?;
	let expires = stored.get_document("i")?.get_datetime("expires")?.timestamp_millis();
	let end = today().first_of_month().saturating_add(jiff::Span::new().months(14));
	assert_eq!(expires, jiff::tz::TimeZone::UTC.to_timestamp(end.at(0, 0, 0, 0))?.as_millisecond());

	// A version before the totals drops what it does not know. Counting starts again with the next use.
	guild.edit("workspaces", id.as_str(), |doc| drop(doc.as_object_mut().unwrap().remove("counted_since"))).await?;
	let key = format!("{id}/{}", root.id);
	guild.edit("work_items", &key, |doc| drop(doc.as_object_mut().unwrap().remove("spenders"))).await?;
	let moment = jiff::Timestamp::now();
	report(&office.worker(1), &runs[0], used(1, 2, 4)).await?;
	assert!(alice.get_usage(id, &by(UsageBy::Root)).await?.counted_since.0 >= moment);
	assert_eq!(alice.get_work_item(id, root.id.as_str()).await?.usage.spend_micros, Some(4));
	assert_eq!(bob.get_work_item(id, root.id.as_str()).await?.usage.spend_micros, None, "nobody knows whose it is");
	guild.clean().await
}

/// The spend of a root comes from the counts, which begin at some time and are kept for some time.
#[tokio::test(flavor = "multi_thread")]
async fn a_root_keeps_to_its_limit_whatever_the_counts_hold() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let totals = guild.data().await?.collection::<Document>("totals");
	let month = |ago: i32| today().first_of_month().saturating_sub(jiff::Span::new().months(ago));
	let first_day = |ago| jiff::tz::TimeZone::UTC.to_timestamp(month(ago).at(0, 0, 0, 0)).map(|time| time.to_string());
	let submit = Submit {
		result: Submission { summary: "It is done.".into(), output: None },
		artifacts: vec![],
		model: None,
		usage: None,
		continuation: None,
	};
	enum Past {
		SpentLastMonth,
		OlderThanTheCounts,
		NotCountedByAnOlderVersion,
	}
	for past in
		[None, Some(Past::SpentLastMonth), Some(Past::OlderThanTheCounts), Some(Past::NotCountedByAnOlderVersion)]
	{
		let mut root = CreateWorkItem { start: false, ..office.task(0) };
		root.limits.max_spend_micros_per_root = Some(100);
		let root = person.create_work_item(id, &root, &random()).await?;
		let part = CreateWorkItem { parent_id: Some(root.id.clone()), ..office.task(0) };
		let mut parts = vec![];
		for _ in 0..3 {
			parts.push(person.create_work_item(id, &part, &random()).await?);
		}
		let first = take(&worker, id, &parts[0]).await?;
		report(&worker, &first, used(1, 1, 60)).await?;
		worker.submit_run(&first, &submit, &random()).await?;

		let key = format!("{id}/{}", root.id);
		let made = async |ago| -> Outcome {
			let day = first_day(ago)?;
			guild.edit("work_items", &key, |doc| doc["item"]["created_at"] = day.clone().into()).await?;
			guild.edit("workspaces", id.as_str(), |doc| doc["counted_since"] = day.into()).await
		};
		let stored = guild.all("totals").await?;
		let mut count = stored.into_iter().find(|doc| doc["id"] == root.id.as_str()).ok_or("nothing is counted")?;
		if past.is_some() {
			let of_root = doc! { "_id": { "$regex": format!("^{id}/root/{}/", root.id) } };
			assert_eq!(totals.delete_many(of_root).await?.deleted_count, 1);
		}
		match past {
			None => {}
			Some(Past::SpentLastMonth) => {
				made(2).await?;
				let last = month(1).strftime("%Y-%m").to_string();
				count["month"] = format!("{last}-01").into();
				let row = doc! { "_id": format!("{id}/root/{}/{last}", root.id), "b": count.to_string(), "i": {} };
				totals.insert_one(row).await?;
			}
			Some(Past::OlderThanTheCounts) => made(20).await?,
			Some(Past::NotCountedByAnOlderVersion) => {
				let forget = |doc: &mut serde_json::Value| drop(doc.as_object_mut().unwrap().remove("counted_since"));
				guild.edit("workspaces", id.as_str(), forget).await?;
			}
		}

		let second = take(&worker, id, &parts[1]).await?;
		report(&worker, &second, used(1, 1, 39)).await?;
		let now = async |n: usize| person.get_work_item(id, parts[n].id.as_str()).await;
		assert_eq!((now(1).await?.status, now(2).await?.holds), (Status::Working, vec![]));
		report(&worker, &second, used(1, 1, 40)).await?;
		let stopped = now(1).await?;
		assert!(matches!(stopped.waiting_for, Some(WaitFor::Decision { .. })), "{:?}", stopped.waiting_for);
		assert_eq!(now(2).await?.holds, [Hold::Limit]);
	}
	guild.clean().await
}

fn stats(by: WorkStatsBy) -> WorkStatsQuery {
	WorkStatsQuery { by, from: None, to: None, all: Some(true), id: None, limit: None, cursor: None }
}

fn submit() -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

#[tokio::test(flavor = "multi_thread")]
async fn work_stats_count_only_leaves_and_use_the_department_at_closure() -> Outcome {
	let guild = Guild::start(2).await?;
	let place = place(&guild).await?;
	let office = &place.office;
	let (id, person) = (&office.workspace.id, &office.person);
	let agent = stats(WorkStatsBy::Agent);
	let department = stats(WorkStatsBy::Department);
	assert_eq!(code(office.worker(0).get_work_stats(id, &agent).await), Some(ErrorCode::Forbidden));
	assert_eq!(
		code(office.runtime.as_runtime(&office.runtime_id).get_work_stats(id, &agent).await),
		Some(ErrorCode::Forbidden)
	);
	assert!(person.get_work_stats(id, &agent).await?.items.is_empty());

	let [root, part, own] = &place.runs;
	office.worker(0).submit_run(part, &submit(), &random()).await?;
	office.worker(1).submit_run(root, &submit(), &random()).await?;
	office.worker(1).submit_run(own, &submit(), &random()).await?;
	let rows = person.get_work_stats(id, &agent).await?;
	let viewer = client(&guild.url, "dev-person-viewer");
	assert_eq!(code(viewer.get_work_stats(id, &agent).await), Some(ErrorCode::NotFound));
	person.put_member(id, "viewer", &PutMember::new("Viewer", Role::Viewer)).await?;
	assert_eq!(rows, viewer.get_work_stats(id, &agent).await?);
	assert_eq!(rows.items.len(), 2);
	for row in &rows.items {
		assert_eq!((row.completed, row.timed), (1, 1));
		assert_eq!(row.mean_ms, row.median_ms);
		assert!(!row.name.is_empty());
	}
	let first = person.get_work_stats(id, &WorkStatsQuery { limit: Some(1), ..agent.clone() }).await?;
	assert_eq!(first.items, rows.items[..1]);
	assert!(first.next_cursor.is_some());
	let next = WorkStatsQuery { cursor: first.next_cursor, limit: Some(1), ..agent.clone() };
	let last = person.get_work_stats(id, &next).await?;
	assert_eq!(last.items, rows.items[1..]);
	assert_eq!(last.next_cursor, None);
	let rows = person.get_work_stats(id, &department).await?.items;
	assert_eq!(rows.len(), 2);
	assert_eq!((&*rows[0].id, &*rows[0].name, rows[0].completed), (place.department.as_str(), "Research", 1));
	assert_eq!((&*rows[1].id, rows[1].completed), ("unattributed", 1));
	let only = WorkStatsQuery { id: Some(place.department.to_string()), ..department };
	assert_eq!(person.get_work_stats(id, &only).await?.items, rows[..1]);
	let scope = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkspaceRead]);
	person.put_connection(id, &office.runtime_id, &scope).await?;
	let runtime = office.runtime.as_runtime(&office.runtime_id);
	assert_eq!(runtime.get_work_stats(id, &only).await?.items, rows[..1]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_stats_keep_a_persons_work_separate_and_do_not_start_the_clock() -> Outcome {
	let guild = Guild::start(1).await?;
	let Place { office, .. } = place(&guild).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let assignee = Some(Assignee::Member(office.workspace.escalation_contact.clone()));
	let task = CreateWorkItem { assignee, ..office.task(0) };
	let item = person.create_work_item(id, &task, &random()).await?;
	let held = take(person, id, &item).await?;
	let done = person.submit_run(&held, &submit(), &random()).await?;
	assert_eq!(done.first_agent_started_at, None);
	let rows = person.get_work_stats(id, &stats(WorkStatsBy::Agent)).await?.items;
	assert_eq!(rows.len(), 1);
	let row = &rows[0];
	assert_eq!((&*row.id, row.completed, row.timed, row.mean_ms, row.median_ms), ("unattributed", 1, 0, None, None));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_stats_wait_for_writers_and_recover_an_older_writers_child_link() -> Outcome {
	let mut guild = Guild::with(1, vec![("GUILD_WORK_STATS", "false".into())]).await?;
	let Place { office, root, part, runs, .. } = place(&guild).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let query = stats(WorkStatsBy::Agent);
	let child = office.worker(0).submit_run(&runs[1], &submit(), &random()).await?;
	let parent = office.worker(1).submit_run(&runs[0], &submit(), &random()).await?;
	assert_eq!(code(person.get_work_stats(id, &query).await), Some(ErrorCode::Unavailable));

	guild.replicas[0].kill().await;
	let items = guild.data().await?.collection::<Document>("work_items");
	let root_key = format!("{id}/{}", root.id);
	let part_key = format!("{id}/{}", part.id);
	guild.edit("work_items", &root_key, |doc| doc["timing"]["has_children"] = false.into()).await?;
	let end = parent.closed_at.unwrap().0.as_millisecond();
	items.update_one(doc! { "_id": root_key }, doc! { "$set": { "i.closed_ms": end } }).await?;
	guild
		.edit("work_items", &part_key, |doc| {
			doc.as_object_mut().unwrap().remove("timing");
			doc["item"].as_object_mut().unwrap().remove("first_agent_started_at");
		})
		.await?;
	let old = doc! { "$set": { "i.v": 4_i64 }, "$unset": {
		"i.closed_ms": "", "i.started_ms": "", "i.credited": "", "i.closed_agent": "", "i.closed_department": "",
	} };
	items.update_one(doc! { "_id": &part_key }, old).await?;
	let mut held = items.client().start_session().await?;
	held.start_transaction().await?;
	items.update_one(doc! { "_id": part_key }, doc! { "$inc": { "held": 1 } }).session(&mut held).await?;
	guild.settings.clear();
	guild.add().await?;
	assert_eq!(code(person.get_work_stats(id, &query).await), Some(ErrorCode::Unavailable));
	held.abort_transaction().await?;
	let rows = until("the child link is back", 30, async || match person.get_work_stats(id, &query).await {
		Err(error) if error.code() == Some(ErrorCode::Unavailable) => Ok(None),
		result => Ok(Some(result?.items)),
	})
	.await?;
	assert_eq!(rows.len(), 1);
	assert_eq!((&*rows[0].id, rows[0].completed, rows[0].timed), (office.agents[0].id.as_str(), 1, 1));
	let credited = WorkStatsQuery { id: Some(rows[0].id.clone()), ..query };
	assert_eq!(person.get_work_stats(id, &credited).await?.items, rows);
	let department = WorkStatsQuery { id: Some("unattributed".into()), ..stats(WorkStatsBy::Department) };
	let by_department = person.get_work_stats(id, &department).await?.items;
	assert_eq!((by_department.len(), by_department[0].completed), (1, 1));
	let restored = person.get_work_item(id, part.id.as_str()).await?;
	assert_eq!(restored.first_agent_started_at, child.first_agent_started_at);
	guild.clean().await
}

/// Both replicas read the parent without timing and prepare their writes before either commits.
async fn child_during_backfill(child_first: bool) -> Outcome {
	async fn staged(line: &Line) -> Outcome {
		until("a transaction is writing work items", 15, async || {
			let ready = line.heard().iter().any(|q| q.what == "bulkWrite" && q.names("work_items"));
			Ok(ready.then_some(()))
		})
		.await
	}

	let url = |line: &Line| format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let writer = Line::listening(mongodb_port()).await?;
	let mut guild = Guild::start(0).await?;
	if child_first {
		// An older database can still store the body as plain text. Replacing it with itself changes nothing.
		guild.add().await?;
		guild.replicas[0].kill().await;
		guild.make_old().await?;
	}
	guild.settings.push(("GUILD_MONGODB_URL", url(&writer)));
	guild.add().await?;
	guild.settings.clear();
	let here = &guild.replicas.last().unwrap().url;
	let callers = [client(here, "dev-person-alice"), client(here, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let parent = office.assign(0).await?;
	let key = format!("{id}/{}", parent.id);
	let items = guild.data().await?.collection::<Document>("work_items");
	// Leave the first look for old documents to the second replica.
	writer.hold(Stall::With(b"i.v\0"));
	guild
		.edit("work_items", &key, |doc| {
			doc.as_object_mut().unwrap().remove("timing");
		})
		.await?;
	// Another write may already have stored this version's fields with timing still absent.
	let edit = UpdateWorkItem { title: Some("Parent".into()), ..Default::default() };
	let parent = person.update_work_item(id, &parent.id, parent.revision, &edit, &random()).await?;
	assert!(items.find_one(doc! { "_id": &key, "i.v": 4_i64 }).await?.is_some());

	let backfill = Line::listening(mongodb_port()).await?;
	backfill.hold(Stall::With(b"bulkWrite"));
	guild.settings.push(("GUILD_MONGODB_URL", url(&backfill)));
	guild.add().await?;
	guild.settings.clear();
	staged(&backfill).await?;
	let indexed = async || {
		until("the parent has timing", 30, async || {
			Ok(items.find_one(doc! { "_id": &key, "i.v": { "$gte": 5_i64 } }).await?)
		})
		.await
	};

	let part = CreateWorkItem { parent_id: Some(parent.id.clone()), ..office.task(0) };
	let request = random();
	let create = person.create_work_item(id, &part, &request);
	let child = if child_first {
		let child = create.await?;
		backfill.hold(Stall::Nothing);
		writer.hold(Stall::Nothing);
		indexed().await?;
		child
	} else {
		writer.heard();
		writer.hold(Stall::With(b"bulkWrite"));
		let release = async {
			staged(&writer).await?;
			backfill.hold(Stall::Nothing);
			indexed().await?;
			writer.hold(Stall::Nothing);
			Outcome::Ok(())
		};
		let (child, released) = tokio::join!(create, release);
		released?;
		child?
	};
	let all = guild.all("work_items").await?;
	assert_eq!(all.len(), 2);
	let stored = all.iter().find(|doc| doc["item"]["id"] == parent.id.as_str()).unwrap();
	assert_eq!(stored["timing"]["has_children"], true);
	assert_eq!(person.get_work_item(id, parent.id.as_str()).await?.revision, parent.revision);
	let worker = office.worker(0);
	for item in [&child, &parent] {
		let run = take(&worker, id, item).await?;
		worker.submit_run(&run, &submit(), &random()).await?;
	}
	let rows = person.get_work_stats(id, &stats(WorkStatsBy::Agent)).await?.items;
	assert_eq!(rows.len(), 1);
	assert_eq!(rows[0].completed, 1);
	let parent = items.find_one(doc! { "_id": &key }).await?.unwrap();
	for field in ["closed_ms", "closed_agent", "closed_department"] {
		assert!(!parent.get_document("i")?.contains_key(field));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_stats_when_the_child_commits_before_the_backfill() -> Outcome {
	child_during_backfill(true).await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_stats_when_the_backfill_commits_before_the_child() -> Outcome {
	child_during_backfill(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_stats_replace_a_failure_on_reopening_and_keep_the_start_even_after_expiry() -> Outcome {
	let guild = Guild::start(1).await?;
	let Place { office, part, runs, .. } = place(&guild).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let query = stats(WorkStatsBy::Agent);
	let start = person.get_run(id, &runs[1].run_id).await?.started_at;
	let key = format!("{id}/{}", runs[1].run_id);
	let past = start.0 - jiff::SignedDuration::from_secs(60);
	guild
		.edit_due(("runs", "i.lease"), &key, past, |doc| {
			doc["run"]["lease_expires_at"] = past.to_string().into();
		})
		.await?;
	until("the lease expires", 20, async || {
		Ok((person.get_run(id, &runs[1].run_id).await?.state == RunState::Expired).then_some(()))
	})
	.await?;
	let attempt = take_again(&worker, id, &part).await?;
	let failure = Failure { code: "failed".into(), message: "No result".into() };
	worker.fail_run(&attempt, &Fail { failure, retryable: false, usage: None }, &random()).await?;
	let failed = person.get_work_stats(id, &query).await?.items;
	assert_eq!(failed.len(), 1);
	assert_eq!((&*failed[0].id, failed[0].failed, failed[0].timed), (office.agents[0].id.as_str(), 1, 0));
	assert_eq!((failed[0].mean_ms, failed[0].median_ms), (None, None));
	let again = person.start_work_item(id, &part.id, &random()).await?;
	assert_eq!(again.first_agent_started_at, Some(start));
	assert!(person.get_work_stats(id, &query).await?.items.is_empty());
	let held = take_again(&worker, id, &part).await?;
	let done = worker.submit_run(&held, &submit(), &random()).await?;
	let elapsed = done.closed_at.unwrap().0.as_millisecond() - start.0.as_millisecond();
	let rows = person.get_work_stats(id, &query).await?.items;
	assert_eq!((rows[0].failed, rows[0].completed, rows[0].mean_ms), (0, 1, Some(elapsed as f64)));

	for outcome in [CloseAs::Canceled, CloseAs::Rejected] {
		let item = office.assign(0).await?;
		take(&worker, id, &item).await?;
		person.close_work_item(id, &item.id, &Close { outcome, reason: "Stop".into() }, &random()).await?;
	}
	let rows = person.get_work_stats(id, &query).await?.items;
	assert_eq!((rows[0].canceled, rows[0].rejected, rows[0].timed, rows[0].median_ms), (1, 1, 1, Some(elapsed as f64)));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_stats_read_only_search_fields_and_never_average_a_partial_range() -> Outcome {
	let guild = Guild::start(1).await?;
	let Place { office, .. } = place(&guild).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let items = guild.data().await?.collection::<Document>("work_items");
	let day = Date(jiff::civil::date(2026, 1, 31));
	let midnight = jiff::tz::TimeZone::UTC.to_timestamp(day.0.at(0, 0, 0, 0))?.as_millisecond();
	let agent = office.agents[0].id.as_str();
	let task = |n: i64| {
		let end = midnight
			+ match n {
				0 => -1,
				1 => 0,
				2 => 86_399_999,
				_ => 86_400_000,
			};
		doc! { "_id": format!("{id}/row{n}"), "i": {
			"workspace": id.as_str(), "status": "completed", "v": 5_i64, "credited": agent,
			"closed_ms": end, "started_ms": end - n,
			"closed_agent": format!("{id}/{agent}"), "closed_department": format!("{id}/unattributed"),
		}}
	};
	items.insert_many((0..5000).map(task)).await?;
	let query = stats(WorkStatsBy::Agent);
	let report = person.get_work_stats(id, &query).await?;
	assert_eq!(report.items.len(), 1);
	let row = &report.items[0];
	assert_eq!((row.completed, row.timed, row.mean_ms, row.median_ms), (5000, 5000, Some(2499.5), Some(2499.5)));
	let one = WorkStatsQuery { from: Some(day), to: Some(day), all: None, ..query.clone() };
	let rows = person.get_work_stats(id, &one).await?.items;
	assert_eq!((rows[0].timed, rows[0].median_ms), (2, Some(1.5)));
	for bad in [
		WorkStatsQuery { from: None, ..one.clone() },
		WorkStatsQuery { to: None, ..one.clone() },
		WorkStatsQuery { all: Some(true), ..one.clone() },
		WorkStatsQuery { to: Some(Date(day.0.yesterday()?)), ..one.clone() },
		WorkStatsQuery { limit: Some(201), ..one.clone() },
		WorkStatsQuery { limit: Some(0), ..one.clone() },
		WorkStatsQuery { cursor: Some("?".into()), ..one.clone() },
		WorkStatsQuery { by: WorkStatsBy::Department, id: Some(agent.into()), ..one.clone() },
	] {
		assert_eq!(code(person.get_work_stats(id, &bad).await), Some(ErrorCode::InvalidRequest));
	}
	items.insert_many((5000..10000).map(task)).await?;
	let rows = person.get_work_stats(id, &query).await?.items;
	assert_eq!(rows[0].timed, 10000);
	let mut extra = task(10000);
	extra.get_document_mut("i")?.remove("credited");
	extra.get_document_mut("i")?.insert("closed_agent", format!("{id}/unattributed"));
	items.insert_one(extra).await?;
	let page = WorkStatsQuery { limit: Some(1), ..query.clone() };
	assert_eq!(code(person.get_work_stats(id, &page).await), Some(ErrorCode::RangeTooLarge));
	let only = WorkStatsQuery { id: Some(agent.into()), ..query };
	assert_eq!(person.get_work_stats(id, &only).await?.items, rows);
	let missing = WorkStatsQuery { id: Some("unattributed".into()), ..only };
	let rows = person.get_work_stats(id, &missing).await?.items;
	assert_eq!((&*rows[0].id, rows[0].timed), ("unattributed", 1));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_stats_use_the_indexes_for_the_report() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let mut guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	guild.settings.clear();
	let Place { office, department, .. } = place(&guild).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let agent = office.agents[0].id.as_str();
	let data = guild.data().await?;
	let items = data.collection::<Document>("work_items");
	let day = Date(jiff::civil::date(2026, 1, 31));
	let midnight = jiff::tz::TimeZone::UTC.to_timestamp(day.0.at(0, 0, 0, 0))?.as_millisecond();
	// Each selection has one match on this day. Most work belongs to another agent and department.
	let task = |n: i64| {
		let (worker, team) = match n {
			0 | 1 => (agent, department.as_str()),
			2 => ("unattributed", "unattributed"),
			_ => (office.agents[1].id.as_str(), "dep_00000000000000000000000000"),
		};
		let mut fields = doc! {
			"workspace": id.as_str(), "status": "completed", "v": 5_i64, "closed_ms": midnight + n - 1,
			"closed_agent": format!("{id}/{worker}"), "closed_department": format!("{id}/{team}"),
		};
		if n != 2 {
			fields.insert("credited", worker);
			fields.insert("department", team);
		}
		doc! { "_id": format!("{id}/row{n}"), "i": fields }
	};
	items.insert_many((0..10_005).map(task)).await?;
	for (by, selected, index) in [
		(WorkStatsBy::Agent, None, "workspace"),
		(WorkStatsBy::Agent, Some(agent), "closed_agent"),
		(WorkStatsBy::Department, Some(department.as_str()), "closed_department"),
		(WorkStatsBy::Agent, Some("unattributed"), "closed_agent"),
		(WorkStatsBy::Department, Some("unattributed"), "closed_department"),
	] {
		let query = WorkStatsQuery {
			by,
			id: selected.map(str::to_owned),
			from: Some(day),
			to: Some(day),
			all: None,
			limit: None,
			cursor: None,
		};
		line.heard();
		let result = person.get_work_stats(id, &query).await;
		let expected = if let Some(selected) = selected {
			let rows = result?.items;
			assert_eq!(rows.len(), 1);
			assert_eq!((&*rows[0].id, rows[0].completed), (selected, 1));
			1
		} else {
			assert_eq!(code(result), Some(ErrorCode::RangeTooLarge));
			10_001
		};
		let request = line.heard().into_iter().find(|q| q.what == "find work_items" && q.limit == Some(10_001));
		let command = request.ok_or("no report query")?.command();
		let mut find = Document::new();
		for field in ["find", "filter", "projection", "limit", "hint", "sort"] {
			if let Some(value) = command.get(field) {
				find.insert(field, value.clone());
			}
		}
		let plan = data.run_command(doc! { "explain": find, "verbosity": "executionStats" }).await?;
		let stats = plan.get_document("executionStats")?;
		let number = |field| stats.get_i64(field).or_else(|_| stats.get_i32(field).map(i64::from));
		assert_eq!(number("nReturned")?, expected);
		assert_eq!(number("totalKeysExamined")?, expected, "{by:?} {selected:?}");
		assert!(number("totalDocsExamined")? <= expected, "{by:?} {selected:?}");
		let stages = stats.get_document("executionStages")?;
		assert!(stages.to_string().contains(&format!("i.{index}_1_i.closed_ms_1")), "{stages}");
	}
	guild.clean().await
}
