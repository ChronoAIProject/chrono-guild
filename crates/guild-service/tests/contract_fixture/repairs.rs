use super::*;
use guild_client::contract::{
	ask::{AskState, Choice},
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

#[tokio::test(flavor = "multi_thread")]
async fn a_step_over_budget_can_be_accepted_as_the_original_worker() -> Outcome {
	let guild = Guild::with(2, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let ceilings = Limits { max_spend_micros_per_period: Some(100), ..Default::default() };
	let o =
		Office::limited(callers, Delivery::Stream, 3, 4, WorkspaceLimits { ceilings, period_seconds: None }).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	register(&o, 2, json!({})).await?;
	let mut wanted = approval(&o, &cid).await?;
	wanted.roles.insert("writer".into(), Assignee::Agent(o.agents[2].id.clone()));
	p.approve_contract(id, &cid, 1, &wanted).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let worker = o.worker(2);
	let run = take(&worker, &children(&o, &root.id).await?[0]).await?;
	let mut result = draft();
	result.usage = Some(Usage { spend_micros: 120, ..Default::default() });
	let item = worker.submit_run(&run, &result, &random()).await?;
	let Some(WaitFor::Decision { ask_id }) = item.waiting_for else { panic!() };
	let answer = Answer::Decision { choice: Choice::Accept, assignee: None, note: String::new() };
	p.answer_ask(id, &ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	let graph = p.get_contract_graph(id, &root.id).await?;
	assert!(
		matches!(&graph.nodes[1].evidence,Some(Evidence::Work{by:Some(Party::Agent(a)),run_id:Some(r),..}) if a==&o.agents[2].id && r==&run.run_id)
	);
	follows(&o, &root.id).await?;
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
	assert_eq!(p.get_ask(id, ask).await?.state, AskState::Canceled);
	let item = children(&o, &root.id).await?.remove(1);
	assert_eq!(item.status, Status::Failed);
	assert_eq!(item.failure.unwrap().code, "assignee_gone");
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Stopped);
	let history = p.list_contract_history(id, &root.id, &PageQuery::default()).await?;
	assert_eq!(history.items.last().unwrap().body.as_ref().unwrap()["reason"], "assignee_gone");
	follows(&o, &root.id).await?;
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

#[tokio::test(flavor = "multi_thread")]
async fn a_departments_routing_question_waits_for_its_leader() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let d = team(&o, &[Party::Member(o.workspace.escalation_contact.clone())], "leader").await?;
	let mut a = approval(&o, &cid).await?;
	a.roles.insert("writer".into(), Assignee::from(d.id.clone()));
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let item = children(&o, &root.id).await?.remove(0);
	let query = AskQuery { work_item_id: Some(item.id.clone()), ..Default::default() };
	let first = p.list_asks(id, &query).await?.items.remove(0);
	assert_eq!(first.to, Party::Agent(o.agents[0].id.clone()));
	register(&o, 0, json!({"state":"paused"})).await?;
	assert_eq!(p.get_ask(id, &first.id).await?.state, AskState::Canceled);
	assert!(p.list_asks(id, &query).await?.items.iter().all(|a| a.state != AskState::Open));
	assert_eq!(p.get_work_item(id, item.id.as_str()).await?.assignee, Some(Assignee::from(d.id)));
	register(&o, 0, json!({"state":"active"})).await?;
	let ask = p.list_asks(id, &query).await?.items.into_iter().find(|a| a.state == AskState::Open).unwrap();
	assert_eq!(ask.to, first.to);
	let answer =
		Answer::Routing { assignee: Assignee::Member(o.workspace.escalation_contact.clone()), note: String::new() };
	o.worker(0).answer_ask(id, &ask.id, &AnswerAsk { answer, usage: None }, &random()).await?;
	write(&o, &item).await?;
	follows(&o, &root.id).await?;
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
	let root = bob.start_contract(id, &cid, &start(3), &random()).await?;
	let item = children(&o, &root.id).await?.remove(0);
	erase_bob(&guild, &o).await?;
	let after = p.get_work_item(id, item.id.as_str()).await?;
	assert_eq!(after.title, item.title);
	assert_eq!(after.goal, item.goal);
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
