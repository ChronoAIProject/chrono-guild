use super::*;
use guild_client::contract::runtime::{AgentQuery, RuntimeVisibility, StartFor, StartObstacle, UpdateRuntime};

pub(super) fn route(o: &Office, n: usize) -> AnswerAsk {
	let assignee = Assignee::Agent(o.agents[n].id.clone());
	AnswerAsk { answer: Answer::Routing { assignee, note: String::new() }, usage: None }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leader_cannot_send_both_reviews_to_one_worker() -> Outcome {
	let (guild, o, first, second) = parallel_reviews("leader", Reviewers::SameRole).await?;
	let (id, leader) = (&o.workspace.id, o.worker(0));
	let a = routing(&o, &first).await?;
	let b = routing(&o, &second).await?;
	leader.answer_ask(id, &a.id, &route(&o, 1), &random()).await?;
	let err = leader.answer_ask(id, &b.id, &route(&o, 1), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	o.worker(1).decline_work_item(id, &first.id, &Decline { reason: "Busy".into() }, &random()).await?;
	leader.answer_ask(id, &b.id, &route(&o, 1), &random()).await?;
	leader.answer_ask(id, &routing(&o, &first).await?.id, &route(&o, 2), &random()).await?;
	take(&o.worker(1), &second).await?;
	take(&o.worker(2), &first).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_routed_review_rules_out_a_part_of_the_other_review() -> Outcome {
	let (guild, o, first, second) = parallel_reviews("leader", Reviewers::SameRole).await?;
	let id = &o.workspace.id;
	let ask = routing(&o, &first).await?;
	o.worker(0).answer_ask(id, &ask.id, &route(&o, 1), &random()).await?;
	let task = part(&o, &second, Assignee::Agent(o.agents[1].id.clone()));
	let err = o.person.create_work_item(id, &task, &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	let cancel = Close { outcome: CloseAs::Canceled, reason: "Enough with one review".into() };
	o.person.close_work_item(id, &first.id, &cancel, &random()).await?;
	let item = o.person.create_work_item(id, &task, &random()).await?;
	take(&o.worker(1), &item).await?;
	guild.clean().await
}

pub(super) async fn draft_apart(led: bool) -> Outcome<(Guild, Office, WorkItem)> {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["roles"][1]["apart"] = json!("owners");
	let (cid, mut a) = build(&guild, &o, spec).await?;
	p.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let rt = p.get_runtime(&o.runtime_id).await?;
	let public = UpdateRuntime { visibility: Some(RuntimeVisibility::Public), ..Default::default() };
	p.update_runtime(&rt.id, rt.revision, &public, &random()).await?;
	register(&o, 0, json!({})).await?;
	register(&o, 1, json!({"owner":{"type":"person","id":"bob"}})).await?;
	register(&o, 2, json!({})).await?;
	a.roles.insert("owner".into(), a.roles["writer"].clone());
	a.roles.insert("reader".into(), Assignee::Agent(o.agents[1].id.clone()));
	a.checks.insert("validate".into(), o.agents[0].id.clone());
	let writer = if led {
		let members = [Party::Agent(o.agents[2].id.clone()), Party::Member(o.workspace.escalation_contact.clone())];
		Assignee::from(team(&o, &members, "leader").await?.id)
	} else {
		Assignee::Agent(o.agents[2].id.clone())
	};
	a.roles.insert("writer".into(), writer);
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	Ok((guild, o, first))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_owner_returns_the_step_to_the_leader() -> Outcome {
	let (guild, o, first) = draft_apart(true).await?;
	let (id, leader) = (&o.workspace.id, o.worker(0));
	let ask = routing(&o, &first).await?;
	leader.answer_ask(id, &ask.id, &route(&o, 2), &random()).await?;
	register(&o, 2, json!({"owner":{"type":"person","id":"bob"}})).await?;
	assert_eq!(o.person.get_work_item(id, first.id.as_str()).await?.assignee, first.assignee);
	let next = routing(&o, &first).await?;
	assert_ne!(ask.id, next.id);
	let assignee = Assignee::Member(o.workspace.escalation_contact.clone());
	let answer = Answer::Routing { assignee, note: String::new() };
	leader.answer_ask(id, &next.id, &AnswerAsk { answer, usage: None }, &random()).await?;
	write(&o, &first).await?;
	follows(&o, &first.root_id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_owner_of_the_fixed_writer_delivers_failure() -> Outcome {
	let (guild, o, first) = draft_apart(false).await?;
	register(&o, 2, json!({"owner":{"type":"person","id":"bob"}})).await?;
	let item = o.person.get_work_item(&o.workspace.id, first.id.as_str()).await?;
	assert_eq!(item.status, Status::Failed);
	assert_eq!(item.failure.unwrap().code, "assignee_gone");
	assert_eq!(o.person.get_contract_run(&o.workspace.id, &first.root_id).await?.state, ContractRunState::Stopped);
	follows(&o, &first.root_id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_owner_of_a_helper_without_a_router_leaves_a_decision() -> Outcome {
	let (guild, o, first) = draft_apart(true).await?;
	let id = &o.workspace.id;
	let task = part(&o, &first, Assignee::Agent(o.agents[2].id.clone()));
	let child = o.person.create_work_item(id, &task, &random()).await?;
	register(&o, 2, json!({"owner":{"type":"person","id":"bob"}})).await?;
	let item = o.person.get_work_item(id, child.id.as_str()).await?;
	assert!(matches!(item.waiting_for, Some(WaitFor::Decision { .. })), "{:?}", item.holds);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn accepting_a_draft_cancels_its_unclaimed_part_before_ordering_the_check() -> Outcome {
	let guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let ceilings = Limits { max_spend_micros_per_period: Some(100), ..Default::default() };
	let o =
		Office::limited(callers, Delivery::Stream, 3, 4, WorkspaceLimits { ceilings, period_seconds: None }).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	register(&o, 2, json!({})).await?;
	let mut a = approval(&o, &cid).await?;
	a.roles.insert("writer".into(), Assignee::Agent(o.agents[2].id.clone()));
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	let held = take(&o.worker(2), &children(&o, &root.id).await?[0]).await?;
	let mut result = draft();
	result.usage = Some(Usage { spend_micros: 120, ..Default::default() });
	let item = o.worker(2).submit_run(&held, &result, &random()).await?;
	let Some(WaitFor::Decision { ref ask_id }) = item.waiting_for else { panic!() };
	let task = part(&o, &item, Assignee::Agent(o.agents[2].id.clone()));
	let unused = p.create_work_item(id, &task, &random()).await?;
	// An older server allowed a part to go to the check agent.
	guild
		.edit("work_items", &format!("{id}/{}", unused.id), |doc| {
			doc["item"]["assignee"] = json!(Assignee::Agent(o.agents[0].id.clone()));
		})
		.await?;
	let answer = Answer::Decision { choice: Choice::Accept, assignee: None, note: String::new() };
	p.answer_ask(id, ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
	assert_eq!(p.get_work_item(id, unused.id.as_str()).await?.status, Status::Canceled);
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Running);
	let items = children(&o, &root.id).await?;
	assert_eq!(items[1].assignee, Some(Assignee::Agent(o.agents[0].id.clone())));
	assert_eq!(items.len(), 3);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn may_start_inherits_the_result_being_checked_two_levels_up() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["roles"][1]["never"] = json!([]);
	let cid = approve(&guild, &o, spec).await?;
	register(&o, 2, json!({})).await?;
	let mut a = approval(&o, &cid).await?;
	a.roles.insert("writer".into(), Assignee::Agent(o.agents[2].id.clone()));
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	let writer = o.worker(2);
	let held = take(&writer, &children(&o, &root.id).await?[0]).await?;
	writer.submit_run(&held, &draft(), &random()).await?;
	let review = children(&o, &root.id).await?.remove(2);
	let helper = Assignee::Agent(o.agents[1].id.clone());
	let outer = p.create_work_item(id, &part(&o, &review, helper.clone()), &random()).await?;
	let inner = p.create_work_item(id, &part(&o, &outer, helper), &random()).await?;
	check_list(&o, &inner, &[2], StartObstacle::WorkedOnIt).await?;
	guild.clean().await
}

async fn check_list(o: &Office, parent: &WorkItem, excluded: &[usize], obstacle: StartObstacle) -> Outcome {
	let (id, p) = (&o.workspace.id, &o.person);
	let query = AgentQuery { may_start_for: Some(StartFor::WorkItem(parent.id.clone())), ..Default::default() };
	let agents = p.list_agents(id, &query).await?.items;
	for (i, agent) in o.agents.iter().enumerate() {
		let may = agents.iter().find(|a| a.id == agent.id).unwrap().may_start.as_ref().unwrap();
		let task = part(o, parent, Assignee::Agent(agent.id.clone()));
		let created = p.create_work_item(id, &task, &random()).await;
		// A part inherits independence rules, but can have a different worker.
		let blocked = may.obstacles.iter().any(|&o| o != StartObstacle::NotApprovedForStep && o.refuses());
		assert_eq!(!blocked, created.is_ok(), "worker {i}: {:?}", may.obstacles);
		if parent.step.is_none() {
			assert_eq!(may.allowed, created.is_ok());
			assert!(!may.obstacles.contains(&StartObstacle::NotApprovedForStep));
		}
		if excluded.contains(&i) {
			assert_eq!(created.unwrap_err().code(), Some(ErrorCode::NotIndependent));
			assert!(may.obstacles.contains(&obstacle));
		} else {
			created?;
		}
	}
	Ok(())
}

async fn drafting() -> Outcome<(Guild, Office, WorkItem)> {
	let (guild, o) = setup(1).await?;
	let mut spec = steps();
	spec["roles"][1]["never"] = json!([]);
	let cid = approve(&guild, &o, spec).await?;
	register(&o, 2, json!({})).await?;
	let root = o.person.start_contract(&o.workspace.id, &cid, &start(1), &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	Ok((guild, o, first))
}

#[tokio::test(flavor = "multi_thread")]
async fn neither_the_check_agent_nor_the_fixed_reviewer_can_draft_a_part() -> Outcome {
	let (guild, o, first) = drafting().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	check_list(&o, &first, &[0, 1], StartObstacle::Reviewer).await?;
	let query = WorkItemQuery { parent_id: Some(first.id.clone()), ..Default::default() };
	let child = p.list_work_items(id, &query).await?.items.remove(0);
	for agent in &o.agents[..2] {
		let give = Assign { assignee: Some(Assignee::Agent(agent.id.clone())), note: String::new() };
		let err = p.assign_work_item_at(id, &child.id, child.revision, &give, &random()).await.unwrap_err();
		assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	}
	o.worker(2).submit_run(&take(&o.worker(2), &child).await?, &submit(json!({})), &random()).await?;
	write(&o, &first).await?;
	let items = children(&o, &first.root_id).await?;
	o.worker(0).submit_run(&take(&o.worker(0), &items[1]).await?, &report(), &random()).await?;
	let answer = submit(json!({"commit":"a".repeat(40),"approved":true}));
	o.worker(1).submit_run(&take(&o.worker(1), &items[2]).await?, &answer, &random()).await?;
	choose(&o, &children(&o, &first.root_id).await?[3], "Publish").await?;
	assert_eq!(p.get_contract_run(id, &first.root_id).await?.state, ContractRunState::Done);
	follows(&o, &first.root_id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leader_cannot_route_a_work_part_to_either_fixed_worker() -> Outcome {
	let (guild, o, first) = drafting().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let members = o.agents.iter().map(|a| Party::Agent(a.id.clone())).collect::<Vec<_>>();
	let d = team(&o, &members, "leader").await?;
	let task = part(&o, &first, Assignee::from(d.id));
	let child = p.create_work_item(id, &task, &random()).await?;
	let ask = routing(&o, &child).await?;
	for n in [0, 1] {
		let err = o.worker(0).answer_ask(id, &ask.id, &route(&o, n), &random()).await.unwrap_err();
		assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	}
	o.worker(0).answer_ask(id, &ask.id, &route(&o, 2), &random()).await?;
	take(&o.worker(2), &child).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn neither_fixed_worker_can_claim_a_work_part_even_with_an_old_offer() -> Outcome {
	let (guild, o, first) = drafting().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let members = o.agents.iter().map(|a| Party::Agent(a.id.clone())).collect::<Vec<_>>();
	let d = team(&o, &members, "open").await?;
	let child = p.create_work_item(id, &part(&o, &first, Assignee::Agent(o.agents[2].id.clone())), &random()).await?;
	let task = part(&o, &child, Assignee::from(d.id));
	let inner = p.create_work_item(id, &task, &random()).await?;
	assert_eq!(offered(&o, &inner).await?, [members[2].clone()]);
	guild
		.edit("work_items", &format!("{id}/{}", inner.id), |doc| {
			doc["candidates"] = json!(members);
		})
		.await?;
	for n in [0, 1] {
		let err = o.worker(n).claim_work_item(id, &inner.id, &claim(None), &random()).await.unwrap_err();
		assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	}
	take(&o.worker(2), &inner).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_reviewers_owner_rule_applies_to_the_second_claim() -> Outcome {
	let (guild, o, first, second) = parallel_reviews("open", Reviewers::ApartByOwner).await?;
	take(&o.worker(1), &first).await?;
	let err = o.worker(2).claim_work_item(&o.workspace.id, &second.id, &claim(None), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_writer_cannot_claim_someone_elses_review() -> Outcome {
	let (guild, o, review) = reviewing().await?;
	let err = o.person.claim_work_item(&o.workspace.id, &review.id, &claim(None), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotClaimable));
	take(&o.worker(1), &review).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn may_start_observes_the_owner_rule_of_the_sibling_review() -> Outcome {
	let (guild, o, first, second) = parallel_reviews("open", Reviewers::ApartByOwner).await?;
	take(&o.worker(1), &first).await?;
	check_list(&o, &second, &[0, 1, 2], StartObstacle::Reviewer).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_offer_already_excludes_a_fixed_reviewer_in_the_same_batch() -> Outcome {
	let (guild, o, first, second) = parallel_reviews("open", Reviewers::FixedFirst).await?;
	let candidates = offered(&o, &second).await?;
	assert!(!candidates.contains(&Party::Agent(o.agents[1].id.clone())));
	assert!(candidates.contains(&Party::Agent(o.agents[2].id.clone())));
	take(&o.worker(1), &first).await?;
	take(&o.worker(2), &second).await?;
	guild.clean().await
}
