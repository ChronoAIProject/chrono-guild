//! The reads that show a whole workspace and a whole tree of work.

mod support;

use std::collections::BTreeSet;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*, common::*, error::ErrorCode, event::AskKind, ids::AgentId, lifecycle::Status, org::*, runtime::*,
		work::*,
	},
};
use support::*;

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 9).await
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn agent(office: &Office, n: usize) -> Party {
	Party::Agent(office.agents[n].id.clone())
}

async fn founded(office: &Office, name: &str, leader: Party, members: Vec<Party>) -> Outcome<Department> {
	let wanted = CreateDepartment {
		name: name.into(),
		description: String::new(),
		instructions: String::new(),
		leader: leads(&leader),
		members,
		roles: vec![],
		routing: Routing::Leader,
		max_concurrent_runs: Some(3),
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	Ok(office.person.create_department(&office.workspace.id, &wanted, &random()).await?)
}

async fn take(office: &Office, n: usize, item: &WorkItem) -> Result<Held, Error> {
	let id = &office.workspace.id;
	Ok(Held::from(&office.worker(n).claim_work_item(id, &item.id, &claim(None), &random()).await?))
}

fn page(limit: u32, cursor: Option<String>) -> AgentQuery {
	AgentQuery { limit: Some(limit), cursor, ..Default::default() }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_team_shows_departments_agents_and_what_they_do() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 4).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let contact = Party::Member(office.workspace.escalation_contact.clone());
	let research = founded(&office, "Research", agent(&office, 0), vec![agent(&office, 1)]).await?;
	let law = founded(&office, "Law", agent(&office, 1), vec![agent(&office, 0)]).await?;
	let law = guild.led_by_person(&office, &law, &contact).await?;
	let old = founded(&office, "Old", agent(&office, 0), vec![agent(&office, 1)]).await?;
	let archived = UpdateDepartment { state: Some(Lifecycle::Archived), ..Default::default() };
	person.update_department(id, &old.id, old.revision, &archived, &random()).await?;
	let gone = &office.agents[3];
	let wanted = PutAgent {
		name: gone.name.clone(),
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
	office.runtime.put_agent(id, &office.runtime_id, &gone.external_id, &wanted).await?;
	let item = office.assign(1).await?;
	let held = take(&office, 1, &item).await?;
	let routed = CreateWorkItem { assignee: Some(Assignee::from(research.id.clone())), ..office.task(0) };
	person.create_work_item(id, &routed, &random()).await?;

	let team = person.get_team(id, &AgentQuery::default()).await?;
	assert_eq!((team.next_cursor, team.partial, team.coordinator), (None, false, None));
	assert_eq!(team.as_of.get(), person.list_agents(id, &Default::default()).await?.as_of.unwrap().get());
	let [first, second] = &team.departments[..] else { return Err(format!("{:?}", team.departments).into()) };
	assert_eq!((&first.id, &first.leader, first.person), (&research.id, &Some(office.agents[0].id.clone()), false));
	assert_eq!((first.member_count, first.max_concurrent_runs), (2, 3));
	assert_eq!((&second.id, &second.leader, second.person, second.member_count), (&law.id, &None, true, 3));
	assert_eq!([&first.led_by, &second.led_by], [&Some(Leader::Agent(office.agents[0].id.clone())), &None]);
	let [leader, worker, idle] = &team.agents[..] else { return Err(format!("{:?}", team.agents).into()) };
	assert_eq!(
		(&leader.id, &leader.department_ids[..]),
		(&office.agents[0].id, &[research.id.clone(), law.id.clone()][..])
	);
	let asks = leader.asks.as_ref().ok_or("no asks")?;
	assert_eq!((asks.len(), asks[0].kind, asks[0].count), (1, AskKind::Routing, 1));
	assert_eq!((&worker.id, worker.department_count, worker.active_runs), (&office.agents[1].id, 2, 1));
	let work = worker.works_on.as_ref().ok_or("no work")?;
	assert_eq!((work.len(), &work[0].run_id, &work[0].key, &work[0].title), (1, &held.run_id, &item.key, &item.title));
	assert_eq!((&worker.runtime_id, &worker.runtime_name[..]), (&office.runtime_id, "Test"));
	assert_eq!((&worker.external_id[..], worker.connected, worker.enabled), ("w1", true, true));
	assert_eq!((&idle.works_on, &idle.asks), (&Some(vec![]), &Some(vec![])));

	// Pages of any size give the same rows in the same order.
	for limit in [1, 2, 3, 4] {
		let (mut departments, mut agents, mut cursor) = (vec![], vec![], None);
		loop {
			let next = person.get_team(id, &page(limit, cursor)).await?;
			assert!(next.departments.len() + next.agents.len() <= limit as usize);
			assert!(next.departments.is_empty() || agents.is_empty(), "a department comes after an agent");
			departments.extend(next.departments);
			agents.extend(next.agents);
			cursor = next.next_cursor;
			if cursor.is_none() {
				break;
			}
		}
		assert_eq!((&departments, &agents), (&team.departments, &team.agents), "with {limit} on a page");
	}
	let wrong = person.list_agents(id, &page(1, None)).await?.next_cursor;
	assert_eq!(code(person.get_team(id, &page(1, wrong)).await), Some(ErrorCode::InvalidRequest));

	// An agent sees who is here, and only its own work.
	let seen = office.worker(0).get_team(id, &AgentQuery::default()).await?;
	assert_eq!(seen.departments, team.departments);
	assert_eq!((&seen.agents[0], &seen.agents[1].works_on, &seen.agents[1].asks), (leader, &None, &None));
	assert_eq!(seen.agents[1].active_runs, 1);
	let outsider = client(&guild.url, "dev-person-olga");
	assert_eq!(code(outsider.get_team(id, &AgentQuery::default()).await), Some(ErrorCode::NotFound));
	guild.clean().await
}

async fn child(office: &Office, caller: &Client, change: impl FnOnce(&mut CreateWorkItem)) -> Result<WorkItem, Error> {
	let mut task = office.task(0);
	change(&mut task);
	caller.create_work_item(&office.workspace.id, &task, &random()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tree_shows_who_does_what_and_what_holds_it_up() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 4).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let root = office.assign(0).await?;
	let blocker =
		child(&office, person, |task| task.assignee = Some(Assignee::Agent(office.agents[3].id.clone()))).await?;
	let held = take(&office, 0, &root).await?;
	let planner = office.worker(0).during(&held);
	let part = |n: usize| {
		let (parent, to) = (root.id.clone(), office.agents[n].id.clone());
		move |task: &mut CreateWorkItem| {
			task.title = format!("Part {n}");
			task.parent_id = Some(parent);
			task.assignee = Some(Assignee::Agent(to));
		}
	};
	let first = child(&office, &planner, part(1)).await?;
	let second = child(&office, &planner, |task| {
		part(2)(task);
		task.blocked_by = vec![first.id.clone()];
	})
	.await?;
	person.put_blocker(id, &second.id, &blocker.id).await?;
	let below = take(&office, 1, &first).await?;
	let text = "Which colour?".to_owned();
	let ask = CreateAsk {
		to: agent(&office, 2),
		text,
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = office.worker(1).during(&below).create_ask(id, &first.id, &ask, &random()).await?;

	let tree = person.get_work_tree(id, second.id.as_str(), &PageQuery::default()).await?;
	assert_eq!((&tree.root_id, tree.left_out, tree.partial, &tree.next_cursor), (&root.id, 0, false, &None));
	let [top, one, two] = &tree.items[..] else { return Err(format!("{tree:?}").into()) };
	assert_eq!((&top.id, &top.parent_id, top.status), (&root.id, &None, Status::Working));
	assert_eq!((&one.id, &one.parent_id, &one.title[..]), (&first.id, &Some(root.id.clone()), "Part 1"));
	let run = one.last_run.as_ref().ok_or("no run")?;
	assert_eq!((&run.id, &run.holder, run.state), (&below.run_id, &agent(&office, 1), RunState::Active));
	assert_eq!((one.asks.len(), &one.asks[0].id, one.asks[0].kind), (1, &ask.id, AskKind::Question));
	assert_eq!((&one.asks[0].to, one.asks[0].pass_reason), (&agent(&office, 2), None));
	assert_eq!((&two.holds[..], &two.last_run), (&[Hold::Blocked][..], &None));
	assert_eq!(two.blocked_by.iter().collect::<BTreeSet<_>>(), BTreeSet::from([&first.id, &blocker.id]));
	let [outside] = &tree.outside[..] else { return Err(format!("{:?}", tree.outside).into()) };
	let known = (&outside.id, &outside.root_id, &outside.key, outside.status);
	assert_eq!(known, (&blocker.id, &Some(blocker.id.clone()), &Some(blocker.key.clone()), Some(Status::Queued)));
	let agents: BTreeSet<_> = tree.agents.iter().map(|agent| (&agent.external_id[..], &agent.runtime_id)).collect();
	assert_eq!(agents, ["w0", "w1", "w2"].map(|name| (name, &office.runtime_id)).into());

	let (mut items, mut cursor) = (vec![], None);
	loop {
		let next = person.get_work_tree(id, &root.key, &PageQuery { limit: Some(1), cursor }).await?;
		assert_eq!(next.items.len(), 1);
		items.extend(next.items);
		cursor = next.next_cursor;
		if cursor.is_none() {
			break;
		}
	}
	assert_eq!(items, tree.items);

	let pass = PassAsk { reason: PassReason::NoModel, note: None, usage: None };
	let passed = office.worker(2).pass_ask(id, &ask.id, ask.revision, &pass, &random()).await?;
	assert!(matches!(passed.to, Party::Member(_)), "{passed:?}");
	for reader in [person, &office.worker(1)] {
		let tree = reader.get_work_tree(id, &first.key, &PageQuery::default()).await?;
		let one = tree.items.iter().find(|item| item.id == first.id).ok_or("the part is missing")?;
		let [shown] = &one.asks[..] else { return Err(format!("{one:?}").into()) };
		assert_eq!((&shown.id, &shown.to, shown.pass_reason), (&ask.id, &passed.to, Some(pass.reason)));
	}

	// The last run stays after it ended.
	person.cancel_ask(id, &ask.id, &random()).await?;
	let release = Release { reason: "Busy".into(), counts: false, usage: None, continuation: None };
	office.worker(1).release_run(&below, &release, &random()).await?;
	let tree = person.get_work_tree(id, &first.key, &PageQuery::default()).await?;
	assert_eq!(tree.items[1].asks, []);
	assert_eq!(tree.items[1].last_run.as_ref().map(|run| &run.holder), Some(&agent(&office, 1)));
	let to = Assign { assignee: Some(Assignee::Agent(office.agents[1].id.clone())), note: String::new() };
	person.assign_work_item(id, &first.id, &to, &random()).await?;
	let again = take(&office, 1, &first).await?;
	assert_ne!(again.run_id, below.run_id);
	let tree = person.get_work_tree(id, &first.key, &PageQuery::default()).await?;
	let run = tree.items[1].last_run.as_ref().ok_or("no run")?;
	assert_eq!((&run.id, run.state), (&again.run_id, RunState::Active), "an older run is shown");

	// Whoever does one part sees that part. The holder of the whole sees the others too.
	let seen = office.worker(2).get_work_tree(id, &second.key, &PageQuery::default()).await?;
	assert!(seen.items.iter().any(|item| item.id == second.id) && seen.items.iter().all(|item| item.id != root.id));
	assert_eq!(seen.left_out as usize + seen.items.len(), 3);
	let [outside] = &seen.outside[..] else { return Err(format!("{:?}", seen.outside).into()) };
	assert_eq!((&outside.id, &outside.title, outside.status), (&blocker.id, &None, None));
	assert_eq!(office.worker(0).get_work_tree(id, &root.key, &PageQuery::default()).await?.left_out, 0);
	let hidden = office.worker(3).get_work_tree(id, &root.key, &PageQuery::default()).await;
	assert_eq!(code(hidden), Some(ErrorCode::NotFound));

	// Each part says whether it is over, so nobody has to know every status.
	assert!(tree.items.iter().all(|item| !item.closed) && tree.outside.iter().all(|other| !other.closed));
	let close = Close { outcome: CloseAs::Canceled, reason: "Enough".into() };
	for item in [&first.id, &blocker.id] {
		person.close_work_item(id, item, &close, &random()).await?;
	}
	let tree = person.get_work_tree(id, &root.key, &PageQuery::default()).await?;
	let closed: Vec<_> = tree.items.iter().filter(|item| item.closed).map(|item| &item.id).collect();
	assert_eq!((closed, tree.outside[0].closed), (vec![&first.id], true));
	let seen = office.worker(2).get_work_tree(id, &second.key, &PageQuery::default()).await?;
	let hidden = seen.outside.iter().find(|other| other.id == blocker.id).ok_or("the blocker is missing")?;
	assert_eq!((&hidden.title, hidden.status, hidden.closed), (&None, None, false), "it says more than its id");
	office.worker(0).release_run(&held, &release, &random()).await?;
	person.assign_work_item(id, &root.id, &Assign { assignee: root.assignee, note: String::new() }, &random()).await?;
	let briefing = office.worker(0).claim_work_item(id, &root.id, &claim(None), &random()).await?;
	let related: BTreeSet<_> = briefing.related.iter().map(|other| (&other.work_item_id, other.closed)).collect();
	assert_eq!(related, BTreeSet::from([(&first.id, true), (&second.id, false)]));
	guild.clean().await
}

/// Whoever reads a tree sees the same work items as someone who asks for each one alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_tree_shows_each_caller_what_they_may_read() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 3).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let runtime = async |name: &str, scopes: Vec<Scope>| {
		let (principal, delivery) = (Some(name.to_owned()), Delivery::Stream);
		let wanted = CreateRuntime { name: name.into(), principal, visibility: None, delivery, external_id: None };
		let runtime = person.create_runtime(&wanted, &random()).await?.runtime.id;
		person.put_connection(id, &runtime, &PutConnection::new(scopes)).await?;
		let caller = client(&guild.url, &format!("dev-service-{name}"));
		let agent = office.agents[0].clone();
		let wanted = PutAgent {
			name: name.into(),
			description: String::new(),
			model: None,
			owner: NewAgentOwner::Person("alice".into()),
			access: None,
			state: None,
			takes_work: None,
			scopes: None,
			max_concurrent_runs: Some(agent.max_concurrent_runs),
			capabilities: vec![],
			supports: vec![],
			skills: vec![],
			resources: vec![],
			extensions: Default::default(),
		};
		let agent = caller.put_agent(id, &runtime, "only", &wanted).await?.id;
		Outcome::Ok((caller.as_agent(&agent), caller.as_runtime(&runtime), agent))
	};
	let (theirs, their_runtime, their_agent) = runtime("hosted", vec![Scope::AgentsManage, Scope::WorkPerform]).await?;
	let all = vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkspaceRead];
	let (reader, _, _) = runtime("reader", all).await?;

	let make = async |parent: Option<&WorkItem>, to: Option<&AgentId>, blocked_by: &[&WorkItem]| {
		let blocked_by = blocked_by.iter().map(|item| item.id.clone()).collect();
		let (parent_id, assignee) = (parent.map(|item| item.id.clone()), to.cloned().map(Assignee::Agent));
		let task = CreateWorkItem { parent_id, assignee, blocked_by, start: to.is_some(), ..office.task(0) };
		person.create_work_item(id, &task, &random()).await
	};
	let [first, second, _] = &office.agents[..] else { return Err("three agents".into()) };
	let hold =
		async |worker: &Client, item: &WorkItem| worker.claim_work_item(id, &item.id, &claim(None), &random()).await;

	// Two trees that stand in the way of the third one. An agent holds one of them, and somebody else the other.
	let there = make(None, Some(&second.id), &[]).await?;
	hold(&office.worker(1), &there).await?;
	let part_there = make(Some(&there), None, &[]).await?;
	let theirs_there = make(None, Some(&their_agent), &[]).await?;
	hold(&theirs, &theirs_there).await?;
	let part_of_theirs = make(Some(&theirs_there), None, &[]).await?;
	let nobodys = make(None, None, &[]).await?;

	let root = make(None, None, &[]).await?;
	let mut tree = vec![root.clone()];
	for (worker, agent) in
		[(office.worker(0), &first.id), (office.worker(1), &second.id), (theirs.clone(), &their_agent)]
	{
		let whole = make(Some(&root), Some(agent), &[]).await?;
		let run = hold(&worker, &whole).await?;
		let part = make(Some(&whole), None, &[&part_there, &part_of_theirs]).await?;
		let below = make(Some(&part), None, &[&nobodys, &there]).await?;
		tree.extend([whole, part, below]);
		if agent == &second.id {
			let release = Release { reason: "Busy".into(), counts: false, usage: None, continuation: None };
			worker.release_run(&Held::from(&run), &release, &random()).await?;
		}
	}
	let elsewhere = [there, part_there, theirs_there, part_of_theirs, nobodys];

	let mut shown = vec![];
	for (who, caller) in [
		("the person", person.clone()),
		("an agent that holds a part", office.worker(0)),
		("an agent that gave its part back", office.worker(1)),
		("an agent without work", office.worker(2)),
		("the runtime of all three", office.runtime.as_runtime(&office.runtime_id)),
		("an agent of another runtime", theirs),
		("that runtime", their_runtime),
		("an agent that reads all", reader),
	] {
		let mut readable = BTreeSet::new();
		for item in tree.iter().chain(&elsewhere) {
			match caller.get_work_item(id, item.id.as_str()).await {
				Ok(item) => drop(readable.insert(item.id)),
				missing => assert_eq!(code(missing), Some(ErrorCode::NotFound), "{who}"),
			}
		}
		let wanted: Vec<_> = tree.iter().map(|item| &item.id).filter(|id| readable.contains(id)).collect();
		shown.push((wanted.len(), readable.len() - wanted.len()));
		let Some(entry) = wanted.first() else {
			assert_eq!(
				code(caller.get_work_tree(id, &root.key, &PageQuery::default()).await),
				Some(ErrorCode::NotFound)
			);
			continue;
		};
		for limit in [1, 3, 100] {
			let (mut items, mut left_out, mut cursor) = (vec![], 0, None);
			loop {
				let page = caller.get_work_tree(id, entry.as_str(), &PageQuery { limit: Some(limit), cursor }).await?;
				for blocker in page.outside {
					assert_eq!(blocker.title.is_some(), readable.contains(&blocker.id), "{who}: {blocker:?}");
				}
				items.extend(page.items.into_iter().map(|item| item.id));
				left_out += page.left_out as usize;
				cursor = page.next_cursor;
				if cursor.is_none() {
					break;
				}
			}
			assert_eq!(items.iter().collect::<Vec<_>>(), wanted, "{who}, {limit} at a time");
			assert_eq!(left_out, tree.len() - wanted.len(), "{who}");
		}
	}
	// How much of the tree and of what is elsewhere each of them can read.
	assert_eq!(shown, [(10, 5), (2, 0), (1, 2), (0, 0), (3, 2), (2, 2), (2, 2), (10, 5)]);
	guild.clean().await
}
