use super::*;
use guild_client::contract::org::DepartmentRole;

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
	finish(&o, &step, &ask, &alice(&o)).await?;
	guild.clean().await
}

async fn authors(o: &Office, team: &Department, members: Vec<Party>) -> Outcome<Department> {
	let role = DepartmentRole { name: "Author".into(), description: String::new(), members };
	let edit = UpdateDepartment { roles: Some(vec![role]), ..Default::default() };
	Ok(o.person.update_department(&o.workspace.id, &team.id, team.revision, &edit, &random()).await?)
}

async fn for_authors(below: bool) -> Outcome<(Guild, Office, WorkItem, Department)> {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	register(&o, 2, json!({})).await?;
	let members = [alice(&o), agent(&o)];
	let (parent, group) = if below {
		let leader = Party::Agent(o.agents[1].id.clone());
		let child =
			serde_json::from_value(json!({"name":"Notes","routing":"open","leader":leads(&leader),"members":members}))?;
		let group = p.create_department(id, &child, &random()).await?;
		(team(&o, &[leader], "leader").await?, group)
	} else {
		let group = team(&o, &members, "leader").await?;
		(group.clone(), group)
	};
	let group = authors(&o, &group, vec![agent(&o)]).await?;
	let mut a = approval(&o, &cid).await?;
	let role = Assignee::Department { id: parent.id.clone(), role: Some("Author".into()) };
	a.roles.insert("writer".into(), role);
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let step = children(&o, &root.id).await?.remove(0);
	// The agent lets the role offer expire. The leader can now choose either author.
	assert!(step.unclaimed_until.is_some());
	let steady = async || Ok(guild.all("outages").await?.first().and_then(|doc| doc["outages"]["reached_ms"].as_i64()));
	until("the record of outages begins", 20, steady).await?;
	guild.edit("work_items", &format!("{id}/{}", step.id), |doc| doc["offered_since_ms"] = 1.into()).await?;
	let edit = UpdateDepartment { description: Some("Notes for publication".into()), ..Default::default() };
	let group = p.update_department(id, &group.id, group.revision, &edit, &random()).await?;
	assert_eq!(p.get_work_item(id, step.id.as_str()).await?.returns, 1);
	let group = authors(&o, &group, members.to_vec()).await?;
	Ok((guild, o, step, group))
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
