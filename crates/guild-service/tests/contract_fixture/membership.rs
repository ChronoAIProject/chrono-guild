use super::*;
use guild_client::contract::org::{DepartmentRole, Lifecycle};
use guild_client::contract::runtime::{AgentQuery, MayStart, StartFor, StartObstacle};

fn alice(o: &Office) -> Party {
	Party::Member(o.workspace.escalation_contact.clone())
}

fn agent(o: &Office) -> Party {
	Party::Agent(o.agents[2].id.clone())
}

fn name(worker: &Party) -> AnswerAsk {
	let assignee = match worker {
		Party::Member(id) => Assignee::Member(id.clone()),
		Party::Agent(id) => Assignee::Agent(id.clone()),
	};
	AnswerAsk { answer: Answer::Routing { assignee, note: String::new() }, usage: None }
}

async fn route_to(o: &Office, step: &WorkItem, worker: &Party) -> Outcome<Ask> {
	let ask = routing(o, step).await?;
	o.worker(0).answer_ask(&o.workspace.id, &ask.id, &name(worker), &random()).await?;
	assert_eq!(offered(o, step).await?, std::slice::from_ref(worker));
	Ok(ask)
}

async fn returned(o: &Office, step: &WorkItem, previous: &Ask) -> Outcome<Ask> {
	let item = o.person.get_work_item(&o.workspace.id, step.id.as_str()).await?;
	assert_eq!(item.status, Status::Queued);
	assert_eq!(item.assignee, step.assignee);
	let ask = routing(o, step).await?;
	assert_ne!(ask.id, previous.id);
	Ok(ask)
}

async fn finish(o: &Office, step: &WorkItem, previous: &Ask, other: &Party) -> Outcome {
	returned(o, step, previous).await?;
	route_to(o, step, other).await?;
	let writer = o.worker(2);
	let worker = if *other == alice(o) { &o.person } else { &writer };
	let held = take(worker, step).await?;
	assert_eq!(worker.submit_run(&held, &draft(), &random()).await?.status, Status::Completed);
	follows(o, &step.root_id).await
}

async fn keep_member(o: &Office, step: &WorkItem, other: Party) -> Outcome {
	let id = &o.workspace.id;
	let team = o.person.get_department(id, step.department_id.as_ref().unwrap()).await?;
	let edit = UpdateDepartment { members: Some(vec![other]), ..Default::default() };
	o.person.update_department(id, &team.id, team.revision, &edit, &random()).await?;
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_leaves_before_claiming_the_step_but_can_still_take_a_part() -> Outcome {
	let (guild, o, step) = independence::draft_apart(true).await?;
	let ask = route_to(&o, &step, &alice(&o)).await?;
	let task = part(&o, &step, Assignee::Member(o.workspace.escalation_contact.clone()));
	let child = o.person.create_work_item(&o.workspace.id, &task, &random()).await?;
	keep_member(&o, &step, agent(&o)).await?;
	returned(&o, &step, &ask).await?;
	let held = take(&o.person, &child).await?;
	o.person.submit_run(&held, &submit(json!({})), &random()).await?;
	finish(&o, &step, &ask, &agent(&o)).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_leaves_before_claiming_the_step() -> Outcome {
	let (guild, o, step) = independence::draft_apart(true).await?;
	let ask = route_to(&o, &step, &agent(&o)).await?;
	keep_member(&o, &step, alice(&o)).await?;
	finish(&o, &step, &ask, &alice(&o)).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_who_left_while_working_releases_the_step_to_the_leader() -> Outcome {
	let (guild, o, step) = independence::draft_apart(true).await?;
	let ask = route_to(&o, &step, &agent(&o)).await?;
	let worker = o.worker(2);
	let held = take(&worker, &step).await?;
	keep_member(&o, &step, alice(&o)).await?;
	assert_eq!(o.person.get_work_item(&o.workspace.id, step.id.as_str()).await?.status, Status::Working);
	let release = Release { reason: "Shutdown".into(), counts: false, continuation: None, usage: None };
	worker.release_run(&held, &release, &random()).await?;
	let stale = worker.submit_run(&held, &draft(), &random()).await.unwrap_err();
	assert_eq!(stale.code(), Some(ErrorCode::StaleFence));
	finish(&o, &step, &ask, &alice(&o)).await?;
	guild.clean().await
}

async fn authors(o: &Office, team: &Department, members: Vec<Party>) -> Outcome<Department> {
	let role = DepartmentRole { name: "Author".into(), description: String::new(), members };
	let edit = UpdateDepartment { roles: Some(vec![role]), ..Default::default() };
	Ok(o.person.update_department(&o.workspace.id, &team.id, team.revision, &edit, &random()).await?)
}

// The approval names the parent. A role can belong to the department below it.
async fn departments(o: &Office, members: &[Party], routing: &str, below: bool) -> Outcome<(DepartmentId, Department)> {
	if !below {
		let group = team(o, members, routing).await?;
		return Ok((group.id.clone(), group));
	}
	let leader = Party::Agent(o.agents[1].id.clone());
	let child = serde_json::from_value(json!({
		"name":"Notes","routing":"open","leader":leads(&leader),"members":members
	}))?;
	let group = o.person.create_department(&o.workspace.id, &child, &random()).await?;
	Ok((team(o, &[leader], routing).await?.id, group))
}

async fn for_authors(below: bool) -> Outcome<(Guild, Office, WorkItem, Department)> {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	register(&o, 2, json!({})).await?;
	let members = [alice(&o), agent(&o)];
	let (parent, group) = departments(&o, &members, "leader", below).await?;
	let group = authors(&o, &group, vec![agent(&o)]).await?;
	let mut a = approval(&o, &cid).await?;
	let role = Assignee::Department { id: parent, role: Some("Author".into()) };
	a.roles.insert("writer".into(), role);
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let step = children(&o, &root.id).await?.remove(0);
	// The agent lets the role offer expire. The leader can now choose either author.
	let group = expire_offer(&guild, &o, &step, &group).await?;
	let group = authors(&o, &group, members.to_vec()).await?;
	Ok((guild, o, step, group))
}

async fn expire_offer(guild: &Guild, o: &Office, step: &WorkItem, group: &Department) -> Outcome<Department> {
	let (id, p) = (&o.workspace.id, &o.person);
	assert!(step.unclaimed_until.is_some());
	let steady = async || Ok(guild.all("outages").await?.first().and_then(|doc| doc["outages"]["reached_ms"].as_i64()));
	until("the record of outages begins", 20, steady).await?;
	guild.edit("work_items", &format!("{id}/{}", step.id), |doc| doc["offered_since_ms"] = 1.into()).await?;
	let edit = UpdateDepartment { description: Some("Notes for publication".into()), ..Default::default() };
	let group = p.update_department(id, &group.id, group.revision, &edit, &random()).await?;
	assert_eq!(p.get_work_item(id, step.id.as_str()).await?.returns, 1);
	Ok(group)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_loses_only_the_role_before_claiming() -> Outcome {
	let (guild, o, step, group) = for_authors(false).await?;
	let ask = route_to(&o, &step, &alice(&o)).await?;
	let changed = authors(&o, &group, vec![agent(&o)]).await?;
	assert_eq!(changed.members, group.members);
	finish(&o, &step, &ask, &agent(&o)).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_loses_only_the_role_in_a_department_below() -> Outcome {
	let (guild, o, step, group) = for_authors(true).await?;
	let ask = route_to(&o, &step, &agent(&o)).await?;
	let changed = authors(&o, &group, vec![alice(&o)]).await?;
	assert_eq!(changed.members, group.members);
	finish(&o, &step, &ask, &alice(&o)).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn losing_the_last_author_leaves_one_routing_question() -> Outcome {
	let (guild, o, step, group) = for_authors(false).await?;
	let ask = route_to(&o, &step, &agent(&o)).await?;
	let changed = authors(&o, &group, vec![]).await?;
	let next = returned(&o, &step, &ask).await?;
	let id = &o.workspace.id;
	let err = o.worker(0).answer_ask(id, &next.id, &name(&agent(&o)), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::InvalidState));
	let edit = UpdateDepartment { description: Some("No authors".into()), ..Default::default() };
	o.person.update_department(id, &changed.id, changed.revision, &edit, &random()).await?;
	assert_eq!(routing(&o, &step).await?.id, next.id);
	assert_eq!(o.person.get_contract_run(id, &step.root_id).await?.head.number, 2);
	guild.clean().await
}

#[derive(Clone, Copy)]
enum Change {
	Leave,
	LoseRole,
	ArchiveBelow,
}

use Change::*;

async fn department_step(o: &Office, guild: &Guild, kind: StepKind, change: Change) -> Outcome<(WorkItem, Department)> {
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(guild, o, steps()).await?;
	register(o, 2, json!({})).await?;
	let (approved, group) = departments(o, &[agent(o)], "open", matches!(change, ArchiveBelow)).await?;
	let (role, group) = match change {
		Leave => (None, group),
		LoseRole | ArchiveBelow => (Some("Author".into()), authors(o, &group, vec![agent(o)]).await?),
	};
	let mut a = approval(o, &cid).await?;
	let (name, mode) = if kind == StepKind::Work { ("writer", 3) } else { ("reader", 1) };
	a.roles.insert(name.into(), Assignee::Department { id: approved, role });
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(mode), &random()).await?;
	let mut step = children(o, &root.id).await?.remove(0);
	if kind == StepKind::Review {
		write(o, &step).await?;
		let mut items = children(o, &root.id).await?;
		let check = o.worker(0);
		check.submit_run(&take(&check, &items[1]).await?, &report(), &random()).await?;
		step = items.remove(2);
	}
	assert_eq!(step.step.as_ref().unwrap().kind, kind);
	Ok((step, group))
}

async fn remove_worker(o: &Office, group: &Department, change: Change) -> Outcome {
	let mut edit = UpdateDepartment::default();
	match change {
		Leave => edit.members = Some(vec![]),
		LoseRole => {
			let updated = authors(o, group, vec![]).await?;
			assert_eq!(updated.members, group.members);
			return Ok(());
		}
		ArchiveBelow => edit.state = Some(Lifecycle::Archived),
	}
	o.person.update_department(&o.workspace.id, &group.id, group.revision, &edit, &random()).await?;
	Ok(())
}

fn accept() -> AnswerAsk {
	AnswerAsk { answer: Answer::Decision { choice: Choice::Accept, assignee: None, note: String::new() }, usage: None }
}

enum When {
	Working,
	WaitingForAcceptance,
}

async fn deliver(kind: StepKind, change: Change, when: When) -> Outcome {
	let (guild, o) = with_budget().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let (step, group) = department_step(&o, &guild, kind, change).await?;
	let worker = o.worker(2);
	let held = take(&worker, &step).await?;
	let mut result = match kind {
		StepKind::Work => draft(),
		StepKind::Review => submit(json!({"approved":true,"commit":"a".repeat(40)})),
		_ => unreachable!(),
	};
	match when {
		When::Working => {
			remove_worker(&o, &group, change).await?;
			assert_eq!(worker.submit_run(&held, &result, &random()).await?.status, Status::Completed);
		}
		When::WaitingForAcceptance => {
			result.usage = Some(Usage { spend_micros: 120, ..Default::default() });
			let item = worker.submit_run(&held, &result, &random()).await?;
			let Some(WaitFor::Decision { ask_id }) = item.waiting_for else { panic!() };
			remove_worker(&o, &group, change).await?;
			p.answer_ask(id, &ask_id, &accept(), &random()).await?;
		}
	}
	if kind == StepKind::Review {
		choose(&o, &children(&o, &step.root_id).await?[3], "Publish").await?;
	}
	let root = &step.root_id;
	assert_eq!(p.get_contract_run(id, root).await?.state, ContractRunState::Done);
	let graph = p.get_contract_graph(id, root).await?;
	let n = step.step.as_ref().unwrap().number;
	let evidence = graph.nodes[n as usize].evidence.as_ref().unwrap();
	let (by, run) = match evidence {
		Evidence::Work { by, run_id, .. } | Evidence::Review { by, run_id, approved: true, .. } => (by, run_id),
		_ => panic!("missing submitted result"),
	};
	assert_eq!(by.as_ref(), Some(&agent(&o)));
	assert_eq!(run.as_ref(), Some(&held.run_id));
	let history = p.list_contract_history(id, root, &PageQuery::default()).await?.items;
	let event = history.iter().find(|e| e.kind == ChainKind::Event && e.body.as_ref().unwrap()["order"] == n).unwrap();
	let facts = &event.body.as_ref().unwrap()["facts"];
	let identity = if kind == StepKind::Review { &facts["identity"] } else { facts };
	assert_eq!(identity["member"], true);
	follows(&o, root).await?;
	let replayed = p.list_contract_history(id, root, &PageQuery::default()).await?.items;
	assert_eq!(serde_json::to_vec(&replayed)?, serde_json::to_vec(&history)?);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn accept_work_after_the_worker_left() -> Outcome {
	deliver(StepKind::Work, Leave, When::WaitingForAcceptance).await
}

#[tokio::test(flavor = "multi_thread")]
async fn accept_work_after_the_worker_lost_the_role() -> Outcome {
	deliver(StepKind::Work, LoseRole, When::WaitingForAcceptance).await
}

#[tokio::test(flavor = "multi_thread")]
async fn accept_work_after_archiving_the_department_below() -> Outcome {
	deliver(StepKind::Work, ArchiveBelow, When::WaitingForAcceptance).await
}

#[tokio::test(flavor = "multi_thread")]
async fn accept_review_after_the_reviewer_left() -> Outcome {
	deliver(StepKind::Review, Leave, When::WaitingForAcceptance).await
}

#[tokio::test(flavor = "multi_thread")]
async fn accept_review_after_the_reviewer_lost_the_role() -> Outcome {
	deliver(StepKind::Review, LoseRole, When::WaitingForAcceptance).await
}

#[tokio::test(flavor = "multi_thread")]
async fn accept_review_after_archiving_the_department_below() -> Outcome {
	deliver(StepKind::Review, ArchiveBelow, When::WaitingForAcceptance).await
}

#[tokio::test(flavor = "multi_thread")]
async fn submit_work_after_leaving_the_department() -> Outcome {
	deliver(StepKind::Work, Leave, When::Working).await
}

#[tokio::test(flavor = "multi_thread")]
async fn submit_review_after_losing_the_role() -> Outcome {
	deliver(StepKind::Review, LoseRole, When::Working).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pending_result_cannot_be_accepted_for_another_worker() -> Outcome {
	let (guild, o, step, ask, _) = over_budget(false).await?;
	let id = &o.workspace.id;
	guild
		.edit("contract_runs", &format!("{id}/{}", step.root_id), |doc| {
			doc["steps"][0]["by"] = json!(alice(&o));
		})
		.await?;
	let error = o.person.answer_ask(id, &ask, &accept(), &random()).await.unwrap_err();
	assert_eq!(error.code(), Some(ErrorCode::InvalidState));
	assert_eq!(o.person.get_ask(id, &ask).await?.state, AskState::Open);
	assert_eq!(o.person.get_contract_run(id, &step.root_id).await?.head.number, 2);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_offer_cannot_admit_a_worker_from_an_archived_department() -> Outcome {
	let (guild, o) = setup(1).await?;
	let id = &o.workspace.id;
	let (step, group) = department_step(&o, &guild, StepKind::Work, LoseRole).await?;
	// The department changed before the queue was refreshed.
	guild
		.edit("departments", &format!("{id}/{}", group.id), |doc| {
			doc["department"]["state"] = json!(Lifecycle::Archived);
		})
		.await?;
	let error = o.worker(2).claim_work_item(id, &step.id, &claim(None), &random()).await.unwrap_err();
	assert_eq!(error.code(), Some(ErrorCode::InvalidState));
	guild.clean().await
}

// All three views of the same choice must agree, including the reason for a refusal.
async fn marks(o: &Office, caller: &Client, item: &WorkItem) -> Outcome<Vec<MayStart>> {
	let id = &o.workspace.id;
	let query = AgentQuery { may_start_for: Some(StartFor::WorkItem(item.id.clone())), ..Default::default() };
	let list = caller.list_agents(id, &query).await?.items;
	let team = caller.get_team(id, &query).await?.agents;
	assert_eq!(list.len(), o.agents.len());
	let mut result = vec![];
	for agent in &o.agents {
		let one = caller.get_agent(id, &agent.id, &query).await?.may_start;
		assert_eq!(list.iter().find(|a| a.id == agent.id).unwrap().may_start, one);
		assert_eq!(team.iter().find(|a| a.id == agent.id).unwrap().may_start, one);
		result.push(one.unwrap());
	}
	Ok(result)
}

#[tokio::test(flavor = "multi_thread")]
async fn may_start_matches_routing_claims_and_ordinary_assignments() -> Outcome {
	for change in [Leave, LoseRole, ArchiveBelow] {
		let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
		let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let o = Office::open_as(callers, Delivery::Stream, 4, 2).await?;
		register(&o, 3, json!({})).await?;
		let (id, leader) = (&o.workspace.id, o.worker(0));
		let (step, group) = department_step(&o, &guild, StepKind::Review, change).await?;
		expire_offer(&guild, &o, &step, &group).await?;
		let told = marks(&o, &leader, &step).await?;
		// Only 2 has the role. Without a role the leader can also do the work.
		for n in [1, 3, 0, 2] {
			let ask = routing(&o, &step).await?;
			let answer = independence::route(&o, n);
			let result = leader.answer_ask(id, &ask.id, &answer, &random()).await;
			assert_eq!(told[n].allowed, result.is_ok(), "agent {n}, {:?}, {result:?}", step.assignee);
			assert_eq!(told[n].obstacles.contains(&StartObstacle::NotApprovedForStep), result.is_err());
			assert_eq!(told[n].allowed, n == 2 || (n == 0 && matches!(change, Leave)));
			if result.is_ok() && n != 2 {
				leader.decline_work_item(id, &step.id, &Decline { reason: "Busy".into() }, &random()).await?;
			}
		}
		assert_eq!(marks(&o, &o.person, &step).await?, told);
		guild.clean().await?;
	}

	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	register(&o, 2, json!({})).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	let draft = children(&o, &root.id).await?.remove(0);
	assert!(marks(&o, p, &draft).await?.iter().all(|mark| !mark.allowed));
	write(&o, &draft).await?;
	let items = children(&o, &root.id).await?;
	// Fixed steps have no routing question. Only the approved worker can claim.
	for (step, fixed) in [(&items[1], 0), (&items[2], 1)] {
		let told = marks(&o, p, step).await?;
		for n in (0..o.agents.len()).filter(|n| *n != fixed).chain([fixed]) {
			let result = o.worker(n).claim_work_item(id, &step.id, &claim(None), &random()).await;
			assert_eq!(told[n].allowed, result.is_ok(), "agent {n}, {:?}", step.assignee);
			assert_eq!(told[n].allowed, n == fixed);
			assert_eq!(told[n].obstacles.contains(&StartObstacle::NotApprovedForStep), n != fixed);
		}
	}

	let group = team(&o, &[agent(&o)], "open").await?;
	let task = CreateWorkItem { assignee: Some(group.id.into()), ..o.task(0) };
	let item = p.create_work_item(id, &task, &random()).await?;
	for (a, mark) in o.agents.iter().zip(marks(&o, p, &item).await?) {
		let give = Assign { assignee: Some(Assignee::Agent(a.id.clone())), note: String::new() };
		let result = p.assign_work_item(id, &item.id, &give, &random()).await;
		assert_eq!(mark.allowed, result.is_ok());
		assert!(!mark.obstacles.contains(&StartObstacle::NotApprovedForStep));
		result?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn may_start_reads_the_departments_once_for_the_whole_page() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let settings = vec![
		("GUILD_MONGODB_URL", url),
		("GUILD_CONTRACTS", "true".into()),
		("GUILD_MAX_DEPARTMENTS_PER_WORKSPACE", "150".into()),
	];
	let guild = Guild::with(1, settings).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let o = Office::open_as(callers, Delivery::Stream, 3, 2).await?;
	let (step, _) = department_step(&o, &guild, StepKind::Review, ArchiveBelow).await?;
	let mut costs = vec![];
	let mut registered = 3;
	for (size, more) in [(3, 0), (15, 0), (15, 100)] {
		for i in 0..more {
			let input = serde_json::from_value(
				json!({"name":format!("Team {i}"),"leader":leads(&agent(&o)), "routing":"open"}),
			)?;
			o.person.create_department(&o.workspace.id, &input, &random()).await?;
		}
		for n in registered..size {
			register(&o, n, json!({})).await?;
		}
		registered = size;
		line.heard();
		let query = AgentQuery {
			may_start_for: Some(StartFor::WorkItem(step.id.clone())),
			limit: Some(87),
			..Default::default()
		};
		let page = o.person.list_agents(&o.workspace.id, &query).await?;
		assert_eq!(page.items.len(), size);
		assert_eq!(page.items.iter().filter(|a| a.may_start.as_ref().unwrap().allowed).count(), 1);
		// As in commands.rs, only this request reads a page of 87 and one more.
		let heard = line.heard();
		let page = heard.iter().rfind(|q| q.what == "find agents" && q.limit == Some(88));
		let tx = page.and_then(|q| q.transaction.as_ref()).ok_or("no transaction read the agents")?;
		let departments =
			heard.iter().find(|q| q.transaction.as_ref() == Some(tx) && q.what == "find departments").unwrap();
		assert_eq!(departments.command().get_i32("batchSize")?, 150);
		let reads = heard
			.iter()
			.filter(|q| q.transaction.as_ref() == Some(tx) && (q.what.starts_with("find ") || q.what == "getMore"));
		let reads: Vec<_> = reads.map(|q| q.what.clone()).collect();
		assert_eq!(reads.iter().filter(|s| *s == "find departments").count(), 1, "{reads:?}");
		costs.push(reads);
	}
	for reads in &costs[1..] {
		assert_eq!(costs[0], *reads);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn may_start_after_erasure_keeps_the_list_but_has_no_approved_worker() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let bob = another_writer(&guild, &o, &cid).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	let draft_step = children(&o, &root.id).await?.remove(0);
	bob.submit_run(&take(&bob, &draft_step).await?, &draft(), &random()).await?;
	let items = children(&o, &root.id).await?;
	erase_bob(&guild, &o).await?;
	for step in &items {
		for mark in marks(&o, p, step).await? {
			assert!(!mark.allowed && mark.obstacles.contains(&StartObstacle::NotApprovedForStep));
		}
	}
	guild.clean().await
}
