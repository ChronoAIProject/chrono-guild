//! Departments and projects, and who in a department gets its work.

mod support;

use futures_util::future::join_all;
use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::*,
		error::ErrorCode,
		event::EventBody,
		inbox::{AuditOutcome, InboxQuery, InboxReason},
		lifecycle::Status,
		operation::EventQuery,
		org::*,
		runtime::*,
		work::*,
	},
};
use serde_json::{Value, json};
use support::*;

async fn open(guild: &Guild, agents: usize, at_once: u32) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, at_once).await
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn agent(office: &Office, n: usize) -> Party {
	Party::Agent(office.agents[n].id.clone())
}

fn team(name: &str, members: Vec<Party>) -> CreateDepartment {
	CreateDepartment {
		name: name.into(),
		description: String::new(),
		instructions: "Cite every source".into(),
		leader: leads(members.iter().find(|m| matches!(m, Party::Agent(_))).unwrap()),
		members,
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	}
}

fn plan(name: &str, address: &str) -> CreateProject {
	CreateProject {
		name: name.into(),
		description: String::new(),
		lead: None,
		resources: vec![link(address)],
		extensions: Default::default(),
	}
}

fn link(address: &str) -> ResourceRef {
	serde_json::from_value(serde_json::json!({ "kind": "document", "uri": address, "name": address })).unwrap()
}

/// Sends what the client cannot say. Returns the status and the field that is wrong.
async fn wrong(
	guild: &Guild,
	method: reqwest::Method,
	place: &str,
	revision: Revision,
	body: &Value,
) -> Outcome<(u16, String)> {
	let request = reqwest::Client::new().request(method, format!("{}/v1/{place}", guild.url));
	let request = request.bearer_auth("dev-person-alice").header("idempotency-key", random());
	let request = request.header("content-type", "application/json").body(body.to_string());
	let answer = request.header("if-match", format!("\"{}\"", revision.0)).send().await?;
	let status = answer.status().as_u16();
	let problem: Value = serde_json::from_str(&answer.text().await?)?;
	Ok((status, problem["errors"][0]["field"].as_str().unwrap_or_default().to_owned()))
}

async fn founded(office: &Office, wanted: &CreateDepartment) -> Outcome<Department> {
	Ok(office.person.create_department(&office.workspace.id, wanted, &random()).await?)
}

async fn create(office: &Office, caller: &Client, change: impl FnOnce(&mut CreateWorkItem)) -> Result<WorkItem, Error> {
	let mut task = office.task(0);
	task.assignee = None;
	change(&mut task);
	caller.create_work_item(&office.workspace.id, &task, &random()).await
}

fn given(department: &Department) -> Option<Assignee> {
	Some(Assignee::from(department.id.clone()))
}

async fn work_for(office: &Office, department: &Department) -> Outcome<WorkItem> {
	Ok(create(office, &office.person, |task| task.assignee = given(department)).await?)
}

async fn take(office: &Office, agent: usize, item: &WorkItem) -> Result<Briefing, Error> {
	office.worker(agent).claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await
}

async fn done(office: &Office, agent: usize, briefing: &Briefing) -> Result<WorkItem, Error> {
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	office.worker(agent).submit_run(&Held::from(briefing), &submit, &random()).await
}

async fn read(office: &Office, item: &WorkItem) -> Outcome<WorkItem> {
	Ok(office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?)
}

/// Whom each offer of this work item went to.
async fn offers(office: &Office, item: &WorkItem) -> Outcome<Vec<Vec<Party>>> {
	let query = EventQuery { limit: Some(200), ..Default::default() };
	let events = office.person.list_events(&office.workspace.id, &query).await?.items;
	Ok(events
		.into_iter()
		.filter_map(|event| match event.body {
			EventBody::WorkItemOffered(offer) if offer.work_item.id == item.id => Some(offer.candidates),
			_ => None,
		})
		.collect())
}

async fn stopped(office: &Office, item: &WorkItem) -> Outcome<StopReason> {
	let item = read(office, item).await?;
	let Some(WaitFor::Decision { ask_id }) = &item.waiting_for else { return Err(format!("{item:?}").into()) };
	match office.person.get_ask(&office.workspace.id, ask_id).await?.body {
		AskBody::Decision { reason, .. } => Ok(reason),
		other => Err(format!("{other:?}").into()),
	}
}

async fn register(office: &Office, name: &str, owner: &str, change: impl FnOnce(&mut PutAgent)) -> Outcome<Agent> {
	let mut wanted = PutAgent {
		name: name.into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person(owner.into()),
		access: None,
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(1),
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	change(&mut wanted);
	Ok(office.runtime.put_agent(&office.workspace.id, &office.runtime_id, name, &wanted).await?)
}

#[tokio::test(flavor = "multi_thread")]
async fn admins_run_departments_and_members_run_projects() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let member = PutMember::new("Bob", Role::Member);
	let bob_id = Party::Member(alice.put_member(id, "bob", &member).await?.id);
	let viewer = PutMember::new("Vera", Role::Viewer);
	let vera_id = Party::Member(alice.put_member(id, "vera", &viewer).await?.id);
	let (bob, vera) = (client(&guild.url, "dev-person-bob"), client(&guild.url, "dev-person-vera"));

	// Two replicas get the same name at once, and one wins.
	let wanted = team("Research", vec![agent(&office, 1), agent(&office, 0), agent(&office, 1), bob_id.clone()]);
	let both = join_all([0, 1].map(|_| async {
		loop {
			match alice.create_department(id, &wanted, &random()).await {
				Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
				done => return done,
			}
		}
	}))
	.await;
	let (mut made, refused): (Vec<_>, Vec<_>) = both.into_iter().partition(Result::is_ok);
	assert_eq!((made.len(), refused.len()), (1, 1));
	assert!(refused.into_iter().all(|outcome| code(outcome) == Some(ErrorCode::AlreadyExists)));
	let research = made.remove(0)?;
	assert_eq!(research.members, [agent(&office, 1), agent(&office, 0), bob_id.clone()]);
	assert_eq!((research.max_concurrent_runs, research.state), (10, Lifecycle::Active));
	assert_eq!(bob.get_department(id, &research.id).await?, research);
	assert_eq!(
		office.worker(0).list_departments(id, &Default::default()).await?.items,
		std::slice::from_ref(&research)
	);

	let sales = team("Sales", vec![agent(&office, 0)]);
	assert_eq!(code(bob.create_department(id, &sales, &random()).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(office.worker(0).create_department(id, &sales, &random()).await), Some(ErrorCode::PersonRequired));
	let watched = team("Watched", vec![agent(&office, 0), vera_id]);
	assert_eq!(code(alice.create_department(id, &watched, &random()).await), Some(ErrorCode::InvalidRequest));
	let mut by_bob = json!(sales);
	by_bob["leader"] = json!(bob_id);
	let places = format!("workspaces/{id}/departments");
	let by_bob = wrong(&guild, reqwest::Method::POST, &places, Revision(1), &by_bob).await?;
	assert_eq!(by_bob, (400, "/leader".into()));
	let sales = founded(&office, &sales).await?;

	let change = |change: UpdateDepartment, revision: Revision| {
		let (alice, research) = (alice.clone(), research.id.clone());
		async move { alice.update_department(id, &research, revision, &change, &random()).await }
	};
	let taken = UpdateDepartment { name: Some("Sales".into()), ..Default::default() };
	assert_eq!(code(change(taken, research.revision).await), Some(ErrorCode::AlreadyExists));
	let to_bob = json!({ "leader": bob_id });
	let place = format!("{places}/{}", research.id);
	let to_bob = wrong(&guild, reqwest::Method::PATCH, &place, research.revision, &to_bob).await?;
	assert_eq!(to_bob, (400, "/leader".into()));
	let leader = UpdateDepartment { leader: Some(leads(&agent(&office, 0))), ..Default::default() };
	let led = change(leader.clone(), research.revision).await?;
	assert_eq!(led.members, [agent(&office, 0), agent(&office, 1), bob_id.clone()]);
	assert_eq!(code(change(leader.clone(), research.revision).await), Some(ErrorCode::RevisionMismatch));
	assert_eq!(change(leader, led.revision).await?.revision, led.revision);
	let state = |state| UpdateDepartment { state: Some(state), ..Default::default() };
	let archived = change(state(Lifecycle::Archived), led.revision).await?;
	let quiet = UpdateDepartment { description: Some("Quiet".into()), ..Default::default() };
	assert_eq!(code(change(quiet, archived.revision).await), Some(ErrorCode::InvalidState));
	let new_work = create(&office, alice, |task| task.assignee = given(&research)).await;
	assert_eq!(code(new_work), Some(ErrorCode::InvalidRequest));
	let filed = create(&office, alice, |task| task.department_id = Some(research.id.clone())).await;
	assert_eq!(code(filed), Some(ErrorCode::InvalidRequest));
	change(state(Lifecycle::Active), archived.revision).await?;
	work_for(&office, &research).await?;
	let two = create(&office, alice, |task| {
		(task.assignee, task.department_id) = (given(&research), Some(sales.id.clone()));
	});
	assert_eq!(code(two.await), Some(ErrorCode::InvalidRequest));

	let audit = alice.list_audit(id, &PageQuery::default()).await?.items;
	let changed = audit.iter().find(|r| r.fields == ["leader", "members"]).ok_or("the change is not on record")?;
	assert_eq!((changed.target.as_str(), changed.outcome), (research.id.as_str(), AuditOutcome::Allowed));

	// Projects belong to everyone who works.
	let launch = bob.create_project(id, &plan("Launch", "https://example.com/a"), &random()).await?;
	assert_eq!(
		code(bob.create_project(id, &plan("Launch", "https://example.com/b"), &random()).await),
		Some(ErrorCode::AlreadyExists)
	);
	assert_eq!(
		code(vera.create_project(id, &plan("Other", "https://example.com/b"), &random()).await),
		Some(ErrorCode::Forbidden)
	);
	let secret = plan("Secret", "https://user:password@example.com/");
	assert_eq!(code(bob.create_project(id, &secret, &random()).await), Some(ErrorCode::InvalidRequest));
	assert_eq!(vera.list_projects(id, &PageQuery::default()).await?.items, std::slice::from_ref(&launch));
	let lead = UpdateProject { lead: Some(Some(agent(&office, 0))), ..Default::default() };
	let refused = office.worker(0).update_project(id, &launch.id, launch.revision, &lead, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::Forbidden));
	let led = bob.update_project(id, &launch.id, launch.revision, &lead, &random()).await?;
	assert_eq!(led.lead, Some(agent(&office, 0)));
	let nobody = UpdateProject { lead: Some(None), state: Some(Lifecycle::Archived), ..Default::default() };
	assert_eq!(bob.update_project(id, &launch.id, led.revision, &nobody, &random()).await?.lead, None);
	let late = create(&office, alice, |task| task.project_id = Some(launch.id.clone())).await;
	assert_eq!(code(late), Some(ErrorCode::InvalidRequest));

	let query = EventQuery { limit: Some(200), ..Default::default() };
	let events = alice.list_events(id, &query).await?.items;
	let count = |kind: fn(&EventBody) -> bool| events.iter().filter(|event| kind(&event.body)).count();
	assert_eq!(count(|body| matches!(body, EventBody::DepartmentCreated(_))), 2);
	assert_eq!(count(|body| matches!(body, EventBody::DepartmentUpdated(_))), 3);
	assert_eq!(count(|body| matches!(body, EventBody::ProjectCreated(_))), 1);
	assert_eq!(count(|body| matches!(body, EventBody::ProjectUpdated(_))), 2);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_claim_wins_and_the_next_worker_goes_on() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let project = alice.create_project(id, &plan("Launch", "https://example.com/shared"), &random()).await?;
	let research = founded(&office, &team("Research", (0..3).map(|n| agent(&office, n)).collect())).await?;
	let item = create(&office, alice, |task| {
		(task.assignee, task.project_id) = (given(&research), Some(project.id.clone()));
	})
	.await?;
	assert_eq!((&item.department_id, item.holds.len()), (&Some(research.id.clone()), 0));
	assert_eq!(offers(&office, &item).await?, [[agent(&office, 0), agent(&office, 1), agent(&office, 2)]]);

	let claims = join_all((0..3).map(|n| {
		let (office, item) = (&office, &item);
		async move {
			loop {
				match take(office, n, item).await {
					Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
					done => return done,
				}
			}
		}
	}))
	.await;
	let winner = claims.iter().position(Result::is_ok).ok_or("nobody got it")?;
	let mut briefing = None;
	for outcome in claims {
		match outcome {
			Ok(run) => assert!(briefing.replace(run).is_none(), "two hold it"),
			Err(error) => assert_eq!(error.code(), Some(ErrorCode::NotClaimable)),
		}
	}
	let briefing = briefing.ok_or("nobody got it")?;
	assert_eq!(briefing.department.as_ref().map(|d| &*d.instructions), Some("Cite every source"));
	assert_eq!(briefing.inherited_resources, [link("https://example.com/shared")]);

	// A part of the work gets what the whole has.
	let next = (winner + 1) % 3;
	let holding = office.worker(winner).during(&Held::from(&briefing));
	let part = create(&office, &holding, |task| {
		task.parent_id = Some(item.id.clone());
		task.assignee = Some(Assignee::Agent(office.agents[next].id.clone()));
	})
	.await?;
	let below = take(&office, next, &part).await?;
	assert_eq!((&below.department, &below.inherited_resources[..]), (&None, &[link("https://example.com/shared")][..]));
	done(&office, next, &below).await?;

	// The holder is archived. The work stays with the department and goes to someone else there.
	register(&office, &format!("w{winner}"), "alice", |agent| agent.state = Some(AgentState::Archived)).await?;
	let back = read(&office, &item).await?;
	assert_eq!((back.status, &back.assignee, back.returns), (Status::Queued, &given(&research), 1));
	until("the next offer", 30, async || Ok(read(&office, &item).await?.holds.is_empty().then_some(()))).await?;
	let last = offers(&office, &item).await?.pop().ok_or("no offer")?;
	assert_eq!((last.len(), last.contains(&agent(&office, winner))), (2, false));
	let briefing = take(&office, next, &item).await?;
	assert_eq!(done(&office, next, &briefing).await?.status, Status::Completed);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_department_has_room_for_so_many_runs() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3, 9).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let wanted = CreateDepartment {
		max_concurrent_runs: Some(1),
		..team("Research", vec![agent(&office, 0), agent(&office, 1)])
	};
	let research = founded(&office, &wanted).await?;
	let (first, second) = (work_for(&office, &research).await?, work_for(&office, &research).await?);
	// Work that names its agent takes a place in the department too.
	let direct = create(&office, alice, |task| {
		task.assignee = Some(Assignee::Agent(office.agents[2].id.clone()));
		task.department_id = Some(research.id.clone());
	})
	.await?;

	let claims = join_all([(0, &first), (1, &second), (2, &direct)].map(|(n, item)| {
		let office = &office;
		async move {
			loop {
				match take(office, n, item).await {
					Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
					done => return (n, done),
				}
			}
		}
	}))
	.await;
	let mut held: Vec<_> = claims.into_iter().filter_map(|(n, claim)| Some((n, claim.ok()?))).collect();
	assert_eq!(held.len(), 1, "one place, and {} runs", held.len());
	let (holder, briefing) = held.remove(0);
	for item in [&first, &second, &direct] {
		let item = read(&office, item).await?;
		if item.id != briefing.work_item.id {
			assert_eq!((item.status, &item.holds[..]), (Status::Queued, &[Hold::Capacity][..]));
		}
	}
	done(&office, holder, &briefing).await?;
	for item in [&first, &second, &direct].into_iter().filter(|item| item.id != briefing.work_item.id) {
		assert_eq!(read(&office, item).await?.holds, []);
	}

	// A new limit counts at once, and so does work that moves away.
	let third = work_for(&office, &research).await?;
	take(&office, 0, &third).await?;
	let waiting = work_for(&office, &research).await?;
	assert_eq!(waiting.holds, [Hold::Capacity]);
	let two = UpdateDepartment { max_concurrent_runs: Some(2), ..Default::default() };
	let research = alice.update_department(id, &research.id, research.revision, &two, &random()).await?;
	assert_eq!(read(&office, &waiting).await?.holds, []);
	let one = UpdateDepartment { max_concurrent_runs: Some(1), ..Default::default() };
	alice.update_department(id, &research.id, research.revision, &one, &random()).await?;
	assert_eq!(read(&office, &waiting).await?.holds, [Hold::Capacity]);
	let other = founded(&office, &team("Other", vec![agent(&office, 2)])).await?;
	let to = Assign { assignee: given(&other), note: String::new() };
	let moved = alice.assign_work_item(id, &third.id, &to, &random()).await?;
	assert_eq!(moved.department_id, Some(other.id));
	assert_eq!(read(&office, &waiting).await?.holds, []);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_department_offers_work_only_to_those_who_may_do_it() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let member = PutMember::new("Bob", Role::Member);
	let bob_id = Party::Member(alice.put_member(id, "bob", &member).await?.id);
	let bob = client(&guild.url, "dev-person-bob");
	let mine = [agent(&office, 0), agent(&office, 1)];
	// Only the owner of a private runtime can have agents there, so this one is Bob's.
	let wanted = CreateRuntime {
		name: "Bob's".into(),
		principal: Some("svc".into()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let runtime = bob.create_runtime(&wanted, &random()).await?.runtime;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
	alice.put_connection(id, &runtime.id, &scopes).await?;
	let private = PutAgent {
		name: "private".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("bob".into()),
		access: Some(AgentAccess::Owner),
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(1),
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	let his = office.runtime.put_agent(id, &runtime.id, "private", &private).await?;
	let his_id = Party::Agent(his.id.clone());
	let everyone = vec![mine[0].clone(), mine[1].clone(), his_id.clone()];
	let research = founded(&office, &team("Research", everyone)).await?;

	// Alice's work never reaches Bob's private agent, and his never reaches hers.
	let hers = work_for(&office, &research).await?;
	assert_eq!(offers(&office, &hers).await?, std::slice::from_ref(&mine));
	let as_his = office.runtime.as_agent(&his.id);
	assert_eq!(code(as_his.claim_work_item(id, &hers.id, &claim(None), &random()).await), Some(ErrorCode::NotFound));
	let bobs = create(&office, &bob, |task| task.assignee = given(&research)).await?;
	assert_eq!(offers(&office, &bobs).await?, [[his_id.clone()]]);
	// Whoever gives work on counts too. Bob asked for it, and Alice sends it to the department.
	let to = Assign { assignee: given(&research), note: String::new() };
	let stuck = alice.assign_work_item(id, &bobs.id, &to, &random()).await?;
	assert_eq!((stuck.status, &stuck.holds[..]), (Status::Queued, &[Hold::Capacity][..]));
	let open = PutAgent { access: Some(AgentAccess::Workspace), ..private.clone() };
	office.runtime.put_agent(id, &runtime.id, "private", &open).await?;
	assert_eq!(offers(&office, &bobs).await?.last(), Some(&vec![his_id.clone()]));
	assert_eq!(offers(&office, &hers).await?.last().map(Vec::len), Some(3));

	// Someone who can no longer take it does not make the others hear of it again.
	let before = offers(&office, &hers).await?.len();
	let small = office.assign(1).await?;
	let busy = take(&office, 1, &small).await?;
	assert_eq!(offers(&office, &hers).await?.len(), before);
	assert_eq!(code(take(&office, 1, &hers).await), Some(ErrorCode::NotClaimable));
	done(&office, 1, &busy).await?;
	assert_eq!(offers(&office, &hers).await?.len(), before + 1);

	// Nobody is offered what they are named to review, or a part of it.
	let by = |reviewer: &Party| ReviewPolicy::Reviewer { reviewer: reviewer.clone() };
	let whole = create(&office, alice, |task| {
		(task.assignee, task.review) = (given(&research), by(&mine[1]));
	})
	.await?;
	assert_eq!(offers(&office, &whole).await?, [[mine[0].clone(), his_id.clone()]]);
	let part = create(&office, alice, |task| {
		(task.assignee, task.parent_id) = (given(&research), Some(whole.id.clone()));
	})
	.await?;
	assert_eq!(offers(&office, &part).await?, [[mine[0].clone(), his_id.clone()]]);
	let now = read(&office, &whole).await?.revision;
	let review = UpdateWorkItem { review: Some(by(&mine[0])), ..Default::default() };
	alice.update_work_item(id, &whole.id, now, &review, &random()).await?;
	assert_eq!(offers(&office, &part).await?.last(), Some(&vec![mine[1].clone(), his_id.clone()]));
	assert_eq!(code(take(&office, 0, &part).await), Some(ErrorCode::NotClaimable));

	// A person in the department can take work too, until they may only look on.
	office.runtime.put_agent(id, &runtime.id, "private", &private).await?;
	let people = founded(&office, &team("People", vec![bob_id.clone(), his_id.clone()])).await?;
	let open = work_for(&office, &people).await?;
	assert_eq!(offers(&office, &open).await?, [[bob_id.clone()]]);
	let viewer = PutMember::new("Bob", Role::Viewer);
	alice.put_member(id, "bob", &viewer).await?;
	assert_eq!(read(&office, &open).await?.holds, [Hold::Capacity]);
	alice.put_member(id, "bob", &member).await?;
	bob.claim_work_item(id, &open.id, &claim(None), &random()).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_that_a_department_cannot_do_reaches_a_person() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let research = founded(&office, &team("Research", vec![agent(&office, 0)])).await?;
	let paused = |state| move |agent: &mut PutAgent| agent.state = Some(state);
	register(&office, "w0", "alice", paused(AgentState::Paused)).await?;
	let item = work_for(&office, &research).await?;
	assert_eq!(item.holds, [Hold::Capacity]);
	// As if an hour and a half had passed.
	guild
		.edit("work_items", &format!("{id}/{}", item.id), |doc| {
			let since = doc["offered_since_ms"].as_i64().expect("the time runs");
			doc["offered_since_ms"] = (since - 5_400_000).into();
		})
		.await?;
	register(&office, "w0", "alice", |agent| {
		agent.state = Some(AgentState::Paused);
		agent.description = "Still away".into();
	})
	.await?;
	// Its leader is the agent that is away, so the escalation contact must find someone.
	assert_eq!(read(&office, &item).await?.holds, [Hold::Unrouted]);
	let query = AskQuery { work_item_id: Some(item.id.clone()), ..Default::default() };
	let asks = alice.list_asks(id, &query).await?.items;
	assert_eq!((asks.len(), &asks[0].to), (1, &Party::Member(office.workspace.escalation_contact.clone())));
	assert_eq!(asks[0].body, AskBody::Routing { declined_reason: None, unclaimed: true });

	// While its agents are only busy, the time does not run.
	register(&office, "w0", "alice", paused(AgentState::Active)).await?;
	let running = work_for(&office, &research).await?;
	take(&office, 0, &running).await?;
	let next = work_for(&office, &research).await?;
	let docs = guild.all("work_items").await?;
	let stored = docs.iter().find(|doc| doc["item"]["id"] == next.id.as_str()).ok_or("it is not stored")?;
	assert!(stored["offered_since_ms"].is_null() && stored["wake_ms"].is_null(), "{stored}");

	// An archived department takes nothing new. What runs goes on.
	let archive = UpdateDepartment { state: Some(Lifecycle::Archived), ..Default::default() };
	alice.update_department(id, &research.id, research.revision, &archive, &random()).await?;
	assert_eq!(stopped(&office, &next).await?, StopReason::AssigneeGone);
	assert_eq!(read(&office, &running).await?.status, Status::Working);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_originator_hears_once_that_no_person_took_the_work_of_a_department() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let role = PutMember::new("Bob", Role::Member);
	let member = alice.put_member(id, "bob", &role).await?;
	let him = Party::Member(member.id.clone());
	let bob = client(&guild.url, "dev-person-bob");
	let state = |state| move |agent: &mut PutAgent| agent.state = Some(state);
	register(&office, "w0", "alice", state(AgentState::Paused)).await?;
	let people = founded(&office, &team("People", vec![agent(&office, 0), him.clone()])).await?;
	let mixed = founded(&office, &team("Mixed", vec![agent(&office, 1), him.clone()])).await?;

	let limits = Limits { max_unclaimed_seconds: Some(60), ..Default::default() };
	let wanted = |department| {
		let limits = limits.clone();
		move |task: &mut CreateWorkItem| (task.assignee, task.limits) = (given(department), limits)
	};
	let started = std::time::Instant::now();
	let waits = create(&office, alice, wanted(&people)).await?;
	assert_eq!(offers(&office, &waits).await?, [vec![him.clone()]]);
	let other = create(&office, alice, wanted(&people)).await?;
	// An agent can take this one.
	let shared = create(&office, alice, wanted(&mixed)).await?;
	assert_eq!(offers(&office, &shared).await?[0].len(), 2);
	let direct = create(&office, alice, |task| {
		(task.assignee, task.limits) = (Some(Assignee::Member(member.id.clone())), limits.clone());
	});
	let direct = direct.await?;
	let told = async || {
		let events = alice.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
		let events = events.into_iter().filter(|event| matches!(event.body, EventBody::WorkItemUnclaimed(_)));
		let events: Vec<_> = events.map(|event| event.subject).collect();
		Outcome::Ok(events)
	};
	let entries = async || {
		let entries = alice.list_inbox(&InboxQuery { limit: Some(200), ..Default::default() }).await?.items;
		let entries = entries.into_iter().filter(|entry| entry.reason == InboxReason::Unclaimed);
		Outcome::Ok(entries.filter_map(|entry| entry.work_item_id).map(|id| id.to_string()).collect::<Vec<_>>())
	};
	let stored = async |item: &WorkItem| {
		let docs = guild.all("work_items").await?;
		Outcome::Ok(docs.into_iter().find(|doc| doc["item"]["id"] == item.id.as_str()).ok_or("it is not stored")?)
	};
	let age = async |item: &WorkItem| {
		guild.edit("work_items", &format!("{id}/{}", item.id), |doc| doc["offered_since_ms"] = 1.into()).await
	};
	assert!(stored(&shared).await?["offered_since_ms"].is_null(), "an agent can take it");
	for item in [&waits, &other, &shared, &direct] {
		assert_eq!(read(&office, item).await?.unclaimed_until, None, "people can take it");
	}
	assert!(stored(&direct).await?["offered_since_ms"].is_null(), "a person who was given the work was told");

	// An agent that comes in place of the people gets its whole time.
	let fresh = founded(&office, &team("Fresh", vec![agent(&office, 0), him.clone()])).await?;
	let passed_on = create(&office, alice, wanted(&fresh)).await?;
	age(&passed_on).await?;
	let instead = UpdateDepartment {
		leader: Some(leads(&agent(&office, 1))),
		members: Some(vec![agent(&office, 1)]),
		..Default::default()
	};
	alice.update_department(id, &fresh.id, fresh.revision, &instead, &random()).await?;
	assert_eq!(offers(&office, &passed_on).await?, [vec![him.clone()], vec![agent(&office, 1)]]);
	assert!(stored(&passed_on).await?["offered_since_ms"].as_i64() > Some(1));

	// While an agent is only busy, the time does not run.
	take(&office, 1, &shared).await?;
	let queued = create(&office, alice, wanted(&mixed)).await?;
	assert_eq!(offers(&office, &queued).await?, [vec![him.clone()]]);
	assert!(stored(&queued).await?["offered_since_ms"].is_null());

	tokio::time::sleep(std::time::Duration::from_secs(50).saturating_sub(started.elapsed())).await;
	assert!(told().await?.is_empty(), "it is told too early");
	until("the time is over", 40, async || Ok((entries().await?.len() >= 2).then_some(()))).await?;
	let mut both = [waits.id.to_string(), other.id.to_string()];
	both.sort();
	for mut told in [told().await?, entries().await?] {
		told.sort();
		assert_eq!(told, both);
	}

	// It is on offer as before, and the offer is not repeated.
	let now = read(&office, &waits).await?;
	assert_eq!((now.status, now.holds.len(), now.returns, &now.assignee), (Status::Queued, 0, 0, &given(&people)));
	assert_eq!(offers(&office, &waits).await?.len(), 1);
	age(&waits).await?;
	let urgent = UpdateWorkItem { priority: Some(Priority::Urgent), ..Default::default() };
	alice.update_work_item(id, &waits.id, now.revision, &urgent, &random()).await?;
	assert_eq!((told().await?.len(), entries().await?.len()), (2, 2), "it is told twice");
	bob.claim_work_item(id, &waits.id, &claim(None), &random()).await?;
	guild.clean().await
}

/// The work item says the moment at which Guild gives up waiting for an agent, whatever changes that moment.
#[tokio::test(flavor = "multi_thread")]
async fn work_says_until_when_it_waits_for_an_agent() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let limited = |seconds| Limits { max_unclaimed_seconds: Some(seconds), ..Default::default() };
	let to = |agent: usize| Some(Assignee::Agent(office.agents[agent].id.clone()));
	let stored = async |item: &WorkItem| {
		let docs = guild.all("work_items").await?;
		Outcome::Ok(docs.into_iter().find(|doc| doc["item"]["id"] == item.id.as_str()).ok_or("it is not stored")?)
	};
	// In seconds after the wait began. Both the list and the work item say it.
	let waits = async |item: &WorkItem| {
		let query = WorkItemQuery { q: Some(item.key.clone()), ..Default::default() };
		let mut now = read(&office, item).await?;
		// A new limit of the workspace arrives a moment later, and that can be between two reads.
		let all = loop {
			let all = alice.list_work_items(id, &query).await?;
			let before = std::mem::replace(&mut now, read(&office, item).await?);
			if before.unclaimed_until == now.unclaimed_until {
				break all;
			}
		};
		assert_eq!(all.items.iter().map(|item| item.unclaimed_until).collect::<Vec<_>>(), [now.unclaimed_until]);
		let since = stored(item).await?["offered_since_ms"].as_i64();
		let until = now.unclaimed_until.map(|until| until.0.as_millisecond());
		Outcome::Ok(until.map(|until| (until - since.expect("the time runs")) as f64 / 1000.0))
	};

	// Without a limit of its own it is an hour, and each limit that is lower counts at once.
	let mixed = founded(&office, &team("Mixed", vec![agent(&office, 0), agent(&office, 1)])).await?;
	let item = work_for(&office, &mixed).await?;
	assert!(item.unclaimed_until > Some(item.created_at), "{item:?}");
	assert_eq!(waits(&item).await?, Some(3600.0));
	let change = UpdateWorkItem { limits: Some(limited(1800).into()), ..Default::default() };
	let changed = alice.update_work_item(id, &item.id, item.revision, &change, &random()).await?;
	assert_eq!(
		(waits(&item).await?, changed.unclaimed_until),
		(Some(1800.0), read(&office, &item).await?.unclaimed_until)
	);
	let change = UpdateDepartment { limits: Some(limited(900).into()), ..Default::default() };
	alice.update_department(id, &mixed.id, mixed.revision, &change, &random()).await?;
	assert_eq!(waits(&item).await?, Some(900.0));
	for seconds in [600, 7200] {
		let workspace = alice.get_workspace(id).await?;
		let limits = UpdateWorkspaceLimits { ceilings: limited(seconds).into(), ..Default::default() };
		let change = UpdateWorkspace { limits: Some(limits), ..Default::default() };
		alice.update_workspace(id, workspace.revision, &change, &random()).await?;
		let lowest = f64::from(seconds.min(900));
		until("the queue is looked at", 20, async || Ok((waits(&item).await? == Some(lowest)).then_some(()))).await?;
	}

	// No time runs while something else holds the work, or once somebody has it.
	let later = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1);
	let held =
		create(&office, alice, |task| (task.assignee, task.not_before) = (to(0), Some(Timestamp(later)))).await?;
	let blocked =
		create(&office, alice, |task| (task.assignee, task.blocked_by) = (to(0), vec![held.id.clone()])).await?;
	let backlog = create(&office, alice, |task| (task.assignee, task.start) = (to(0), false)).await?;
	let loose = create(&office, alice, |_| ()).await?;
	let mine = create(&office, alice, |task| {
		task.assignee = Some(Assignee::Member(office.workspace.escalation_contact.clone()));
	});
	for item in [&held, &blocked, &backlog, &loose, &mine.await?] {
		assert_eq!((item.unclaimed_until, waits(item).await?), (None, None), "{item:?}");
	}
	let begun = take(&office, 0, &item).await?;
	assert_eq!((begun.work_item.unclaimed_until, waits(&item).await?), (None, None));
	// The other agent is only busy with it, so this one can wait for as long as that takes.
	let next = create(&office, alice, |task| task.assignee = to(0)).await?;
	assert_eq!((next.holds.clone(), waits(&next).await?), (vec![Hold::Capacity], None));
	done(&office, 0, &begun).await?;
	assert_eq!((read(&office, &item).await?.unclaimed_until, waits(&next).await?), (None, Some(7200.0)));
	// An agent that a person paused can stay away, so the time runs.
	register(&office, "w0", "alice", |agent| agent.state = Some(AgentState::Paused)).await?;
	assert_eq!((read(&office, &next).await?.holds, waits(&next).await?), (vec![Hold::Capacity], Some(7200.0)));

	// Work from a version that did not know the field says it again after the next look.
	let key = format!("{id}/{}", next.id);
	let forgets = |doc: &mut Value| drop(doc["item"].as_object_mut().unwrap().remove("unclaimed_until"));
	guild.edit("work_items", &key, forgets).await?;
	assert_eq!(read(&office, &next).await?.unclaimed_until, None);
	register(&office, "w0", "alice", |agent| agent.state = Some(AgentState::Active)).await?;
	assert_eq!(waits(&next).await?, Some(7200.0));

	// Guild acts at this moment. In ten seconds it is over, and nobody changes anything any more.
	let earlier = |doc: &mut Value| {
		doc["offered_since_ms"] = (jiff::Timestamp::now().as_millisecond() - 7_190_000).into();
	};
	guild.edit("work_items", &key, earlier).await?;
	let urgent = UpdateWorkItem { priority: Some(Priority::Urgent), ..Default::default() };
	alice.update_work_item(id, &next.id, read(&office, &next).await?.revision, &urgent, &random()).await?;
	let over = read(&office, &next).await?.unclaimed_until.ok_or("no time runs")?;
	let now = until("nobody took it", 40, async || {
		Ok(Some(read(&office, &next).await?).filter(|item| item.status != Status::Queued))
	});
	let now = now.await?;
	let late = now.updated_at.0.duration_since(over.0).as_millis();
	assert!((0..15_000).contains(&late), "Guild acted {late} ms after the time that it named");
	assert!(matches!(now.waiting_for, Some(WaitFor::Decision { .. })), "{now:?}");
	assert_eq!(now.unclaimed_until, None);
	guild.clean().await
}

/// The limits of a first root, and those of its department, hold for the whole line. A new one does so at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_limit_reaches_the_work_that_follows() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, 1).await?;
	let (id, alice, agent) = (&office.workspace.id, &office.person, &office.worker(0));
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	alice.put_connection(id, &office.runtime_id, &scopes).await?;
	let team = founded(&office, &team("Research", vec![self::agent(&office, 0)])).await?;
	let first = create(&office, agent, |task| task.assignee = Some(Assignee::from(team.id.clone()))).await?;
	let follows = |task: &mut CreateWorkItem| {
		(task.assignee, task.follows_id) = (office.task(0).assignee, Some(first.id.clone()));
	};
	let after = create(&office, agent, follows).await?;
	let part = create(&office, alice, |task| {
		(task.assignee, task.parent_id) = (office.task(0).assignee, Some(after.id.clone()));
	});
	let part = part.await?;
	let wait = async |item: &WorkItem| {
		let until = read(&office, item).await?.unclaimed_until.ok_or("no time runs")?;
		Outcome::Ok(until.0.duration_since(item.created_at.0).as_secs())
	};
	let limited = |seconds| Limits { max_unclaimed_seconds: Some(seconds), ..Default::default() };
	let all = async || Outcome::Ok([wait(&first).await?, wait(&after).await?, wait(&part).await?]);
	assert_eq!(all().await?, [3600; 3]);
	let change = UpdateWorkItem { limits: Some(limited(1800).into()), ..Default::default() };
	alice.update_work_item(id, &first.id, first.revision, &change, &random()).await?;
	assert_eq!(all().await?, [1800; 3]);
	let change = UpdateDepartment { limits: Some(limited(900).into()), ..Default::default() };
	alice.update_department(id, &team.id, team.revision, &change, &random()).await?;
	assert_eq!(all().await?, [900; 3]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_limits_of_a_department_hold_for_all_below_its_work() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1, 9).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let limits = Limits { max_depth: Some(1), max_spend_micros_per_root: Some(50), ..Default::default() };
	let research = founded(&office, &CreateDepartment { limits, ..team("Research", vec![agent(&office, 0)]) }).await?;
	let root = work_for(&office, &research).await?;
	let below = |parent: &WorkItem| {
		let (parent, assignee) = (parent.id.clone(), office.task(0).assignee);
		move |task: &mut CreateWorkItem| (task.parent_id, task.assignee) = (Some(parent), assignee)
	};
	let child = create(&office, alice, below(&root)).await?;
	assert_eq!((child.depth, &child.department_id), (1, &None));
	assert_eq!(code(create(&office, alice, below(&child)).await), Some(ErrorCode::LimitReached));

	let held = Held::from(&take(&office, 0, &root).await?);
	let usage = Some(Usage { spend_micros: 40, ..Default::default() });
	office.worker(0).heartbeat_run(&held, &Heartbeat { usage, ..Default::default() }).await?;
	assert_eq!(read(&office, &child).await?.holds, []);
	let less = Limits { max_spend_micros_per_root: Some(30), ..Default::default() };
	let less = UpdateDepartment { limits: Some(less.into()), ..Default::default() };
	alice.update_department(id, &research.id, research.revision, &less, &random()).await?;
	assert_eq!(read(&office, &child).await?.holds, [Hold::Limit]);
	guild.clean().await
}
