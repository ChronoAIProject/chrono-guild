use super::*;
use independence::{draft_apart, route};

// The outline cannot set policies and callers cannot edit an order. Exercise
// what the service does if the stored order itself carries a policy.
async fn end_on_failure(guild: &Guild, item: &WorkItem) -> Outcome {
	guild
		.edit("work_items", &format!("{}/{}", item.workspace_id, item.id), |doc| {
			doc["item"]["on_failure"] = json!("end");
		})
		.await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_unclaimed_order_can_go_back_to_the_leader_with_end() -> Outcome {
	for claimed in [false, true] {
		let (guild, o, first) = draft_apart(true).await?;
		let (id, p) = (&o.workspace.id, &o.person);
		let ask = routing(&o, &first).await?;
		o.worker(0).answer_ask(id, &ask.id, &route(&o, 2), &random()).await?;
		end_on_failure(&guild, &first).await?;
		if claimed {
			let worker = o.worker(2);
			let held = take(&worker, &first).await?;
			let until = WaitFor::Children { or_failed: false };
			let pause = Pause { until, continuation: Some("next page".into()), usage: None };
			assert_eq!(worker.pause_run(&held, &pause, &random()).await?.status, Status::Queued);
		}
		register(&o, 2, json!({"owner":{"type":"person","id":"bob"}})).await?;
		let item = p.get_work_item(id, first.id.as_str()).await?;
		if claimed {
			assert_eq!(item.status, Status::Failed);
			assert_eq!(item.failure.unwrap().code, "assignee_gone");
			let run = p.get_contract_run(id, &first.root_id).await?;
			assert_eq!((run.state, run.steps.open, run.head.number), (ContractRunState::Stopped, 0, 5));
		} else {
			assert_eq!(item.assignee, first.assignee);
			assert_ne!(routing(&o, &item).await?.id, ask.id);
		}
		follows(&o, &first.root_id).await?;
		guild.clean().await?;
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn end_delivers_a_retryable_step_failure_once() -> Outcome {
	let (guild, o, first) = draft_apart(false).await?;
	let (id, worker) = (&o.workspace.id, o.worker(2));
	end_on_failure(&guild, &first).await?;
	let held = take(&worker, &first).await?;
	let failure = Failure { code: "unavailable".into(), message: "Unavailable".into() };
	let body = Fail { failure, retryable: true, usage: None };
	let key = random();
	let failed = worker.fail_run(&held, &body, &key).await?;
	assert_eq!(failed.status, Status::Failed);
	assert_eq!(worker.fail_run(&held, &body, &key).await?, failed);
	let run = o.person.get_contract_run(id, &first.root_id).await?;
	assert_eq!((run.state, run.steps.open, run.head.number), (ContractRunState::Stopped, 0, 5));
	follows(&o, &first.root_id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_part_cancels_its_dependent_without_answering_the_order() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	register(&o, 2, json!({})).await?;
	let root = p.start_contract(id, &cid, &start(3), &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	assert_eq!((first.on_failure, first.blocker_failed), (OnFailure::Ask, BlockerFailed::Ask));
	let mut task = part(&o, &first, Assignee::Agent(o.agents[2].id.clone()));
	task.on_failure = Some(OnFailure::End);
	let a = p.create_work_item(id, &task, &random()).await?;
	task.blocked_by.push(a.id.clone());
	task.blocker_failed = Some(BlockerFailed::Cancel);
	let b = p.create_work_item(id, &task, &random()).await?;
	let worker = o.worker(2);
	let held = take(&worker, &a).await?;
	let failure = Failure { code: "unavailable".into(), message: "Unavailable".into() };
	let fail = Fail { failure, retryable: true, usage: None };
	assert_eq!(worker.fail_run(&held, &fail, &random()).await?.status, Status::Failed);
	assert_eq!(p.get_work_item(id, b.id.as_str()).await?.status, Status::Canceled);
	assert_eq!(p.get_contract_run(id, &root.id).await?.head.number, 2);
	write(&o, &first).await?;
	assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_key_can_withdraw_the_root_but_cannot_answer_or_close_a_decide_order() -> Outcome {
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let member = client(&guild.url, "dev-service-alice");
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(4), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let graph = p.get_contract_graph(id, &root.id).await?;
	let decision = &graph.nodes[2];
	let step = decision.work_item_id.as_ref().unwrap();
	let ask = decision.ask_id.as_ref().unwrap();
	let cancel = Close { outcome: CloseAs::Canceled, reason: "Withdrawn".into() };
	assert_eq!(
		member.close_work_item(id, step, &cancel, &random()).await.unwrap_err().code(),
		Some(ErrorCode::PersonRequired)
	);
	let answer = AnswerAsk { answer: Answer::Question { text: "Publish".into() }, usage: None };
	assert_eq!(
		member.answer_ask(id, ask, &answer, &random()).await.unwrap_err().code(),
		Some(ErrorCode::PersonRequired)
	);
	let key = random();
	let closed = member.close_work_item(id, &root.id, &cancel, &key).await?;
	assert_eq!(member.close_work_item(id, &root.id, &cancel, &key).await?, closed);
	assert_eq!(p.get_ask(id, ask).await?.state, AskState::Canceled);
	assert_eq!(p.get_work_item(id, step.as_str()).await?.status, Status::Canceled);
	let run = p.get_contract_run(id, &root.id).await?;
	assert_eq!((run.state, run.steps.open, run.head.number), (ContractRunState::Canceled, 0, 5));
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_part_cannot_pin_a_holder_who_lost_independence() -> Outcome {
	let (guild, o, first) = draft_apart(true).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let task = part(&o, &first, Assignee::Agent(o.agents[2].id.clone()));
	let item = p.create_work_item(id, &task, &random()).await?;
	take(&o.worker(2), &item).await?;
	register(&o, 2, json!({"owner":{"type":"person","id":"bob"}})).await?;
	let held = p.get_work_item(id, item.id.as_str()).await?;
	let edit = UpdateWorkItem { on_failure: Some(OnFailure::End), ..Default::default() };
	let changed = p.update_work_item(id, &held.id, held.revision, &edit, &random()).await;
	assert_eq!(changed.err().and_then(|e| e.code()), Some(ErrorCode::InvalidState));
	assert_eq!(p.get_work_item(id, item.id.as_str()).await?, held);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canceled_check_reports_failure_to_the_program() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let items = children(&o, &root.id).await?;
	let (check, review) = (&items[1], &items[2]);
	let close = Close { outcome: CloseAs::Rejected, reason: "No review".into() };
	p.close_work_item(id, &review.id, &close, &random()).await?;
	guild
		.edit("work_items", &format!("{id}/{}", check.id), |doc| {
			doc["item"]["blocked_by"] = json!([review.id]);
			doc["item"]["blocker_failed"] = json!("cancel");
		})
		.await?;
	let claim = o.worker(0).claim_work_item(id, &check.id, &claim(None), &random()).await;
	assert_eq!(claim.unwrap_err().code(), Some(ErrorCode::NotClaimable));
	assert_eq!(p.get_work_item(id, check.id.as_str()).await?.status, Status::Canceled);
	let next = children(&o, &root.id).await?;
	assert_eq!(next.len(), 4);
	assert_eq!(next[3].status, Status::Queued);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_key_can_withdraw_a_stopped_step_without_accepting_its_result() -> Outcome {
	let (guild, o, step, ask, _) = over_budget(false).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let member = client(&guild.url, "dev-service-alice");
	let mut close = Close { outcome: CloseAs::Rejected, reason: "Withdrawn".into() };
	let reject = member.close_work_item(id, &step.id, &close, &random()).await;
	assert_eq!(reject.unwrap_err().code(), Some(ErrorCode::PersonRequired));
	close.outcome = CloseAs::Canceled;
	let key = random();
	let closed = member.close_work_item(id, &step.id, &close, &key).await?;
	assert_eq!(closed.status, Status::Canceled);
	assert_eq!(member.close_work_item(id, &step.id, &close, &key).await?, closed);
	assert_eq!(p.get_ask(id, &ask).await?.state, AskState::Canceled);
	let run = p.get_contract_run(id, &step.root_id).await?;
	assert_eq!((run.state, run.steps.open, run.head.number), (ContractRunState::Stopped, 0, 5));
	follows(&o, &step.root_id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn end_keeps_a_submitted_result_when_the_worker_leaves() -> Outcome {
	let (guild, o, step, ask, _) = over_budget(true).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	register(&o, 2, json!({"state":"archived"})).await?;
	assert_eq!(p.get_ask(id, &ask).await?.state, AskState::Open);
	let answer = Answer::Decision { choice: Choice::Accept, assignee: None, note: String::new() };
	p.answer_ask(id, &ask, &AnswerAsk { answer, usage: None }, &random()).await?;
	assert_eq!(p.get_contract_run(id, &step.root_id).await?.state, ContractRunState::Done);
	follows(&o, &step.root_id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn end_still_requires_the_routed_holder_to_belong_to_the_approved_department() -> Outcome {
	let (guild, o, first) = draft_apart(true).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let ask = routing(&o, &first).await?;
	o.worker(0).answer_ask(id, &ask.id, &route(&o, 2), &random()).await?;
	end_on_failure(&guild, &first).await?;
	let worker = o.worker(2);
	let held = take(&worker, &first).await?;
	let until = WaitFor::Children { or_failed: false };
	let pause = Pause { until, continuation: Some("next page".into()), usage: None };
	assert_eq!(worker.pause_run(&held, &pause, &random()).await?.status, Status::Queued);
	let department = p.get_department(id, first.department_id.as_ref().unwrap()).await?;
	let members = Some(vec![Party::Member(o.workspace.escalation_contact.clone())]);
	let edit = UpdateDepartment { members, ..Default::default() };
	p.update_department(id, &department.id, department.revision, &edit, &random()).await?;
	let item = p.get_work_item(id, first.id.as_str()).await?;
	assert_eq!(item.status, Status::Failed);
	assert_eq!(item.failure.unwrap().code, "assignee_gone");
	assert_eq!(p.get_contract_run(id, &first.root_id).await?.state, ContractRunState::Stopped);
	follows(&o, &first.root_id).await?;
	guild.clean().await
}

async fn next_check_attempt(guild: &Guild, o: &Office, item: &WorkItem) -> Outcome {
	assert_eq!(item.status, Status::Queued);
	assert_eq!(item.holds, [Hold::NotBefore]);
	let delay = match item.attempts {
		1 => 10_000,
		2 => 60_000,
		_ => panic!("unexpected retry"),
	};
	let id = &o.workspace.id;
	let due = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1);
	guild
		.edit_due(("work_items", "i.wake"), &format!("{id}/{}", item.id), due, |doc| {
			assert_eq!(doc["ready_ms"], item.updated_at.0.as_millisecond() + delay);
			assert_eq!(doc["wake_ms"], doc["ready_ms"]);
			doc["ready_ms"] = due.as_millisecond().into();
			doc["wake_ms"] = due.as_millisecond().into();
		})
		.await?;
	until("next check attempt", 20, async || {
		Ok(o.person.get_work_item(id, item.id.as_str()).await?.holds.is_empty().then_some(()))
	})
	.await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retryable_check_waits_for_a_person_before_the_program_hears_an_answer() -> Outcome {
	use guild_client::contract::ask::StopReason;

	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let items = children(&o, &root.id).await?;
	let check = &items[1];
	let reviewer = o.worker(1);
	let yes = submit(json!({"approved":true,"commit":"a".repeat(40)}));
	reviewer.submit_run(&take(&reviewer, &items[2]).await?, &yes, &random()).await?;
	let before = p.get_contract_run(id, &root.id).await?;
	let worker = o.worker(0);
	for attempt in 1..=3 {
		let held = take(&worker, check).await?;
		let failure = Failure { code: "unavailable".into(), message: format!("Tool missing on attempt {attempt}") };
		let fail = Fail { failure, retryable: true, usage: None };
		let item = worker.fail_run(&held, &fail, &random()).await?;
		assert_eq!(item.id, check.id);
		assert_eq!(item.attempts, attempt);
		assert_eq!(p.get_contract_run(id, &root.id).await?, before);
		if attempt < 3 {
			next_check_attempt(&guild, &o, &item).await?;
			continue;
		}
		assert_eq!(item.status, Status::Waiting);
		assert_eq!(p.list_runs(id, &item.id, &PageQuery::default()).await?.items.len(), 3);
		let Some(WaitFor::Decision { ask_id }) = item.waiting_for else { panic!() };
		let query = AskQuery { work_item_id: Some(item.id), ..Default::default() };
		let ask = p.list_asks(id, &query).await?.items.remove(0);
		let AskBody::Decision { reason: StopReason::Attempts, detail, .. } = ask.body else { panic!() };
		let answer = Answer::Decision { choice: Choice::Cancel, assignee: None, note: String::new() };
		p.answer_ask(id, &ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
		let entries = p.list_contract_history(id, &root.id, &PageQuery::default()).await?.items;
		let events: Vec<_> = entries
			.iter()
			.filter_map(|e| e.body.as_ref())
			.filter(|body| body.get("order") == Some(&json!(2)))
			.collect();
		assert_eq!(events.len(), 1);
		let event = BASE64_STANDARD.decode(events[0]["event"].as_str().unwrap())?;
		assert!(matches!(
			guild_contract_kit::wire::decode_event(&event).unwrap().what,
			guild_contract_kit::kit::What::Failed
		));
		assert_eq!(children(&o, &root.id).await?.len(), 4);
		let detail = detail.expect("the decision needs the last runner failure");
		for part in ["Check", "Tool missing on attempt 3", "log", held.run_id.as_str()] {
			assert!(detail.contains(part), "{detail}");
		}
	}
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_question_names_the_check_after_three_expired_leases() -> Outcome {
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let check = children(&o, &root.id).await?.remove(1);
	for attempt in 1..=3 {
		let held = take(&o.worker(0), &check).await?;
		let past = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(60);
		guild
			.edit_due(("runs", "i.lease"), &format!("{id}/{}", held.run_id), past, |doc| {
				doc["run"]["lease_expires_at"] = past.to_string().into();
			})
			.await?;
		let item = until("lease expiry", 20, async || {
			let item = p.get_work_item(id, check.id.as_str()).await?;
			Ok((item.attempts == attempt).then_some(item))
		})
		.await?;
		if attempt < 3 {
			next_check_attempt(&guild, &o, &item).await?;
			continue;
		}
		assert_eq!(item.status, Status::Waiting);
		let query = AskQuery { work_item_id: Some(item.id), ..Default::default() };
		let ask = p.list_asks(id, &query).await?.items.remove(0);
		let AskBody::Decision { detail, .. } = ask.body else { panic!() };
		let detail = detail.expect("missing reason for the expired check");
		for part in ["Check", "runner stopped answering", held.run_id.as_str()] {
			assert!(detail.contains(part), "{detail}");
		}
	}
	guild.clean().await
}
