#[path = "parts.rs"]
mod parts;
#[cfg(guild_builtin = "chrono-harness-engineering")]
#[path = "rounds.rs"]
mod rounds;

use super::*;
use guild_client::contract::{
	ask::{Ask, AskState, Choice, PassAsk, PassReason},
	common::{Limits, Party, Usage, WorkspaceLimits},
	org::{PutMember, Role},
};

async fn approval(office: &Office, cid: &ContractId) -> Outcome<ApproveContract> {
	let a = office.person.get_contract_version(&office.workspace.id, cid, 1).await?.approval.unwrap();
	Ok(ApproveContract { hash: a.hash, roles: a.roles, checks: a.checks })
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_checks_commands_values_and_reviewers_before_work_starts() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["roles"][1].as_object_mut().unwrap().remove("never");
	spec["roles"][2]["person"] = json!(false);
	let cid = approve(&guild, &o, spec).await?;
	let wanted = approval(&o, &cid).await?;
	for (worker, change, field) in [
		(0, json!({"capabilities":["command:validate_more"]}), "/checks/validate"),
		(1, json!({"supports":[]}), "/roles/reader"),
		(1, json!({"state":"paused"}), "/roles/reader"),
	] {
		register(&o, worker, change).await?;
		let Err(guild_client::Error::Refused(err)) = p.approve_contract(id, &cid, 1, &wanted).await else {
			panic!("accepted {field}")
		};
		assert_eq!(err.problem.errors[0].field, field);
		register(&o, worker, json!({})).await?;
	}
	for (role, n) in [("owner", 1), ("writer", 1), ("writer", 0)] {
		let mut bad = wanted.clone();
		bad.roles.insert(role.into(), Assignee::Agent(o.agents[n].id.clone()));
		assert!(p.approve_contract(id, &cid, 1, &bad).await.is_err());
	}
	assert!(guild.all("work_items").await?.is_empty());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_a_decision_cannot_authorize_done() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	for escalation in [false, true] {
		let mut spec = steps();
		if escalation {
			spec["steps"][3].as_object_mut().unwrap().remove("release");
		}
		let cid = approve(&guild, &o, spec).await?;
		let root = p.start_contract(id, &cid, &start(7), &random()).await?;
		write(&o, &children(&o, &root.id).await?[0]).await?;
		let item = children(&o, &root.id).await?.remove(1);
		let close = Close { outcome: CloseAs::Canceled, reason: "No decision".into() };
		p.close_work_item(id, &item.id, &close, &random()).await?;
		assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Failed);
		assert!(p.get_work_item(id, root.id.as_str()).await?.result.is_none());
		follows(&o, &root.id).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_outline_can_order_more_than_twenty_parts() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["limits"]["steps"] = json!(200);
	let cid = approve(&guild, &o, spec).await?;
	let root = p.start_contract(id, &cid, &start(8), &random()).await?;
	for i in 0..23 {
		let items = children(&o, &root.id).await?;
		assert_eq!(items.len(), i + 1);
		write(&o, &items[i]).await?;
	}
	assert_eq!(root.limits.max_children, Some(200));
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	follows(&o, &root.id).await?;
	guild.clean().await
}

async fn split_draft(limit: u32, count: usize) -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["limits"]["steps"] = json!(limit);
	let cid = approve(&guild, &o, spec).await?;
	register(&o, 2, json!({})).await?;
	let mut a = approval(&o, &cid).await?;
	a.roles.insert("writer".into(), Assignee::Agent(o.agents[2].id.clone()));
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(4), &random()).await?;
	let writer = o.worker(2);
	let first = children(&o, &root.id).await?.remove(0);
	let held = take(&writer, &first).await?;
	let part = CreateWorkItem { parent_id: Some(first.id), ..o.task(2) };
	for _ in 0..count {
		let created = writer.during(&held).create_work_item(id, &part, &random()).await?;
		let run = take(&writer, &created).await?;
		writer.submit_run(&run, &submit(json!({})), &random()).await?;
	}
	writer.submit_run(&held, &draft(), &random()).await?;
	let ordered = children(&o, &root.id).await?;
	assert_eq!(ordered.len(), 2, "a part used the place of a decision");
	choose(&o, &ordered[1], "Publish").await?;
	let run = p.get_contract_run(id, &root.id).await?;
	assert_eq!(run.state, ContractRunState::Done);
	assert_eq!(run.steps, StepCounts { ordered: 3, open: 0, limit });
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn seven_parts_leave_room_for_the_rest_of_an_eight_step_run() -> Outcome {
	split_draft(8, 7).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_can_make_four_parts_in_a_three_step_run() -> Outcome {
	split_draft(3, 4).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workers_parts_still_obey_the_ordinary_and_explicit_limits() -> Outcome {
	use guild_client::contract::ask::StopReason;
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let step = children(&o, &root.id).await?.remove(0);
	let mut part = CreateWorkItem { parent_id: Some(step.id), ..o.task(2) };
	part.limits.max_children = Some(1);
	let first = p.create_work_item(id, &part, &random()).await?;
	let below = CreateWorkItem { parent_id: Some(first.id), ..o.task(2) };
	p.create_work_item(id, &below, &random()).await?;
	let full = async |task: &CreateWorkItem| -> Outcome {
		let Err(guild_client::Error::Refused(e)) = p.create_work_item(id, task, &random()).await else {
			panic!("created one part too many")
		};
		assert_eq!(e.problem.limit, Some(StopReason::Children));
		Ok(())
	};
	full(&below).await?;
	for _ in 1..WorkspaceLimits::DEFAULTS.ceilings.max_children.unwrap() {
		p.create_work_item(id, &part, &random()).await?;
	}
	full(&part).await?;
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Running);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn filling_the_ordinary_tree_still_leaves_room_for_the_next_order() -> Outcome {
	use guild_client::contract::ask::StopReason;
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(4), &random()).await?;
	let step = children(&o, &root.id).await?.remove(0);
	let make = async |parent: &WorkItemId| {
		let part = CreateWorkItem { parent_id: Some(parent.clone()), ..o.task(2) };
		p.create_work_item(id, &part, &random()).await
	};
	let mut room = WorkspaceLimits::DEFAULTS.ceilings.max_descendants.unwrap() - 1;
	while room > 0 {
		let child = make(&step.id).await?;
		room -= 1;
		for _ in 0..room.min(WorkspaceLimits::DEFAULTS.ceilings.max_children.unwrap()) {
			make(&child.id).await?;
			room -= 1;
		}
		let close = Close { outcome: CloseAs::Canceled, reason: "No longer needed".into() };
		p.close_work_item(id, &child.id, &close, &random()).await?;
	}
	let Err(guild_client::Error::Refused(e)) = make(&step.id).await else { panic!("ordinary limit was raised") };
	assert_eq!(e.problem.limit, Some(StopReason::Descendants));
	write(&o, &step).await?;
	choose(&o, &children(&o, &root.id).await?[1], "Publish").await?;
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn letting_a_step_go_past_the_tree_limit_lets_the_run_go_on() -> Outcome {
	use guild_client::contract::ask::StopReason;
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let ceilings = Limits { max_descendants: Some(3), ..Default::default() };
	let o =
		Office::limited(callers, Delivery::Stream, 3, 4, WorkspaceLimits { ceilings, period_seconds: None }).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	register(&o, 2, json!({})).await?;
	let mut wanted = approval(&o, &cid).await?;
	wanted.roles.insert("writer".into(), Assignee::Agent(o.agents[2].id.clone()));
	p.approve_contract(id, &cid, 1, &wanted).await?;
	let root = p.start_contract(id, &cid, &start(4), &random()).await?;
	let writer = o.worker(2);
	let step = children(&o, &root.id).await?.remove(0);
	let part = CreateWorkItem { parent_id: Some(step.id.clone()), ..o.task(2) };
	let make = async |held: &Held| -> Outcome {
		let made = writer.during(held).create_work_item(id, &part, &random()).await?;
		let run = take(&writer, &made).await?;
		writer.submit_run(&run, &submit(json!({})), &random()).await?;
		Ok(())
	};
	let held = take(&writer, &step).await?;
	for _ in 0..2 {
		make(&held).await?;
	}
	let Err(guild_client::Error::Refused(e)) = writer.during(&held).create_work_item(id, &part, &random()).await else {
		panic!("the tree has no limit")
	};
	assert_eq!(e.problem.limit, Some(StopReason::Descendants));
	let Some(WaitFor::Decision { ask_id }) = p.get_work_item(id, step.id.as_str()).await?.waiting_for else { panic!() };
	let answer = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	p.answer_ask(id, &ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
	let held = take(&writer, &children(&o, &root.id).await?.remove(0)).await?;
	for _ in 0..2 {
		make(&held).await?;
	}
	writer.submit_run(&held, &draft(), &random()).await?;
	let ordered = children(&o, &root.id).await?;
	assert_eq!(ordered.len(), 2, "the next order did not fit");
	choose(&o, &ordered[1], "Publish").await?;
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_with_two_commits_can_end_a_run() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["steps"][0]["gives"] =
		json!([{"name":"base","type":"commit","required":true},{"name":"head","type":"commit","required":true}]);
	let cid = approve(&guild, &o, spec).await?;
	for mode in [3, 1] {
		let root = p.start_contract(id, &cid, &start(mode), &random()).await?;
		let work = take(p, &children(&o, &root.id).await?[0]).await?;
		p.submit_run(&work, &submit(json!({"base":"b".repeat(40),"head":"a".repeat(40)})), &random()).await?;
		if mode == 3 {
			assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
			let graph = p.get_contract_graph(id, &root.id).await?;
			assert!(graph.nodes.last().unwrap().subject.as_ref().unwrap().commit.is_none());
		} else {
			ended(&o, &root.id, "order_refused", "commit").await?;
		}
		follows(&o, &root.id).await?;
	}
	guild.clean().await
}

async fn with_budget() -> Outcome<(Guild, Office)> {
	let guild = Guild::with(2, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let ceilings = Limits { max_spend_micros_per_period: Some(100), ..Default::default() };
	let o =
		Office::limited(callers, Delivery::Stream, 3, 4, WorkspaceLimits { ceilings, period_seconds: None }).await?;
	Ok((guild, o))
}

async fn over_budget(end: bool) -> Outcome<(Guild, Office, WorkItem, AskId, Held)> {
	let (guild, o) = with_budget().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	register(&o, 2, json!({})).await?;
	let mut wanted = approval(&o, &cid).await?;
	wanted.roles.insert("writer".into(), Assignee::Agent(o.agents[2].id.clone()));
	p.approve_contract(id, &cid, 1, &wanted).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let worker = o.worker(2);
	let step = children(&o, &root.id).await?.remove(0);
	if end {
		guild
			.edit("work_items", &format!("{id}/{}", step.id), |doc| {
				doc["item"]["on_failure"] = json!("end");
			})
			.await?;
	}
	let run = take(&worker, &step).await?;
	let mut result = draft();
	result.usage = Some(Usage { spend_micros: 120, ..Default::default() });
	let item = worker.submit_run(&run, &result, &random()).await?;
	let Some(WaitFor::Decision { ask_id }) = item.waiting_for else { panic!() };
	Ok((guild, o, step, ask_id, run))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_over_budget_can_be_accepted_as_the_original_worker() -> Outcome {
	let (guild, o, step, ask_id, run) = over_budget(false).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let answer = Answer::Decision { choice: Choice::Accept, assignee: None, note: String::new() };
	p.answer_ask(id, &ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
	assert_eq!(p.get_contract_run(id, &step.root_id).await?.state, ContractRunState::Done);
	let graph = p.get_contract_graph(id, &step.root_id).await?;
	assert!(
		matches!(&graph.nodes[1].evidence,Some(Evidence::Work{by:Some(Party::Agent(a)),run_id:Some(r),..}) if a==&o.agents[2].id && r==&run.run_id)
	);
	follows(&o, &step.root_id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn leave_room_for_step_input_at_start() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	for i in 0..7 {
		spec["needs"].as_array_mut().unwrap().push(json!({"name":format!("v{i}"),"type":"text","required":true}));
	}
	let cid = approve(&guild, &o, spec).await?;
	let mut request = start(1);
	for i in 0..7 {
		request.needs.insert(format!("v{i}"), json!("x".repeat(4500)));
	}
	let bytes = json!({"needs":request.needs}).to_string().len();
	let remaining = 32 * 1024 - bytes;
	request.needs.insert("topic".into(), json!(format!("A private subject{}", "x".repeat(remaining + 1))));
	assert_eq!(json!({"needs":request.needs}).to_string().len(), 32 * 1024 + 1);
	let Err(guild_client::Error::Refused(err)) = p.start_contract(id, &cid, &request, &random()).await else {
		panic!("no room for the next order")
	};
	assert_eq!(err.problem.errors[0].field, "/needs");
	assert!(guild.all("work_items").await?.is_empty());
	request.needs.insert("topic".into(), json!(format!("A private subject{}", "x".repeat(remaining))));
	let root = p.start_contract(id, &cid, &request, &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	assert_eq!(children(&o, &root.id).await?.len(), 3);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn declining_a_decision_leaves_the_question_answerable() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(4), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let item = children(&o, &root.id).await?.remove(1);
	let err = p.decline_work_item(id, &item.id, &Decline { reason: "No".into() }, &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::InvalidState));
	choose(&o, &item, "Stop").await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_cancels_the_question_without_an_answer_on_someone_elses_behalf() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let bob = p.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let mut spec = steps();
	spec["steps"][3].as_object_mut().unwrap().remove("release");
	let cid = approve(&guild, &o, spec).await?;
	let mut wanted = approval(&o, &cid).await?;
	wanted.roles.insert("owner".into(), Assignee::Member(bob.id));
	p.approve_contract(id, &cid, 1, &wanted).await?;
	let root = p.start_contract(id, &cid, &start(4), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let graph = p.get_contract_graph(id, &root.id).await?;
	let ask = graph.nodes[2].ask_id.as_ref().unwrap();
	p.remove_member(id, "bob").await?;
	let former = client(&guild.url, "dev-person-bob");
	let answer = AnswerAsk { answer: Answer::Question { text: "Publish".into() }, usage: None };
	let refused = former.answer_ask(id, ask, &answer, &random()).await.unwrap_err();
	assert_eq!(refused.code(), Some(ErrorCode::NotFound));
	assert_eq!(p.get_ask(id, ask).await?.state, AskState::Canceled);
	let item = children(&o, &root.id).await?.remove(1);
	assert_eq!(item.status, Status::Failed);
	assert_eq!(item.failure.unwrap().code, "assignee_gone");
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Stopped);
	let history = p.list_contract_history(id, &root.id, &PageQuery::default()).await?;
	assert_eq!(history.items.last().unwrap().body.as_ref().unwrap()["reason"], "assignee_gone");
	follows(&o, &root.id).await?;
	legacy_end(&guild, &o, &root.id, "assignee_gone").await?;
	guild.clean().await
}

use guild_client::contract::org::{Department, UpdateDepartment};

async fn team(o: &Office, members: &[Party], routing: &str) -> Outcome<Department> {
	let leader = Party::Agent(o.agents[0].id.clone());
	let input =
		serde_json::from_value(json!({"name":"Team","leader":leads(&leader),"members":members,"routing":routing}))?;
	Ok(o.person.create_department(&o.workspace.id, &input, &random()).await?)
}

fn two_workers() -> Value {
	let mut spec = steps();
	spec["steps"][1] = json!({"number":2,"kind":"work","name":"Edit","role":"reader"});
	spec["steps"][2] = json!({"number":3,"kind":"work","name":"Rewrite","role":"writer"});
	spec["states"][1]["next"] = json!([{"to":4}]);
	spec
}

#[cfg(guild_builtin = "write-a-text")]
#[tokio::test(flavor = "multi_thread")]
async fn a_replacement_reviewer_sees_who_asked_for_changes() -> Outcome {
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	for n in 0..2 {
		register(&o, n, json!({})).await?;
	}
	let reviewers = [0, 1].map(|i| Party::Agent(o.agents[i].id.clone()));
	let group = team(&o, &reviewers, "open").await?;
	let request = CreateContract::BuiltIn { built_in: "write-a-text".into() };
	let cid = p.create_contract(id, &request, &random()).await?.id;
	let hash = p.get_contract_version(id, &cid, 1).await?.hash;
	let member = Assignee::Member(o.workspace.escalation_contact.clone());
	let roles =
		[("writer".into(), member.clone()), ("reader".into(), Assignee::from(group.id)), ("approver".into(), member)]
			.into();
	p.approve_contract(id, &cid, 1, &ApproveContract { hash, roles, checks: Default::default() }).await?;
	let input = serde_json::from_value(json!({"needs":{"topic":"A notice"}}))?;
	let root = p.start_contract(id, &cid, &input, &random()).await?;
	for n in 0..2 {
		let work = children(&o, &root.id).await?.pop().unwrap();
		p.submit_run(&take(p, &work).await?, &submit(json!({"text":format!("Draft {n}")})), &random()).await?;
		let review = children(&o, &root.id).await?.pop().unwrap();
		let worker = o.worker(n);
		let briefing = worker.claim_work_item(id, &review.id, &claim(None), &random()).await?;
		if n == 1 {
			let goal = &briefing.work_item.goal;
			assert!(goal.contains("worker 0") && goal.contains("Missing date") && goal.contains("Draft 1"));
		}
		let verdict = submit(json!({"approved":n==1,"findings":"Missing date"}));
		worker.submit_run(&Held::from(&briefing), &verdict, &random()).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_people_in_one_department_can_work_independently() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let bob = p.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let other = client(&guild.url, "dev-person-bob");
	let group =
		team(&o, &[Party::Member(o.workspace.escalation_contact.clone()), Party::Member(bob.id)], "open").await?;
	let cid = approve(&guild, &o, two_workers()).await?;
	let mut a = approval(&o, &cid).await?;
	for name in ["reader", "writer"] {
		a.roles.insert(name.into(), Assignee::from(group.id.clone()));
	}
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(9), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let item = children(&o, &root.id).await?.remove(1);
	let err = p.claim_work_item(id, &item.id, &claim(None), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	let held = take(&other, &item).await?;
	other.submit_run(&held, &submit(json!({})), &random()).await?;
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_department_can_review_its_own_writers_draft_with_another_member() -> Outcome {
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let bob = p.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let reviewer = client(&guild.url, "dev-person-bob");
	let cid = approve(&guild, &o, steps()).await?;
	let department =
		team(&o, &[Party::Member(o.workspace.escalation_contact.clone()), Party::Member(bob.id.clone())], "open")
			.await?;
	let mut a = approval(&o, &cid).await?;
	for name in ["reader", "writer"] {
		a.roles.insert(name.into(), Assignee::from(department.id.clone()));
	}
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let items = children(&o, &root.id).await?;
	let review = take(&reviewer, &items[2]).await?;
	let answer = submit(json!({"approved":true,"commit":"a".repeat(40)}));
	reviewer.submit_run(&review, &answer, &random()).await?;
	let check = o.worker(0);
	check.submit_run(&take(&check, &items[1]).await?, &report(), &random()).await?;
	choose(&o, &children(&o, &root.id).await?[3], "Publish").await?;
	let graph = p.get_contract_graph(id, &root.id).await?;
	assert!(matches!(&graph.nodes[3].evidence, Some(Evidence::Review {by:Some(Party::Member(m)),..}) if m == &bob.id));
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_earlier_roles_rule_excludes_a_new_department_member_and_their_agent() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let bob = p.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let d = team(&o, &[Party::Member(bob.id.clone())], "open").await?;
	let mut spec = two_workers();
	spec["roles"][1]["never"] = json!([]);
	spec["roles"][0]["never"] = json!(["reader"]);
	spec["roles"][0]["apart"] = json!("owners");
	let (cid, mut a) = build(&guild, &o, spec).await?;
	for n in 0..2 {
		register(&o, n, json!({})).await?;
	}
	a.checks.insert("validate".into(), o.agents[0].id.clone());
	a.roles.insert("owner".into(), a.roles["writer"].clone());
	use guild_client::contract::runtime::{RuntimeVisibility, UpdateRuntime};
	let rt = p.get_runtime(&o.runtime_id).await?;
	let visibility = UpdateRuntime { visibility: Some(RuntimeVisibility::Public), ..Default::default() };
	p.update_runtime(&rt.id, rt.revision, &visibility, &random()).await?;
	register(&o, 0, json!({"owner":{"type":"person","id":"bob"}})).await?;
	a.roles.insert("reader".into(), Assignee::from(d.id.clone()));
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(9), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let members = vec![
		Party::Member(bob.id),
		Party::Member(o.workspace.escalation_contact.clone()),
		Party::Agent(o.agents[1].id.clone()),
	];
	p.update_department(
		id,
		&d.id,
		d.revision,
		&UpdateDepartment { members: Some(members), ..Default::default() },
		&random(),
	)
	.await?;
	let item = children(&o, &root.id).await?.remove(1);
	for caller in [&o.worker(1), p] {
		let err = caller.claim_work_item(id, &item.id, &claim(None), &random()).await.unwrap_err();
		assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	}
	take(&client(&guild.url, "dev-person-bob"), &item).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_departments_leader_can_route_a_declined_step_again() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	register(&o, 2, json!({})).await?;
	let d = team(
		&o,
		&[Party::Agent(o.agents[2].id.clone()), Party::Member(o.workspace.escalation_contact.clone())],
		"leader",
	)
	.await?;
	let mut a = approval(&o, &cid).await?;
	a.roles.insert("writer".into(), Assignee::from(d.id.clone()));
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let item = children(&o, &root.id).await?.remove(0);
	for (i, assignee) in [
		Assignee::Agent(o.agents[2].id.clone()),
		Assignee::Agent(o.agents[2].id.clone()),
		Assignee::Member(o.workspace.escalation_contact.clone()),
	]
	.into_iter()
	.enumerate()
	{
		let query = AskQuery { work_item_id: Some(item.id.clone()), ..Default::default() };
		let ask = p.list_asks(id, &query).await?.items.into_iter().find(|a| a.state == AskState::Open).unwrap();
		assert!(matches!(ask.body, AskBody::Routing { .. }));
		assert_eq!(ask.to, Party::Agent(o.agents[0].id.clone()));
		let answer = Answer::Routing { assignee, note: String::new() };
		o.worker(0).answer_ask(id, &ask.id, &AnswerAsk { answer, usage: None }, &random()).await?;
		if i == 0 {
			let returned =
				o.worker(2).decline_work_item(id, &item.id, &Decline { reason: "Busy".into() }, &random()).await?;
			assert_eq!(returned.assignee, Some(Assignee::from(d.id.clone())));
		} else if i == 1 {
			take(&o.worker(2), &item).await?;
			register(&o, 2, json!({"state":"archived"})).await?;
			assert_eq!(p.get_work_item(id, item.id.as_str()).await?.assignee, Some(Assignee::from(d.id.clone())));
		}
	}
	write(&o, &item).await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}

async fn led_draft(guild: &Guild, o: &Office) -> Outcome<ContractId> {
	let cid = approve(guild, o, steps()).await?;
	let d = team(o, &[Party::Member(o.workspace.escalation_contact.clone())], "leader").await?;
	let mut a = approval(o, &cid).await?;
	a.roles.insert("writer".into(), Assignee::from(d.id));
	o.person.approve_contract(&o.workspace.id, &cid, 1, &a).await?;
	Ok(cid)
}

async fn routing(o: &Office, step: &WorkItem) -> Outcome<Ask> {
	let query = AskQuery { work_item_id: Some(step.id.clone()), ..Default::default() };
	let asks = o.person.list_asks(&o.workspace.id, &query).await?.items;
	let mut open = asks.into_iter().filter(|a| a.state == AskState::Open);
	let ask = open.next().ok_or("a department step has no routing ask")?;
	assert!(matches!(ask.body, AskBody::Routing { .. }));
	assert!(open.next().is_none());
	Ok(ask)
}

async fn choose_writer(o: &Office, item: &WorkItem, reason: PassReason) -> Outcome {
	let (id, p) = (&o.workspace.id, &o.person);
	let ask = routing(o, item).await?;
	assert_eq!(ask.to, Party::Member(o.workspace.escalation_contact.clone()));
	assert_eq!(ask.escalated_from, Some(Party::Agent(o.agents[0].id.clone())));
	assert_eq!(ask.pass_reason, Some(reason));
	assert!(ask.escalates_at.is_none());
	let answer = |assignee| AnswerAsk { answer: Answer::Routing { assignee, note: String::new() }, usage: None };
	let outsider = p.put_member(id, "eve", &PutMember::new("Eve", Role::Member)).await?;
	let outside = answer(Assignee::Member(outsider.id));
	assert_eq!(p.answer_ask(id, &ask.id, &outside, &random()).await.unwrap_err().code(), Some(ErrorCode::InvalidState));
	assert_eq!(p.get_ask(id, &ask.id).await?, ask);
	let approved = answer(Assignee::Member(o.workspace.escalation_contact.clone()));
	p.answer_ask(id, &ask.id, &approved, &random()).await?;
	write(o, item).await?;
	follows(o, &item.root_id).await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_contact_routes_when_the_starter_cannot_start_the_leader() -> Outcome {
	let (guild, o) = setup(1).await?;
	let id = &o.workspace.id;
	let cid = led_draft(&guild, &o).await?;
	o.person.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	// Use a different check agent so the restriction applies to routing alone.
	register(&o, 2, json!({})).await?;
	let mut a = approval(&o, &cid).await?;
	a.checks.insert("validate".into(), o.agents[2].id.clone());
	o.person.approve_contract(id, &cid, 1, &a).await?;
	register(&o, 0, json!({"access":"owner"})).await?;
	let root = client(&guild.url, "dev-person-bob").start_contract(id, &cid, &start(3), &random()).await?;
	choose_writer(&o, &children(&o, &root.id).await?[0], PassReason::NoAccess).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offline_leader_leaves_the_choice_with_the_contact() -> Outcome {
	let (guild, o) = setup(1).await?;
	let id = &o.workspace.id;
	let cid = led_draft(&guild, &o).await?;
	use guild_client::contract::runtime::{AgentQuery, StartFor, StartObstacle};
	let query = AgentQuery { may_start_for: Some(StartFor::New), ..Default::default() };
	guild.silent_for(id, &o.runtime_id, 200).await?;
	until("the leader is offline", 15, async || {
		let agent = o.person.get_agent(id, &o.agents[0].id, &query).await?;
		Ok(agent.may_start.unwrap().obstacles.contains(&StartObstacle::Offline).then_some(()))
	})
	.await?;
	let root = o.person.start_contract(id, &cid, &start(3), &random()).await?;
	choose_writer(&o, &children(&o, &root.id).await?[0], PassReason::Disconnected).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_leader_does_not_get_the_routing_ask_back() -> Outcome {
	let (guild, o) = setup(1).await?;
	let id = &o.workspace.id;
	let cid = led_draft(&guild, &o).await?;
	let root = o.person.start_contract(id, &cid, &start(3), &random()).await?;
	let item = children(&o, &root.id).await?.remove(0);
	let first = routing(&o, &item).await?;
	assert_eq!(first.to, Party::Agent(o.agents[0].id.clone()));
	register(&o, 0, json!({"state":"paused"})).await?;
	register(&o, 0, json!({"state":"active"})).await?;
	assert_eq!(routing(&o, &item).await?.id, first.id);
	choose_writer(&o, &item, PassReason::AgentStopped).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn passing_a_contract_route_only_starts_the_leader_again_on_request() -> Outcome {
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = led_draft(&guild, &o).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let item = children(&o, &root.id).await?.remove(0);
	let leader = o.worker(0);
	let pass = PassAsk { reason: PassReason::NoCredit, usage: None, note: None };
	for count in 1..=2 {
		let ask = routing(&o, &item).await?;
		assert_eq!(ask.to, Party::Agent(o.agents[0].id.clone()));
		let passed = leader.pass_ask(id, &ask.id, ask.revision, &pass, &random()).await?;
		let now = p.get_work_item(id, item.id.as_str()).await?;
		assert_eq!(now.usage.runs_of_unknown_cost, Some(count));
		assert_eq!(routing(&o, &item).await?, passed);
		assert_eq!(passed.to, Party::Member(o.workspace.escalation_contact.clone()));
		assert_eq!(
			leader.pass_ask(id, &ask.id, passed.revision, &pass, &random()).await.unwrap_err().code(),
			Some(ErrorCode::Forbidden)
		);
		if count == 1 {
			let back = Assign { assignee: None, note: String::new() };
			p.assign_work_item_at(id, &item.id, now.revision, &back, &random()).await?;
		}
	}
	// A worker declining the contact's choice does not start the leader again.
	let assignee = Assignee::Member(o.workspace.escalation_contact.clone());
	let answer = Answer::Routing { assignee, note: String::new() };
	let current = routing(&o, &item).await?;
	p.answer_ask(id, &current.id, &AnswerAsk { answer, usage: None }, &random()).await?;
	let returned = p.decline_work_item(id, &item.id, &Decline { reason: "Busy".into() }, &random()).await?;
	assert_eq!(returned.usage.runs_of_unknown_cost, Some(2));
	choose_writer(&o, &item, PassReason::NoCredit).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_routing_ask_goes_to_the_contact_once() -> Outcome {
	let (guild, o) = setup(1).await?;
	let id = &o.workspace.id;
	let cid = led_draft(&guild, &o).await?;
	let root = o.person.start_contract(id, &cid, &start(3), &random()).await?;
	let item = children(&o, &root.id).await?.remove(0);
	let ask = routing(&o, &item).await?;
	let past = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1);
	let key = format!("{id}/{}", ask.id);
	guild.edit_due(("asks", "i.late"), &key, past, |doc| doc["ask"]["escalates_at"] = past.to_string().into()).await?;
	until("routing deadline", 15, async || {
		let current = o.person.get_ask(id, &ask.id).await?;
		Ok((current.revision != ask.revision).then_some(()))
	})
	.await?;
	assert_eq!(routing(&o, &item).await?.id, ask.id);
	choose_writer(&o, &item, PassReason::NoAnswerInTime).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_contact_who_is_not_the_starter_can_return_only_the_approved_step() -> Outcome {
	use guild_client::contract::org::UpdateWorkspace;
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = led_draft(&guild, &o).await?;
	let bob = p.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let change = UpdateWorkspace { escalation_contact: Some(bob.id.clone()), ..Default::default() };
	p.update_workspace(id, p.get_workspace(id).await?.revision, &change, &random()).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let step = children(&o, &root.id).await?.remove(0);
	let ask = routing(&o, &step).await?;
	let pass = PassAsk { reason: PassReason::NoCredit, usage: None, note: None };
	o.worker(0).pass_ask(id, &ask.id, ask.revision, &pass, &random()).await?;
	let contact = client(&guild.url, "dev-person-bob");
	let back = Assign { assignee: None, note: String::new() };
	let other = Assign { assignee: Some(Assignee::Member(bob.id)), note: String::new() };
	let now = p.get_work_item(id, step.id.as_str()).await?;
	assert!(contact.assign_work_item_at(id, &step.id, now.revision, &other, &random()).await.is_err());
	assert!(p.assign_work_item_at(id, &step.id, now.revision, &back, &random()).await.is_err());
	contact.assign_work_item_at(id, &step.id, now.revision, &back, &random()).await?;
	assert_eq!(routing(&o, &step).await?.to, Party::Agent(o.agents[0].id.clone()));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_with_nobody_to_ask_gives_one_unrouted_notice() -> Outcome {
	use guild_client::contract::{event::EventBody, operation::EventQuery};
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = led_draft(&guild, &o).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let step = children(&o, &root.id).await?.remove(0);
	let ask = routing(&o, &step).await?;
	// As if the contact's organization no longer let them work here.
	let viewer = p.put_member(id, "bob", &PutMember::new("Bob", Role::Viewer)).await?;
	guild.edit("workspaces", id.as_str(), |doc| doc["workspace"]["escalation_contact"] = json!(viewer.id)).await?;
	let pass = PassAsk { reason: PassReason::NoCredit, usage: None, note: None };
	o.worker(0).pass_ask(id, &ask.id, ask.revision, &pass, &random()).await?;
	let now = p.get_work_item(id, step.id.as_str()).await?;
	assert_eq!(now.usage.runs_of_unknown_cost, Some(1));
	assert_eq!(now.holds, [Hold::Unrouted]);
	let due = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1);
	let key = format!("{id}/{}", step.id);
	guild
		.edit_due(("work_items", "i.wake"), &key, due, |doc| {
			assert!(doc["wake_ms"].is_number());
			doc["wake_ms"] = due.as_millisecond().into();
			doc["offered_since_ms"] = 1.into();
		})
		.await?;
	until("unrouted notice", 20, async || {
		let events = p.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
		let mut notices = events.items.iter().filter(|e| matches!(e.body, EventBody::WorkItemUnrouted(_)));
		let Some(notice) = notices.next() else { return Ok(None) };
		assert_eq!(notice.subject, step.id.to_string());
		assert!(notices.next().is_none());
		Ok(Some(()))
	})
	.await?;
	assert_eq!(p.get_work_item(id, step.id.as_str()).await?.usage.runs_of_unknown_cost, Some(1));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn losing_a_fixed_agent_delivers_failure_to_the_program() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["steps"][3].as_object_mut().unwrap().remove("release");
	let cid = approve(&guild, &o, spec).await?;
	register(&o, 2, json!({})).await?;
	let mut a = approval(&o, &cid).await?;
	a.roles.insert("writer".into(), Assignee::Agent(o.agents[2].id.clone()));
	p.approve_contract(id, &cid, 1, &a).await?;
	use guild_client::contract::org::UpdateWorkspace;
	let change = UpdateWorkspace {
		coordinator: Some(Some(o.agents[1].id.clone())),
		coordinator_reads_all: true,
		..Default::default()
	};
	p.update_workspace(id, p.get_workspace(id).await?.revision, &change, &random()).await?;
	let root = p.start_contract(id, &cid, &start(6), &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	take(&o.worker(2), &first).await?;
	register(&o, 2, json!({"state":"archived"})).await?;
	let items = children(&o, &root.id).await?;
	assert_eq!(items[0].status, Status::Failed);
	assert_eq!(items[0].failure.as_ref().unwrap().code, "assignee_gone");
	let history = p.list_contract_history(id, &root.id, &PageQuery::default()).await?;
	assert_eq!(history.items[2].body.as_ref().unwrap()["reason"], "assignee_gone");
	choose(&o, &items[1], "Stop").await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_cannot_keep_a_decision_or_a_held_contract_step() -> Outcome {
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let bob = p.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let worker = client(&guild.url, "dev-person-bob");
	let cid = approve(&guild, &o, steps()).await?;
	let mut a = approval(&o, &cid).await?;
	a.roles.insert("owner".into(), Assignee::Member(bob.id.clone()));
	p.approve_contract(id, &cid, 1, &a).await?;
	let first = p.start_contract(id, &cid, &start(4), &random()).await?;
	write(&o, &children(&o, &first.id).await?[0]).await?;
	let graph = p.get_contract_graph(id, &first.id).await?;
	let question = graph.nodes[2].ask_id.as_ref().unwrap();

	a.roles.insert("writer".into(), Assignee::Member(bob.id));
	p.approve_contract(id, &cid, 1, &a).await?;
	let second = p.start_contract(id, &cid, &start(3), &random()).await?;
	let work = children(&o, &second.id).await?.remove(0);
	take(&worker, &work).await?;
	p.put_member(id, "bob", &PutMember::new("Bob", Role::Viewer)).await?;
	assert_eq!(p.get_ask(id, question).await?.state, AskState::Canceled);
	for (root, n) in [(&first, 1), (&second, 0)] {
		let step = children(&o, &root.id).await?.remove(n);
		assert_eq!(step.status, Status::Failed);
		assert_eq!(step.failure.unwrap().code, "assignee_gone");
		assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Stopped);
		follows(&o, &root.id).await?;
	}
	let history = p.list_contract_history(id, &first.id, &PageQuery::default()).await?;
	assert_eq!(history.items.last().unwrap().body.as_ref().unwrap()["reason"], "assignee_gone");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_reviewer_and_a_switched_off_checker_can_resume() -> Outcome {
	use guild_client::contract::runtime::UpdateAgent;
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	let switch = async |enabled| -> Outcome {
		let agent = &o.agents[0].id;
		let revision = p.get_agent(id, agent, &Default::default()).await?.revision;
		p.update_agent(id, agent, revision, &UpdateAgent { enabled }, &random()).await?;
		Ok(())
	};
	register(&o, 1, json!({"state":"paused"})).await?;
	switch(false).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let items = children(&o, &root.id).await?;
	assert_eq!(items.len(), 3);
	for item in &items[1..] {
		assert_eq!(item.holds, [Hold::Capacity]);
		assert!(
			p.list_asks(id, &AskQuery { work_item_id: Some(item.id.clone()), ..Default::default() })
				.await?
				.items
				.is_empty()
		);
	}
	switch(true).await?;
	register(&o, 1, json!({"state":"active"})).await?;
	for (n, result) in [report(), submit(json!({"approved":true,"commit":"a".repeat(40)}))].into_iter().enumerate() {
		let worker = o.worker(n);
		worker.submit_run(&take(&worker, &items[n + 1]).await?, &result, &random()).await?;
	}
	choose(&o, &children(&o, &root.id).await?[3], "Publish").await?;
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archived_reviewer_cannot_receive_a_later_order() -> Outcome {
	let (guild, o) = setup(1).await?;
	let cid = approve(&guild, &o, steps()).await?;
	let root = o.person.start_contract(&o.workspace.id, &cid, &start(1), &random()).await?;
	register(&o, 1, json!({"state":"archived"})).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	assert_eq!(children(&o, &root.id).await?.len(), 1);
	ended(&o, &root.id, "order_refused", "reader").await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_starter_loses_authority_when_archived_or_disabled() -> Outcome {
	use guild_client::contract::runtime::{PutConnection, Scope, UpdateAgent};
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let settings = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	p.put_connection(id, &o.runtime_id, &settings).await?;
	let agent = &o.agents[2].id;
	for archive in [false, true] {
		let root = o.worker(2).start_contract(id, &cid, &start(4), &random()).await?;
		if archive {
			register(&o, 2, json!({"state":"archived"})).await?;
		} else {
			let revision = p.get_agent(id, agent, &Default::default()).await?.revision;
			p.update_agent(id, agent, revision, &UpdateAgent { enabled: false }, &random()).await?;
		}
		write(&o, &children(&o, &root.id).await?[0]).await?;
		ended(&o, &root.id, "access_lost", "right to give work").await?;
		if !archive {
			let revision = p.get_agent(id, agent, &Default::default()).await?.revision;
			p.update_agent(id, agent, revision, &UpdateAgent { enabled: true }, &random()).await?;
		}
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_worker_can_wait() -> Outcome {
	agent_authority(true).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_starter_without_keys_has_lost_access() -> Outcome {
	agent_authority(false).await
}

async fn agent_authority(waiting: bool) -> Outcome {
	let identity = support::nyxid::NyxId::start().await?;
	let mut guild = Guild::serve(&identity).await?;
	guild.settings.push(("GUILD_CONTRACTS", "true".into()));
	guild.add().await?;
	let callers = [
		client(&guild.url, &identity.access_for("board", "alice")),
		client(&guild.url, &identity.access_for("runner", "svc")),
	];
	let o = Office::open_as(callers, Delivery::Stream, 3, 2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let (token, key) = identity.agent_key("alice");
	let body = serde_json::from_value(
		json!({"agent":{"name":"Session","owner":{"type":"person","id":"alice"},"scopes":["work_perform","work_create"],"supports":["expected_values"]},"key_id":key}),
	)?;
	let agent = p.create_agent(id, &body, &random()).await?;
	let mut wanted = approval(&o, &cid).await?;
	if waiting {
		wanted.roles.insert("writer".into(), Assignee::Agent(agent.id.clone()));
		p.approve_contract(id, &cid, 1, &wanted).await?;
		let waiting = p.start_contract(id, &cid, &start(3), &random()).await?;
		assert_eq!(children(&o, &waiting.id).await?[0].status, Status::Queued);
		return guild.clean().await;
	}
	let root = client(&guild.url, &token).start_contract(id, &cid, &start(4), &random()).await?;
	p.remove_agent_key(id, &agent.id, &key).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	ended(&o, &root.id, "access_lost", "right to give work").await?;
	guild.clean().await
}

async fn rewrite_start(
	guild: &Guild,
	o: &Office,
	root: &WorkItemId,
	change: impl FnOnce(&mut std::collections::BTreeMap<String, Value>),
) -> Outcome {
	let id = &o.workspace.id;
	let mut entries = o.person.list_contract_history(id, root, &PageQuery::default()).await?.items;
	change(entries[0].body.as_mut().unwrap());
	let mut prev = entries[0].prev.clone();
	for entry in &mut entries {
		entry.prev = prev;
		rehash(entry)?;
		let key = format!("{id}/{root}/{:020}", entry.number);
		guild.edit("contract_history", &key, |doc| doc["entry"] = json!(entry)).await?;
		prev = entry.hash.clone();
	}
	guild.edit("contract_runs", &format!("{id}/{root}"), |doc| doc["run"]["head"]["hash"] = json!(prev)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_hashes_stored_bodies_with_new_fields_and_reports_unavailable_engines() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	rewrite_start(&guild, &o, &root.id, |body| {
		for name in ["approval", "limits", "engine"] {
			body.get_mut(name).unwrap()["new_field"] = json!({"enabled":true});
		}
	})
	.await?;
	follows(&o, &root.id).await?;
	for (name, why) in [("release", "engine"), ("abi", "ABI")] {
		rewrite_start(&guild, &o, &root.id, |body| body.get_mut("engine").unwrap()[name] = json!("future")).await?;
		guild.edit("contract_runs", &format!("{id}/{}", root.id), |doc| doc["engine"][name] = json!("future")).await?;
		let Err(guild_client::Error::Refused(err)) = p.verify_contract_run(id, &root.id).await else {
			panic!("replay unavailable")
		};
		assert_eq!(err.problem.code, ErrorCode::Unavailable);
		assert!(err.problem.detail.contains(why), "{}", err.problem.detail);
		p.get_contract_graph(id, &root.id).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_entry_or_another_program_cannot_verify() -> Outcome {
	use mongodb::bson::{Document, doc};
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let key = format!("{id}/{}/{:020}", root.id, 3);
	guild.data().await?.collection::<Document>("contract_history").delete_one(doc! {"_id":key}).await?;
	let answer = p.verify_contract_run(id, &root.id).await?;
	assert!(!answer.ok);
	assert_eq!(answer.entries[2].result, VerificationResult::Differs);
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	guild
		.edit("contract_versions", &format!("{id}/{cid}/0000000001"), |doc| {
			doc["module"] = json!(BASE64_STANDARD.encode(b"\0asm\x01\0\0\0"))
		})
		.await?;
	let answer = p.verify_contract_run(id, &root.id).await?;
	assert!(!answer.ok);
	assert_eq!(answer.entries[0].result, VerificationResult::Differs);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn stops_index_only_open_runs_and_upgrade_old_records() -> Outcome {
	use guild_client::contract::org::StopWorkspace;
	use mongodb::bson::{Document, doc};
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let table = guild.data().await?.collection::<Document>("contract_runs");
	let open = doc! {"i.open":id.as_str()};
	assert_eq!(table.count_documents(open.clone()).await?, 1);
	table.update_one(open.clone(), doc! {"$unset":{"i.open":"","i.v":""}}).await?;
	let admin = client(&guild.url, "dev-person-root");
	admin.stop_workspace(id, &StopWorkspace { reason: "Break".into() }).await?;
	assert_eq!(table.count_documents(open.clone()).await?, 1);
	admin.resume_workspace(id).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	assert_eq!(table.count_documents(open).await?, 0);
	admin.stop_workspace(id, &StopWorkspace { reason: "Break".into() }).await?;
	admin.resume_workspace(id).await?;
	let history = p.list_contract_history(id, &root.id, &PageQuery::default()).await?;
	assert_eq!(history.items.iter().filter(|e| e.kind == ChainKind::Stopped).count(), 1);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_goal_identifies_each_review_and_what_to_repair_and_approve() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["steps"][0]["name"] = json!("Build");
	spec["steps"][0]["gives"][0] = json!({"name":"link","type":"url","required":true});
	spec["steps"][1] = spec["steps"][0].clone();
	spec["steps"][1]["number"] = json!(2);
	spec["steps"][1]["name"] = json!("Repair");
	spec["steps"][2]["name"] = json!("Review the change");
	spec["states"][0]["steps"] = json!([1, 2]);
	spec["states"][1]["steps"] = json!([3]);
	spec["commands"] = json!([]);
	let (cid, mut a) = build(&guild, &o, spec).await?;
	let members = [Party::Agent(o.agents[0].id.clone()), Party::Agent(o.agents[1].id.clone())];
	for n in 0..2 {
		register(&o, n, json!({})).await?;
	}
	let readers = team(&o, &members, "open").await?;
	a.roles.insert("reader".into(), Assignee::from(readers.id));
	a.roles.insert("owner".into(), a.roles["writer"].clone());
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(10), &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	let needs = "What this run is for:\npart: 10\ntopic: A private subject";
	assert_eq!(first.goal, format!("Build\n\nYour role: writer. Draft\n\n{needs}"));
	let build = |letter: &str| {
		submit(json!({"revision":letter.repeat(40),"branch":"one","link":format!("https://example.org/{letter}")}))
	};
	p.submit_run(&take(p, &first).await?, &build("a"), &random()).await?;
	let items = children(&o, &root.id).await?;
	for (i, position) in ["first", "second"].into_iter().enumerate() {
		let review = &items[i + 1];
		assert_eq!(
			review.goal,
			format!(
				"Review the change\n\nYour role: reader. Review\n\nThis turn has 2 orders of this step. Yours is the {position}.\n\nCommit {}\n\n{needs}\n\nAbout the result of order 1, Build.\n\nBranch \"one\"\n\nlink: https://example.org/a",
				"a".repeat(40)
			)
		);
		let reader = o.worker(i);
		let answer = submit(json!({"approved": i == 0, "commit":"a".repeat(40)}));
		reader.submit_run(&take(&reader, review).await?, &answer, &random()).await?;
	}
	let repair = children(&o, &root.id).await?.remove(3);
	assert_eq!(
		repair.goal,
		format!(
			"Repair\n\nYour role: writer. Draft\n\nCommit {}\n\n{needs}\n\nBuilds on order 1, Build: completed.\nBuilds on order 2, Review the change: completed.\nBuilds on order 3, Review the change: completed.\n\nBranch \"one\"",
			"a".repeat(40)
		)
	);
	p.submit_run(&take(p, &repair).await?, &build("b"), &random()).await?;
	let vote = children(&o, &root.id).await?.remove(4);
	assert!(vote.goal.starts_with(&format!(
		"Publish?\n\nYour role: owner. Choose\n\nWhat it is about:\nOrder 4, Repair ({}), by \"alice\": completed.\nCommit {}\nSummary: Ready",
		repair.key, "b".repeat(40)
	)));
	assert!(vote.goal.contains("\nlink: https://example.org/b"));
	assert!(vote.goal.contains("\n\nBranch \"one\""));
	assert!(vote.goal.ends_with(needs));
	assert!(!vote.goal.contains("Review the change"));
	choose(&o, &vote, "Publish").await?;
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_decision_question_explains_the_failed_order_and_forgets_its_text() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["steps"][0]["name"] = json!("Merge");
	spec["steps"][3].as_object_mut().unwrap().remove("release");
	let cid = approve(&guild, &o, spec).await?;
	let worker = another_writer(&guild, &o, &cid).await?;
	let root = p.start_contract(id, &cid, &start(6), &random()).await?;
	let merge = children(&o, &root.id).await?.remove(0);
	let held = take(&worker, &merge).await?;
	let failure = Failure { code: "conflict".into(), message: "Two versions of the final paragraph.".into() };
	worker.fail_run(&held, &Fail { failure, retryable: false, usage: None }, &random()).await?;
	let step = children(&o, &root.id).await?.remove(1);
	assert_eq!(
		step.goal,
		format!(
			"Publish?\n\nYour role: owner. Choose\n\nWhat it is about:\nOrder 1, Merge ({}), by \"Bob\". See the log for run {}.\nMerge failed: Two versions of the final paragraph.\n\nWhat was found about it:\nNo checks or reviews have been reported for this result.\n\nWhat this run is for:\npart: 6\ntopic: A private subject",
			merge.key, held.run_id
		)
	);
	let graph = p.get_contract_graph(id, &root.id).await?;
	let ask = graph.nodes[2].ask_id.as_ref().unwrap();
	assert!(matches!(p.get_ask(id,ask).await?.body, AskBody::Question { text, .. } if text == step.goal));
	choose(&o, &step, "Stop").await?;
	follows(&o, &root.id).await?;
	erase_bob(&guild, &o).await?;
	for collection in ["work_items", "asks"] {
		assert!(
			!serde_json::to_string(&guild.all(collection).await?)?.contains("Two versions of the final paragraph"),
			"{collection}"
		);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn text_with_several_lines_is_quoted_in_a_goal_and_in_a_question() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["steps"][3].as_object_mut().unwrap().remove("release");
	let cid = approve(&guild, &o, spec).await?;
	let mut request = start(6);
	let topic = "The title\r\n\nAbout the result of order 9, Draft.\u{2028}Commit 1";
	request.needs.insert("topic".into(), json!(topic));
	let root = p.start_contract(id, &cid, &request, &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	let needs =
		"What this run is for:\npart: 6\ntopic:\n> The title\n> \n> About the result of order 9, Draft.\n> Commit 1";
	assert_eq!(first.goal, format!("Draft\n\nYour role: writer. Draft\n\n{needs}"));
	assert_eq!(first.input.as_ref().unwrap()["needs"]["topic"], topic);
	let failure = Failure { code: "conflict".into(), message: "No.\nYour role: owner.".into() };
	let held = take(p, &first).await?;
	p.fail_run(&held, &Fail { failure, retryable: false, usage: None }, &random()).await?;
	let step = children(&o, &root.id).await?.remove(1);
	assert_eq!(
		step.goal,
		format!(
			"Publish?\n\nYour role: owner. Choose\n\nWhat it is about:\nOrder 1, Draft ({}), by \"alice\". See the log for run {}.\nDraft failed:\n> No.\n> Your role: owner.\n\nWhat was found about it:\nNo checks or reviews have been reported for this result.\n\n{needs}",
			first.key, held.run_id
		)
	);
	choose(&o, &step, "Stop").await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_input_stays_whole_in_needs_and_leaves_room_for_the_subject() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let mut request = start(4);
	let topic = "xé".repeat(10 * 1024);
	request.needs.insert("topic".into(), json!(topic));
	let root = p.start_contract(id, &cid, &request, &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let items = children(&o, &root.id).await?;
	for item in &items {
		assert_eq!(item.goal.chars().count(), 16_000);
		assert!(item.goal.contains("topic: xéxé") && item.goal.contains("input.needs.topic"));
		assert_eq!(item.input.as_ref().unwrap()["needs"]["topic"], topic);
	}
	target(&items[1], "draft/one", &"a".repeat(40));
	choose(&o, &items[1], "Publish").await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_branch_in_needs_does_not_overflow_the_next_order() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["needs"][1]["name"] = json!("branch");
	spec["steps"][0]["gives"].as_array_mut().unwrap().pop();
	let cid = approve(&guild, &o, spec).await?;
	let branch = "b".repeat(32 * 1024 - 42);
	let request = serde_json::from_value(json!({"needs":{"part":4, "branch":branch}}))?;
	let root = p.start_contract(id, &cid, &request, &random()).await?;
	let work = take(p, &children(&o, &root.id).await?[0]).await?;
	let commit = "a".repeat(40);
	p.submit_run(&work, &submit(json!({"note":"Ready","revision":commit})), &random()).await?;
	let decision = children(&o, &root.id).await?.remove(1);
	assert_eq!(decision.input.as_ref().unwrap()["needs"]["branch"], branch);
	assert!(decision.goal.contains("input.needs.branch") && decision.goal.contains(&commit));
	assert!(decision.goal.chars().count() <= 16_000);
	choose(&o, &decision, "Publish").await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_only_input_can_be_a_yes_or_no() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["needs"] = json!([{"name":"publish","type":"yes_no","required":true}]);
	let cid = approve(&guild, &o, spec).await?;
	for (value, word) in [(false, "no"), (true, "yes")] {
		let input = serde_json::from_value(json!({"needs":{"publish":value}}))?;
		let root = p.start_contract(id, &cid, &input, &random()).await?;
		let item = children(&o, &root.id).await?.remove(0);
		assert_eq!(item.goal, format!("Draft\n\nYour role: writer. Draft\n\nWhat this run is for:\npublish: {word}"));
		write(&o, &item).await?;
		follows(&o, &root.id).await?;
	}
	guild.clean().await
}

async fn erase_bob(guild: &Guild, o: &Office) -> Outcome {
	use guild_client::contract::erasure::{CreateErasure, ErasureState};
	let id = &o.workspace.id;
	o.person.remove_member(id, "bob").await?;
	let wanted = CreateErasure {
		workspace_id: id.clone(),
		member: "bob".into(),
		erase_text: true,
		erase_workspace: false,
		new_owner: None,
	};
	let admin = client(&guild.url, "dev-person-root");
	let erase = admin.create_erasure(&wanted, &random()).await?;
	guild.age_erasure(&erase.id).await?;
	until("erasure", 120, async || Ok((admin.get_erasure(&erase.id).await?.state == ErasureState::Done).then_some(())))
		.await?;
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn erasing_a_starter_preserves_the_authors_step_fields() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	p.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let bob = client(&guild.url, "dev-person-bob");
	let root = bob.start_contract(id, &cid, &start(4), &random()).await?;
	let item = children(&o, &root.id).await?.remove(0);
	assert!(item.goal.contains("A private subject"));
	write(&o, &item).await?;
	let graph = p.get_contract_graph(id, &root.id).await?;
	let ask = graph.nodes[2].ask_id.as_ref().unwrap();
	assert!(
		matches!(p.get_ask(id, ask).await?.body, AskBody::Question { text, .. } if text.contains("A private subject"))
	);
	erase_bob(&guild, &o).await?;
	let after = p.get_work_item(id, item.id.as_str()).await?;
	assert_eq!(after.title, item.title);
	assert_eq!(after.goal, "Draft\n\nYour role: writer. Draft");
	for collection in ["work_items", "asks"] {
		assert!(!serde_json::to_string(&guild.all(collection).await?)?.contains("A private subject"), "{collection}");
	}
	assert_eq!(after.expected_values, item.expected_values);
	assert!(after.input.is_none());
	guild.clean().await
}

#[cfg(guild_builtin = "write-a-text")]
#[tokio::test(flavor = "multi_thread")]
async fn erasing_the_importer_of_a_builtin_preserves_the_run() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	p.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	let bob = client(&guild.url, "dev-person-bob");
	let source = CreateContract::BuiltIn { built_in: "write-a-text".into() };
	let cid = bob.create_contract(id, &source, &random()).await?.id;
	let version = p.get_contract_version(id, &cid, 1).await?;
	for n in 0..2 {
		register(&o, n, json!({})).await?;
	}
	let roles = [
		("writer".into(), Assignee::Agent(o.agents[0].id.clone())),
		("reader".into(), Assignee::Agent(o.agents[1].id.clone())),
		("approver".into(), Assignee::Member(o.workspace.escalation_contact.clone())),
	]
	.into();
	p.approve_contract(id, &cid, 1, &ApproveContract { hash: version.hash, roles, checks: Default::default() }).await?;
	let input = serde_json::from_value(json!({"needs":{"topic":"Opening hours"}}))?;
	let root = p.start_contract(id, &cid, &input, &random()).await?;
	let before = p.get_contract_run(id, &root.id).await?;
	// Old records predate the per-version catalog flag.
	guild
		.edit("contract_versions", &format!("{id}/{cid}/0000000001"), |doc| {
			doc.as_object_mut().unwrap().remove("built_in");
		})
		.await?;
	erase_bob(&guild, &o).await?;
	assert_eq!(p.get_contract_run(id, &root.id).await?, before);
	assert_eq!(p.get_contract_version(id, &cid, 1).await?.source, version.source);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runtime_can_start_without_an_agent_and_revocation_only_blocks_new_runs() -> Outcome {
	use guild_client::contract::{
		common::Actor,
		runtime::{PutConnection, Scope},
	};
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let settings = PutConnection::new(vec![Scope::WorkCreate, Scope::AgentsManage, Scope::WorkPerform]);
	p.put_connection(id, &o.runtime_id, &settings).await?;
	let input = StartContract { originator_subject: Some("alice".into()), ..start(4) };
	let runtime = o.runtime.as_runtime(&o.runtime_id);
	let root = runtime.start_contract(id, &cid, &input, &random()).await?;
	assert_eq!(root.created_by, Actor::Runtime(o.runtime_id.clone()));
	p.revoke_contract_approval(id, &cid, 1).await?;
	let error = runtime.start_contract(id, &cid, &input, &random()).await.unwrap_err();
	assert_eq!(error.code(), Some(ErrorCode::InvalidState));
	write(&o, &children(&o, &root.id).await?[0]).await?;
	choose(&o, &children(&o, &root.id).await?[1], "Publish").await?;
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn canceling_an_order_does_not_make_the_admin_a_worker() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	another_writer(&guild, &o, &cid).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let item = children(&o, &root.id).await?.remove(0);
	let closed = Close { outcome: CloseAs::Canceled, reason: "Withdrawn".into() };
	p.close_work_item(id, &item.id, &closed, &random()).await?;
	let doc = guild.all("contract_runs").await?.remove(0);
	assert!(doc["steps"][0]["by"].is_null());
	assert!(doc["steps"][0]["owner"].is_null());
	follows(&o, &root.id).await?;
	guild.clean().await
}
