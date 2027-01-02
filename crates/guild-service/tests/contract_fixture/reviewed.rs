use super::{reviewed_setup::*, *};
use guild_client::contract::{
	ask::{AskState, Choice, PassAsk, PassReason, StopReason, Verdict},
	common::Party,
	org::{PutMember, Role},
	runtime::{RuntimeVisibility, UpdateRuntime},
};

const COMMIT: &str = "0123456789012345678901234567890123456789";
const MERGED: &str = "ababcdefababcdefababcdefababcdefababcdef";

async fn step(o: &Office, root: &WorkItem, number: u32) -> Outcome<WorkItem> {
	let items = children(o, &root.id).await?;
	Ok(items
		.into_iter()
		.rev()
		.find(|i| i.step.as_ref().unwrap().step == Some(number) && !i.status.is_terminal())
		.ok_or_else(|| format!("no open step {number}"))?)
}

async fn answer(o: &Office, root: &WorkItem, number: u32, worker: usize, values: Value) -> Outcome<WorkItem> {
	let item = step(o, root, number).await?;
	let client = o.worker(worker);
	let mut result = submit(values);
	if number == 1 {
		result.result.summary = "A plan\nwith a test".into();
	}
	Ok(client.submit_run(&take(&client, &item).await?, &result, &random()).await?)
}

async fn check(o: &Office, root: &WorkItem, number: u32, command: &str, exit: u32, text: &str) -> Outcome<WorkItem> {
	let commit = if matches!(number, 13 | 14) { MERGED } else { COMMIT };
	let mut values =
		json!({"command":command,"exit_code":exit,"commit":commit,"duration_ms":1,"output_sha256":"a".repeat(64)});
	if !text.is_empty() {
		values["report"] = json!(text);
	}
	answer(o, root, number, 0, values).await
}

fn built_values() -> Value {
	json!({"commit":COMMIT, "link":"https://example.org/change",
		"failed_before":"Empty input failed", "evidence":"The empty case passes"})
}

async fn to_reviews(o: &Office, root: &WorkItem) -> Outcome {
	answer(o, root, 1, 4, plan_values()).await?;
	answer(o, root, 2, 1, json!({"approved":true})).await?;
	answer(o, root, 3, 4, built_values()).await?;
	for (number, command) in [(4, "test"), (5, "prove"), (6, "rules")] {
		check(o, root, number, command, 0, if number == 5 { "Length preserved" } else { "" }).await?;
	}
	Ok(())
}

async fn to_risks(o: &Office, root: &WorkItem) -> Outcome {
	to_reviews(o, root).await?;
	for (number, worker, text) in [(7, 1, "Read it\nLooks good"), (8, 2, "Tried both paths")] {
		answer(o, root, number, worker, json!({"commit":COMMIT,"approved":true,"findings":text})).await?;
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn judge_must_be_one_independent_agent_at_approval_and_start() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let agent = Party::Agent(o.agents[3].id.clone());
	let team =
		serde_json::from_value(json!({"name":"Review","leader":leads(&agent),"members":[agent],"routing":"open"}))?;
	let team = p.create_department(id, &team, &random()).await?;
	let mut wrong = approval.clone();
	wrong.roles.insert("approver".into(), approval.roles["judge"].clone());
	assert_eq!(p.approve_contract(id, &cid, 1, &wrong).await.unwrap_err().code(), Some(ErrorCode::InvalidRequest));
	for bad in [approval.roles["approver"].clone(), Assignee::from(team.id)] {
		let mut wrong = approval.clone();
		wrong.roles.insert("judge".into(), bad.clone());
		assert_eq!(p.approve_contract(id, &cid, 1, &wrong).await.unwrap_err().code(), Some(ErrorCode::InvalidRequest));
		p.approve_contract(id, &cid, 1, &approval).await?;
		guild.edit("contracts", &format!("{id}/{cid}"), |doc| doc["approval"]["roles"]["judge"] = json!(bad)).await?;
		assert_eq!(
			p.start_contract(id, &cid, &needs(false, true), &random()).await.unwrap_err().code(),
			Some(ErrorCode::InvalidRequest)
		);
	}
	for role in ["planner", "builder", "reader", "breaker", "merger"] {
		let mut wrong = approval.clone();
		wrong.roles.insert(role.into(), approval.roles["judge"].clone());
		assert_eq!(
			p.approve_contract(id, &cid, 1, &wrong).await.unwrap_err().code(),
			Some(ErrorCode::NotIndependent),
			"{role}"
		);
		p.approve_contract(id, &cid, 1, &approval).await?;
		guild
			.edit("contracts", &format!("{id}/{cid}"), |doc| doc["approval"]["roles"][role] = json!(wrong.roles[role]))
			.await?;
		assert_eq!(
			p.start_contract(id, &cid, &needs(false, true), &random()).await.unwrap_err().code(),
			Some(ErrorCode::NotIndependent),
			"{role}"
		);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn why_a_merge_question_uses_the_declared_vote_input() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	p.approve_contract(id, &cid, 1, &approval).await?;
	let mut input = needs(false, false);
	input.needs.insert("vote".into(), json!(true));
	let root = p.start_contract(id, &cid, &input, &random()).await?;
	to_risks(&o, &root).await?;
	let question = step(&o, &root, 11).await?;
	why(&question, "Every check and review that ran passed, and this run asks before every merge.");
	choose(&o, &question, "Yes").await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_briefing_names_the_vote_input_and_both_checks() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let root = begin(&o, &cid, &approval, false, true).await?;
	to_risks(&o, &root).await?;
	check(&o, &root, 19, "keeps_data", 0, "Data kept").await?;
	check(&o, &root, 10, "safe", 0, "Everything passed").await?;
	let merge = step(&o, &root, 12).await?;
	assert!(
		merge.goal.contains(
			"No person has to approve: safe and keeps_data passed for this commit, and the run was started with vote = no."
		),
		"{}",
		merge.goal
	);
	follows(&o, &root.id).await?;
	guild.clean().await
}

async fn failure(o: &Office, item: &WorkItem, worker: usize, retryable: bool, message: &str) -> Outcome<WorkItem> {
	let client = o.worker(worker);
	let held = take(&client, item).await?;
	let failure = Failure { code: "unavailable".into(), message: message.into() };
	let fail = Fail { failure, retryable, usage: None };
	let key = random();
	let failed = client.fail_run(&held, &fail, &key).await?;
	assert_eq!(client.fail_run(&held, &fail, &key).await?, failed);
	Ok(failed)
}

#[tokio::test(flavor = "multi_thread")]
async fn both_risks_must_answer_and_only_data_protection_can_enable_the_judge() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	for (data_first, delegate, data, safe, next) in [
		(true, true, "Data kept", "", 18),
		(false, true, "", "Risk passed", 11),
		(false, true, "Data kept", "unavailable", 18),
		(true, true, "unavailable", "Risk passed", 11),
		(true, false, "Data kept", "Risk found", 11),
	] {
		let root = begin(&o, &cid, &approval, false, delegate).await?;
		to_risks(&o, &root).await?;
		let mut pair = [(10, "safe", safe), (19, "keeps_data", data)];
		if data_first {
			pair.reverse();
		}
		for (i, (number, command, report)) in pair.into_iter().enumerate() {
			let order = step(&o, &root, number).await?;
			if report == "unavailable" {
				failure(&o, &order, 0, false, "Could not start\nTool missing").await?;
			} else {
				check(&o, &root, number, command, u32::from(report == "Risk found"), report).await?;
			}
			if report.is_empty() {
				let graph = p.get_contract_graph(id, &root.id).await?;
				let node = graph.nodes.iter().find(|n| n.work_item_id.as_ref() == Some(&order.id)).unwrap();
				assert_eq!(json!(node.evidence)["reason"], "no report");
			}
			if i == 0 {
				assert_eq!(p.get_contract_run(id, &root.id).await?.steps.open, 1);
				assert_eq!(children(&o, &root.id).await?.len(), 10);
			}
		}
		let order = step(&o, &root, next).await?;
		let goal = &order.goal;
		for evidence in [COMMIT, "> A plan\n> with a test", "> Read it\n> Looks good", "Tried both paths", data, safe] {
			let expected = match evidence {
				"" => "no report",
				"unavailable" => "> Could not start\n> Tool missing",
				text => text,
			};
			assert!(goal.contains(expected), "missing {expected} in {goal}");
		}
		if next == 18 {
			assert_eq!(order.assignee.as_ref(), Some(&approval.roles["judge"]));
			let judge = o.worker(3);
			let reviews: Vec<_> = children(&o, &root.id)
				.await?
				.into_iter()
				.filter(|item| matches!(item.step.as_ref().unwrap().step, Some(7 | 8)))
				.collect();
			assert_eq!(reviews.len(), 2);
			let claim_judge = async || judge.claim_work_item(id, &order.id, &claim(None), &random()).await;
			let (left, right) = tokio::join!(claim_judge(), claim_judge());
			assert_ne!(left.is_ok(), right.is_ok());
			let brief = left.or(right)?;
			let goal = &brief.work_item.goal;
			assert!(!goal.contains("Why you are asked"));
			assert!(goal.contains("What was found about it:\n- Check the risks of merging this commit"), "{goal}");
			for review in &reviews {
				assert!(brief.work_item.goal.contains(&review.key));
				let full = judge.get_work_item(id, &review.key).await?;
				assert_eq!(full.result, review.result);
			}
			let held = Held::from(&brief);
			let wrong = submit(json!({"approved":true,"commit":MERGED}));
			assert!(judge.submit_run(&held, &wrong, &random()).await.is_err());
			let result = submit(json!({"approved":true,"commit":COMMIT,"findings":"The risk is limited"}));
			let key = random();
			let saved = judge.submit_run(&held, &result, &key).await?;
			assert_eq!(judge.submit_run(&held, &result, &key).await?, saved);
			for review in &reviews {
				assert!(judge.get_work_item(id, &review.key).await.is_err());
			}
			let merge = step(&o, &root, 12).await?;
			assert!(merge.goal.contains("Approved by") && merge.goal.contains("The risk is limited"), "{}", merge.goal);
			assert!(!merge.goal.contains("No person has to approve"));
			let part = CreateWorkItem { parent_id: Some(merge.id.clone()), ..o.task(3) };
			assert_eq!(
				p.create_work_item(id, &part, &random()).await.unwrap_err().code(),
				Some(ErrorCode::NotIndependent)
			);
		} else {
			choose(&o, &order, "Yes").await?;
			assert!(step(&o, &root, 12).await?.goal.contains("a person"));
		}
		follows(&o, &root.id).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_replan_carries_the_note_and_it_is_not_a_choice() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let root = begin(&o, &cid, &approval, true, true).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	answer(&o, &root, 1, 4, plan_values()).await?;
	answer(&o, &root, 2, 1, json!({"approved":true,"findings":"Challenge passed"})).await?;
	let vote = step(&o, &root, 17).await?;
	let ask = p.list_asks(id, &AskQuery { work_item_id: Some(vote.id), ..Default::default() }).await?.items.remove(0);
	let note = format!("Revise\n{}", "字".repeat(1993));
	let request = |text: &str, note: &str| {
		serde_json::from_value::<AnswerAsk>(json!({"answer":{"kind":"question","text":text,"note":note}})).unwrap()
	};
	for invalid in [request("", "Plan again"), request("Stop", &note), request("Plan again", &format!("{note}!"))] {
		assert!(p.answer_ask(id, &ask.id, &invalid, &random()).await.is_err());
	}
	let key = random();
	let again = request("Plan again", &note);
	let saved = p.answer_ask(id, &ask.id, &again, &key).await?;
	assert_eq!(p.answer_ask(id, &ask.id, &again, &key).await?, saved);
	assert_eq!(json!(saved.answer)["note"], note);
	let plan = step(&o, &root, 1).await?;
	let brief = o.worker(4).claim_work_item(id, &plan.id, &claim(None), &random()).await?;
	let goal = &brief.work_item.goal;
	assert!(
		goal.contains("> Revise\n> 字") && goal.contains("Challenge passed") && goal.contains("> A plan"),
		"{goal}"
	);
	assert!(goal.chars().count() <= 16_000);
	let mut revised = submit(plan_values());
	revised.result.summary = "Revised plan".into();
	o.worker(4).submit_run(&Held::from(&brief), &revised, &random()).await?;
	let challenge = step(&o, &root, 2).await?;
	let review = o.worker(1).claim_work_item(id, &challenge.id, &claim(None), &random()).await?;
	let goal = &review.work_item.goal;
	assert!(goal.contains("Revised plan") && goal.contains("Plan again"), "{goal}");
	for stale in ["Challenge passed", "Confirm the difference", "A plan"] {
		assert!(!goal.contains(stale), "{goal}");
	}
	assert!(goal.contains("> Revise\n> 字"), "{goal}");
	let changes = submit(json!({"approved":false,"findings":"Include the edge cases"}));
	o.worker(1).submit_run(&Held::from(&review), &changes, &random()).await?;
	let third = step(&o, &root, 1).await?;
	let brief = o.worker(4).claim_work_item(id, &third.id, &claim(None), &random()).await?;
	let check_feedback = |goal: &str| {
		assert!(goal.contains("Plan again") && goal.contains("> Revise\n> 字"), "{goal}");
		assert!(goal.contains("Include the edge cases") && !goal.contains("A plan"), "{goal}");
	};
	check_feedback(&brief.work_item.goal);
	let mut final_plan = submit(plan_values());
	final_plan.result.summary = "Last plan".into();
	o.worker(4).submit_run(&Held::from(&brief), &final_plan, &random()).await?;
	let challenge = step(&o, &root, 2).await?;
	let review = o.worker(1).claim_work_item(id, &challenge.id, &claim(None), &random()).await?;
	let goal = &review.work_item.goal;
	check_feedback(goal);
	assert!(goal.contains("a new plan, so check all of it") && !goal.contains("Confirm the difference"), "{goal}");
	o.worker(1).submit_run(&Held::from(&review), &submit(json!({"approved":true})), &random()).await?;
	let vote = step(&o, &root, 17).await?;
	let ask = p.list_asks(id, &AskQuery { work_item_id: Some(vote.id), ..Default::default() }).await?.items.remove(0);
	let AskBody::Question { text, choices, .. } = ask.body else { panic!("expected a question") };
	let expected = format!(
		"Shall we build this plan?\n\n\
		Why you are asked:\nThe plan is waiting for your answer.\n\n\
		Your role: approver. When asked, decide whether to build the plan or request another one. \
		Decide on the exact commit before a merge. If the run gets stuck, you may be asked who takes over.\n\n\
		You can no longer ask for another plan. Choose one of the offered answers.\n\n\
		What it is about:\nOrder 6, Plan ({}), by \"worker 4\": completed.\n\
		Summary: Last plan\npurpose: Keep the last entry\ninvariants: Preserve order\nproofs: Length\n\
		tests: Round trip\nassumptions: Valid input\nfalsifier: A missing entry\n\n\
		What was found about it:\n- Challenge the plan ({}), by \"worker 1\": approved.\nFindings: Ready\n\n\
		What this run is for:\ngoal: Try a change\nshow_plan: yes\nvote: no\nagents_decide: yes",
		third.key, challenge.key
	);
	assert_eq!(text, expected);
	assert_eq!(vote.goal, expected);
	assert_eq!(choices, ["Stop", "Build it"]);
	let graph = p.get_contract_graph(id, &root.id).await?;
	let node = graph.nodes.iter().find(|n| n.ask_id.as_ref() == Some(&ask.id)).unwrap();
	assert_eq!(node.options, choices);
	assert!(p.answer_ask(id, &ask.id, &request("Plan again", "try again"), &random()).await.is_err());
	p.answer_ask(
		id,
		&ask.id,
		&AnswerAsk { answer: Answer::Question { text: "Build it".into(), note: None }, usage: None },
		&random(),
	)
	.await?;
	let build = step(&o, &root, 3).await?;
	assert!(!build.goal.contains("Revise"));
	let entries = p.list_contract_history(id, &root.id, &PageQuery::default()).await?;
	assert!(!serde_json::to_string(&entries.items)?.contains("Revise"));
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_returns_name_each_plan_and_who_decided_when() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let root = begin(&o, &cid, &approval, true, true).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let approver = p.list_members(id, &PageQuery::default()).await?.items.remove(0).display_name;
	let mut plan = answer(&o, &root, 1, 4, plan_values()).await?;
	let mut returns = vec![];
	let challenger = o.worker(1);
	answer(&o, &root, 2, 1, json!({"approved":true})).await?;
	for note in [None, Some("Describe the tests")] {
		let vote = step(&o, &root, 17).await?;
		let query = AskQuery { work_item_id: Some(vote.id), ..Default::default() };
		let ask = p.list_asks(id, &query).await?.items.remove(0);
		let choice = Answer::Question { text: "Plan again".into(), note: note.map(String::from) };
		let saved = p.answer_ask(id, &ask.id, &AnswerAsk { answer: choice, usage: None }, &random()).await?;
		let at = saved.answered_at.unwrap().0;
		let key = plan.key;
		let mut decision = format!(
			"Decided in this run: Shall we build this plan? Plan again, by {approver:?}, \
			a person, on {at}. This decision concerns plan {key}."
		);
		if let Some(note) = note {
			decision.push_str(&format!("\n\nFeedback for plan {key}: {note}"));
		}
		returns.push((key, decision));
		plan = answer(&o, &root, 1, 4, plan_values()).await?;
		let challenge = step(&o, &root, 2).await?;
		let brief = challenger.claim_work_item(id, &challenge.id, &claim(None), &random()).await?;
		for (key, decision) in &returns {
			for goal in [&plan.goal, &brief.work_item.goal] {
				assert!(goal.contains(decision), "{goal}");
			}
			assert_eq!(challenger.get_work_item(id, key).await.unwrap_err().code(), Some(ErrorCode::NotFound));
		}
		challenger.submit_run(&Held::from(&brief), &submit(json!({"approved":true})), &random()).await?;
	}
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_checks_that_each_decision_has_a_question_of_its_own() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let root = begin(&o, &cid, &approval, true, true).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	for round in 0..2 {
		answer(&o, &root, 1, 4, plan_values()).await?;
		answer(&o, &root, 2, 1, json!({"approved":true})).await?;
		let vote = step(&o, &root, 17).await?;
		if round == 0 {
			choose(&o, &vote, "Plan again").await?;
		}
	}
	follows(&o, &root.id).await?;
	let key = format!("{id}/{}", root.id);
	let steps = guild.all("contract_runs").await?[0]["steps"].clone();
	assert!(steps[2]["ask"].is_string() && steps[5]["ask"].is_string() && steps[2]["ask"] != steps[5]["ask"]);
	guild.edit("contract_runs", &key, |doc| doc["steps"][5]["ask"] = steps[2]["ask"].clone()).await?;
	assert!(!p.verify_contract_run(id, &root.id).await?.ok);
	guild.edit("contract_runs", &key, |doc| doc["steps"] = steps.clone()).await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}

fn stopped_output(result: Option<Submission>) -> Value {
	let output = result.unwrap().output.unwrap();
	let mut spec: Value = serde_json::from_str(include_str!("../../../../spec/openapi.json")).unwrap();
	spec["$ref"] = json!("#/components/schemas/StoppedResult");
	for schema in spec["components"]["schemas"].as_object_mut().unwrap().values_mut() {
		if schema.get("properties").is_some() {
			schema["additionalProperties"] = json!(false);
		}
	}
	let validator = jsonschema::validator_for(&spec).unwrap();
	if let Err(error) = validator.validate(&output) {
		panic!("{}: {error}", error.instance_path());
	}
	assert!(output.to_string().len() <= MAX_JSON_BYTES);
	output
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_result_includes_the_plan_decision() -> Outcome {
	let (guild, o) = with_agents(1, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let root = begin(&o, &cid, &approval, true, true).await?;
	answer(&o, &root, 1, 4, plan_values()).await?;
	answer(&o, &root, 2, 1, json!({"approved":true})).await?;
	let vote = step(&o, &root, 17).await?;
	choose(&o, &vote, "Stop").await?;
	let output = stopped_output(o.person.get_work_item(&o.workspace.id, &root.key).await?.result);
	let point = &output["open_points"][0];
	assert_eq!(point["work_item_id"], json!(vote.id));
	assert_eq!(point["reason"], "Stop");
	assert!(point.get("run_id").is_none() && point.get("log").is_none());
	assert!(point.get("cut").is_none());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn exhausted_attempts_deliver_one_failure_only_with_delegation() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	for delegate in [false, true] {
		let root = begin(&o, &cid, &approval, false, delegate).await?;
		let plan = step(&o, &root, 1).await?;
		let mut last = None;
		for attempt in 1..=3 {
			let item = failure(&o, &plan, 4, true, &format!("Failure {attempt}")).await?;
			if attempt < 3 {
				next_check_attempt(&guild, &o, &item).await?;
			} else {
				last = Some(item);
			}
		}
		let last = last.unwrap();
		let events = p.list_contract_history(id, &root.id, &PageQuery::default()).await?.items;
		assert_eq!(events.iter().filter(|e| e.kind == ChainKind::Event).count(), usize::from(delegate));
		let result = p.get_work_item(id, &root.key).await?.result;
		if delegate {
			assert_eq!(last.status, Status::Failed);
			assert_eq!(p.get_contract_run(id, &root.id).await?.state, ContractRunState::Stopped);
			assert!(events.last().unwrap().body.as_ref().unwrap().get("result_of").is_none());
			let output = stopped_output(result);
			let point = &output["open_points"][0];
			assert_eq!(point["step"], "Plan");
			assert_eq!(point["reason"], "Failure 3");
			assert_eq!(point["item"], format!("/v1/workspaces/{id}/work-items/{}", plan.id));
			assert!(point["run_id"].is_string());
			assert!(point["log"].as_str().unwrap().ends_with("/log"));
			assert!(output.get("omitted").is_none());
			guild
				.edit("work_items", &format!("{id}/{}", plan.id), |doc| {
					doc["item"]["failure"]["message"] = json!("x".repeat(MAX_JSON_BYTES));
				})
				.await?;
			let short = stopped_output(p.get_work_item(id, &root.key).await?.result);
			assert_eq!(short["open_points"], json!([]));
			assert_eq!(short["omitted"], 1);
		} else {
			assert_eq!(last.status, Status::Waiting);
			assert!(result.is_none());
		}
		follows(&o, &root.id).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_result_shows_only_visible_open_findings_and_merges() -> Outcome {
	let (guild, o) = with_agents(2, 6).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let root = begin(&o, &cid, &approval, false, true).await?;
	to_risks(&o, &root).await?;
	check(&o, &root, 10, "safe", 1, "Risk accepted at merge").await?;
	check(&o, &root, 19, "keeps_data", 0, "Data kept").await?;
	answer(&o, &root, 18, 3, json!({"approved":true,"commit":COMMIT,"findings":"Limited impact"})).await?;
	let merge = answer(&o, &root, 12, 4, json!({"commit":MERGED})).await?;
	let full = step(&o, &root, 13).await?;
	for item in [&root, &full] {
		p.put_participant(id, &item.id, o.agents[5].id.as_str()).await?;
	}
	failure(&o, &full, 0, false, "Cannot confirm the merge").await?;
	let deploy = check(&o, &root, 14, "deployed", 1, &"字".repeat(682)).await?;
	let visible = stopped_output(p.get_work_item(id, &root.key).await?.result);
	assert_eq!(visible["partial"], false);
	assert!(!visible.to_string().contains("Risk accepted at merge"));
	assert_eq!(visible["merges"][0]["commit"], MERGED);
	assert_eq!(visible["merges"][0]["work_item_id"], json!(merge.id));
	assert_eq!(visible["open_points"].as_array().unwrap().len(), 2);
	assert!(visible.to_string().contains("Cannot confirm the merge"));
	assert_eq!(visible["open_points"][1]["report"], "字".repeat(682));
	let guest = o.worker(5);
	let restricted = stopped_output(guest.get_work_item(id, &root.key).await?.result);
	assert_eq!(restricted["open_points"].as_array().unwrap().len(), 1);
	assert_eq!(restricted["partial"], true);
	assert_eq!(restricted["merges"], json!([]));
	for hidden in [MERGED, deploy.id.as_str(), merge.id.as_str(), "字"] {
		assert!(!restricted.to_string().contains(hidden));
	}
	follows(&o, &root.id).await?;
	guild.edit("contract_runs", &format!("{id}/{}", root.id), |doc| doc["adopted"] = json!(1)).await?;
	assert!(!p.verify_contract_run(id, &root.id).await?.ok);
	guild.edit("contract_runs", &format!("{id}/{}", root.id), |doc| doc["erased"] = json!(true)).await?;
	assert!(p.get_work_item(id, &root.key).await?.result.is_none());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn earlier_attempts_and_parts_count_at_judge_claim_and_answer() -> Outcome {
	let (guild, o) = with_agents(2, 6).await?;
	let (cid, mut approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let members = [1, 3, 5].map(|n| Party::Agent(o.agents[n].id.clone()));
	let team =
		serde_json::from_value(json!({"name":"Read","leader":leads(&members[0]),"members":members,"routing":"open"}))?;
	let team = p.create_department(id, &team, &random()).await?;
	approval.roles.insert("reader".into(), Assignee::from(team.id.clone()));
	for before_claim in [true, false] {
		let root = begin(&o, &cid, &approval, false, true).await?;
		to_reviews(&o, &root).await?;
		let read = step(&o, &root, 7).await?;
		let judge = o.worker(3);
		assert_eq!(
			judge.claim_work_item(id, &read.id, &claim(None), &random()).await.unwrap_err().code(),
			Some(ErrorCode::NotIndependent)
		);
		let task = CreateWorkItem { parent_id: Some(read.id.clone()), ..o.task(5) };
		let part = p.create_work_item(id, &task, &random()).await?;
		let task = CreateWorkItem { parent_id: Some(part.id.clone()), ..o.task(3) };
		assert_eq!(p.create_work_item(id, &task, &random()).await.unwrap_err().code(), Some(ErrorCode::NotIndependent));
		let helper = o.worker(5);
		helper.submit_run(&take(&helper, &part).await?, &submit(json!({})), &random()).await?;
		let earlier = failure(&o, &read, 5, true, "Try again").await?;
		next_check_attempt(&guild, &o, &earlier).await?;
		for (n, worker) in [(7, 1), (8, 2)] {
			answer(&o, &root, n, worker, json!({"approved":true,"commit":COMMIT})).await?;
		}
		check(&o, &root, 19, "keeps_data", 0, "Data kept").await?;
		check(&o, &root, 10, "safe", 1, "Risk found").await?;
		let order = step(&o, &root, 18).await?;
		let bind = async |assignee: &Assignee| {
			guild
				.edit("contract_runs", &format!("{id}/{}", root.id), |doc| {
					doc["approval"]["roles"]["judge"] = json!(assignee)
				})
				.await
		};
		bind(&approval.roles["reader"]).await?;
		assert!(take(&judge, &order).await.is_err());
		bind(&approval.roles["judge"]).await?;
		let runs = p.list_runs(id, &read.id, &PageQuery::default()).await?.items;
		let prior = runs.iter().find(|r| r.state == RunState::Failed).unwrap();
		let holder = async |n: usize| {
			guild
				.edit("runs", &format!("{id}/{}", prior.id), |doc| {
					doc["run"]["holder"] = json!(Party::Agent(o.agents[n].id.clone()))
				})
				.await
		};
		if before_claim {
			holder(3).await?;
			assert!(take(&judge, &order).await.is_err());
			assert_eq!(p.get_work_item(id, order.id.as_str()).await?.status, Status::Failed);
			follows(&o, &root.id).await?;
			continue;
		}
		let held = take(&judge, &order).await?;
		holder(3).await?;
		let result = submit(json!({"approved":true,"commit":COMMIT}));
		assert_eq!(
			judge.submit_run(&held, &result, &random()).await.unwrap_err().code(),
			Some(ErrorCode::NotIndependent)
		);
		holder(5).await?;
		bind(&approval.roles["reader"]).await?;
		assert!(judge.submit_run(&held, &result, &random()).await.is_err());
		bind(&approval.roles["judge"]).await?;
		judge.submit_run(&held, &result, &random()).await?;
		follows(&o, &root.id).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_who_waits_or_refuses_never_gets_a_fallback_vote() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let root = begin(&o, &cid, &approval, false, true).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	to_risks(&o, &root).await?;
	check(&o, &root, 10, "safe", 1, "Risk found").await?;
	check(&o, &root, 19, "keeps_data", 0, "Data kept").await?;
	let judge = step(&o, &root, 18).await?;
	assert_eq!(judge.status, Status::Queued);
	assert!(judge.unclaimed_until.is_some());
	assert_eq!(p.get_contract_run(id, &root.id).await?.steps.open, 1);
	let query = AskQuery { work_item_id: Some(judge.id.clone()), ..Default::default() };
	assert!(p.list_asks(id, &query).await?.items.is_empty());
	expire_unclaimed(&guild, &judge).await?;
	let notice = until("waiting for the judge", 20, async || Ok(p.list_asks(id, &query).await?.items.pop())).await?;
	let AskBody::Decision { reason, options, .. } = notice.body else { panic!("unexpected vote") };
	assert_eq!(reason, guild_client::contract::ask::StopReason::Unclaimed);
	assert_eq!(options, [Choice::Continue, Choice::Cancel]);
	assert_eq!(p.get_contract_run(id, &root.id).await?.steps.open, 1);
	let answer_again = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	p.answer_ask(id, &notice.id, &AnswerAsk { answer: answer_again, usage: None }, &random()).await?;
	assert_eq!(step(&o, &root, 18).await?.assignee, judge.assignee);
	let text = "字".repeat(20000);
	answer(&o, &root, 18, 3, json!({"approved":false,"commit":COMMIT,"findings":text})).await?;
	let stopped = p.get_work_item(id, &root.key).await?;
	assert_eq!(stopped.contract.unwrap().state, ContractRunState::Stopped);
	let output = stopped_output(stopped.result);
	let last = output["open_points"].as_array().unwrap().last().unwrap();
	assert_eq!(last["commit"], COMMIT);
	assert_eq!(last["findings"], "字".repeat(500));
	assert_eq!(last["cut"], true);
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_repair_keeps_the_outstanding_review_and_excludes_the_judge() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let root = begin(&o, &cid, &approval, false, true).await?;
	to_reviews(&o, &root).await?;
	let read = answer(&o, &root, 7, 1, json!({"approved":false,"commit":COMMIT,"findings":"Missing test"})).await?;
	answer(&o, &root, 8, 2, json!({"approved":true,"commit":COMMIT})).await?;
	let repair = step(&o, &root, 9).await?;
	let part = CreateWorkItem { parent_id: Some(repair.id.clone()), ..o.task(3) };
	assert_eq!(p.create_work_item(id, &part, &random()).await.unwrap_err().code(), Some(ErrorCode::NotIndependent));
	failure(&o, &repair, 4, false, "Cannot repair").await?;
	let output = stopped_output(p.get_work_item(id, &root.key).await?.result);
	let points = output["open_points"].as_array().unwrap();
	assert_eq!(points.len(), 2);
	assert_eq!(points[0]["work_item_id"], json!(read.id));
	assert_eq!(points[0]["findings"], "Missing test");
	assert_eq!(points[0]["cut"], false);
	assert_eq!(points[0]["commit"], COMMIT);
	assert_eq!(points[1]["reason"], "Cannot repair");
	follows(&o, &root.id).await?;
	guild.clean().await
}

async fn part_parent(number: u32) -> Outcome<(Guild, Office, WorkItem, WorkItem)> {
	let (guild, o) = with_agents(2, 8).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let root = begin(&o, &cid, &approval, false, true).await?;
	if number == 3 {
		answer(&o, &root, 1, 4, plan_values()).await?;
		answer(&o, &root, 2, 1, json!({"approved":true})).await?;
	} else {
		to_risks(&o, &root).await?;
	}
	let parent = step(&o, &root, number).await?;
	Ok((guild, o, root, parent))
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_judge_counts_separate_checks_of_parts_in_both_orders() -> Outcome {
	let (guild, o, root, order) = part_parent(10).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let part = CreateWorkItem { parent_id: Some(order.id), ..o.task(0) };
	let part = p.create_work_item(id, &part, &random()).await?;
	let worker = o.worker(0);
	worker.submit_run(&take(&worker, &part).await?, &submit(json!({})), &random()).await?;
	let review =
		|n| CreateWorkItem { checks_id: Some(part.id.clone()), blocked_by: vec![part.id.clone()], ..o.task(n) };
	let separate = p.create_work_item(id, &review(6), &random()).await?;
	let checker = o.worker(6);
	checker.submit_run(&take(&checker, &separate).await?, &submit(json!({})), &random()).await?;
	check(&o, &root, 19, "keeps_data", 0, "Data kept").await?;
	check(&o, &root, 10, "safe", 1, "Risk found").await?;
	let judge = step(&o, &root, 18).await?;
	let help = |n| CreateWorkItem { parent_id: Some(judge.id.clone()), ..o.task(n) };
	let refused = p.create_work_item(id, &help(6), &random()).await;
	assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::NotIndependent));
	let members = [5, 6].map(|n| Party::Agent(o.agents[n].id.clone()));
	let team = serde_json::from_value(
		json!({"name":"Checks","leader":leads(&members[0]),"members":members,"routing":"open"}),
	)?;
	let team = p.create_department(id, &team, &random()).await?;
	let queued = CreateWorkItem { assignee: Some(Assignee::from(team.id)), ..review(5) };
	let queued = p.create_work_item(id, &queued, &random()).await?;
	let task = p.create_work_item(id, &help(5), &random()).await?;
	let helper = o.worker(5);
	helper.submit_run(&take(&helper, &task).await?, &submit(json!({})), &random()).await?;
	let refused = helper.claim_work_item(id, &queued.id, &claim(None), &random()).await;
	assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::NotIndependent));
	checker.submit_run(&take(&checker, &queued).await?, &submit(json!({})), &random()).await?;
	for n in [3, 5] {
		let refused = p.create_work_item(id, &review(n), &random()).await;
		assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::NotIndependent));
	}
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_judge_keeps_judging_helpers_apart_from_later_checks() -> Outcome {
	let (guild, o, root, _) = part_parent(10).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	check(&o, &root, 19, "keeps_data", 0, "Data kept").await?;
	check(&o, &root, 10, "safe", 1, "Risk found").await?;
	let judge = step(&o, &root, 18).await?;
	let part = CreateWorkItem { parent_id: Some(judge.id), ..o.task(5) };
	let part = p.create_work_item(id, &part, &random()).await?;
	let helper = o.worker(5);
	helper.submit_run(&take(&helper, &part).await?, &submit(json!({})), &random()).await?;
	let review = CreateWorkItem { checks_id: Some(part.id), ..o.task(6) };
	let review = p.create_work_item(id, &review, &random()).await?;
	let checker = o.worker(6);
	checker.submit_run(&take(&checker, &review).await?, &submit(json!({})), &random()).await?;
	answer(&o, &root, 18, 3, json!({"approved":true,"commit":COMMIT,"findings":"Limited risk"})).await?;
	answer(&o, &root, 12, 4, json!({"commit":MERGED})).await?;
	let full = step(&o, &root, 13).await?;
	for n in [5, 6] {
		let part = CreateWorkItem { parent_id: Some(full.id.clone()), ..o.task(n) };
		let refused = p.create_work_item(id, &part, &random()).await;
		assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::NotIndependent));
	}
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_judge_keeps_one_check_on_one_side() -> Outcome {
	let (guild, o, root, build) = part_parent(3).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let part = async |n: usize, step: &WorkItem| -> Outcome<WorkItem> {
		let part = CreateWorkItem { parent_id: Some(step.id.clone()), ..o.task(n) };
		let part = p.create_work_item(id, &part, &random()).await?;
		let worker = o.worker(n);
		worker.submit_run(&take(&worker, &part).await?, &submit(json!({})), &random()).await?;
		Ok(part)
	};
	let members = [5, 6].map(|n| Party::Agent(o.agents[n].id.clone()));
	let team = serde_json::from_value(
		json!({"name":"Checks","leader":leads(&members[0]),"members":members,"routing":"open"}),
	)?;
	let team = p.create_department(id, &team, &random()).await?;
	let create = async |above: &WorkItem, checked: &WorkItem| -> Outcome<Option<ErrorCode>> {
		let task = CreateWorkItem {
			parent_id: Some(above.id.clone()),
			checks_id: Some(checked.id.clone()),
			assignee: Some(Assignee::from(team.id.clone())),
			..o.task(5)
		};
		match p.create_work_item(id, &task, &random()).await {
			Ok(made) => {
				let close = Close { outcome: CloseAs::Canceled, reason: "Withdrawn".into() };
				p.close_work_item(id, &made.id, &close, &random()).await?;
				Ok(None)
			}
			Err(refused) => Ok(refused.code()),
		}
	};
	let refused = Some(ErrorCode::NotIndependent);
	let built = part(5, &build).await?;
	answer(&o, &root, 3, 4, built_values()).await?;
	for (number, command) in [(4, "test"), (5, "prove"), (6, "rules")] {
		check(&o, &root, number, command, 0, if number == 5 { "Length preserved" } else { "" }).await?;
	}
	let read = step(&o, &root, 7).await?;
	let note = part(6, &read).await?;
	let mut found = vec![("a builder's part under a reader", create(&read, &built).await?, refused)];
	found.push(("a reader's part under the same reader", create(&read, &note).await?, None));
	for (number, worker) in [(7, 1), (8, 2)] {
		answer(&o, &root, number, worker, json!({"commit":COMMIT,"approved":true,"findings":"Read it"})).await?;
	}
	let risk = part(0, &step(&o, &root, 10).await?).await?;
	check(&o, &root, 19, "keeps_data", 0, "Data kept").await?;
	check(&o, &root, 10, "safe", 1, "Risk found").await?;
	let judge = step(&o, &root, 18).await?;
	found.push(("a check's part under the judge", create(&judge, &risk).await?, refused));
	let advice = part(7, &judge).await?;
	found.push(("the judge's part under the judge", create(&judge, &advice).await?, None));
	answer(&o, &root, 18, 3, json!({"approved":true,"commit":COMMIT,"findings":"Limited risk"})).await?;
	answer(&o, &root, 12, 4, json!({"commit":MERGED})).await?;
	let full = step(&o, &root, 13).await?;
	found.push(("the judge's part under a later check", create(&full, &advice).await?, refused));
	found.push(("a check's part under another check", create(&full, &risk).await?, None));
	for (what, got, wanted) in &found {
		assert_eq!(got, wanted, "{what}: {found:?}");
	}
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_judge_when_a_check_part_names_a_worker() -> Outcome {
	let (guild, o, _, check) = part_parent(10).await?;
	let part = CreateWorkItem { parent_id: Some(check.id), ..o.task(3) };
	let refused = o.person.create_work_item(&o.workspace.id, &part, &random()).await;
	assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::NotIndependent));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_judge_when_a_part_names_a_reviewer() -> Outcome {
	for (number, worker) in [(3, 4), (10, 0)] {
		let (guild, o, _, parent) = part_parent(number).await?;
		let judge = Party::Agent(o.agents[3].id.clone());
		let worker = o.worker(worker);
		let held = take(&worker, &parent).await?;
		let part = CreateWorkItem {
			parent_id: Some(parent.id),
			review: ReviewPolicy::Reviewer { reviewer: judge },
			..o.task(5)
		};
		let refused = worker.during(&held).create_work_item(&o.workspace.id, &part, &random()).await;
		assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::NotIndependent));
		guild.clean().await?;
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_judge_when_a_part_changes_reviewer() -> Outcome {
	for number in [3, 10] {
		let (guild, o, _, parent) = part_parent(number).await?;
		let judge = Party::Agent(o.agents[3].id.clone());
		let (id, p) = (&o.workspace.id, &o.person);
		let part = CreateWorkItem { parent_id: Some(parent.id), ..o.task(5) };
		let child = p.create_work_item(id, &part, &random()).await?;
		let part = CreateWorkItem { parent_id: Some(child.id), ..part };
		let child = p.create_work_item(id, &part, &random()).await?;
		let edit = UpdateWorkItem { review: Some(ReviewPolicy::Reviewer { reviewer: judge }), ..Default::default() };
		let refused = p.update_work_item(id, &child.id, child.revision, &edit, &random()).await;
		assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::NotIndependent));
		guild.clean().await?;
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_judge_when_the_service_selects_a_reviewer() -> Outcome {
	for number in [3, 10] {
		let (guild, o, _, parent) = part_parent(number).await?;
		let judge = Party::Agent(o.agents[3].id.clone());
		let (id, p) = (&o.workspace.id, &o.person);
		let team =
			serde_json::from_value(json!({"name":"Review","leader":leads(&judge),"members":[judge],"routing":"open"}))?;
		let team = p.create_department(id, &team, &random()).await?;
		let part = CreateWorkItem {
			parent_id: Some(parent.id),
			department_id: Some(team.id),
			review: ReviewPolicy::Leader { role: None },
			..o.task(5)
		};
		let child = p.create_work_item(id, &part, &random()).await?;
		let helper = o.worker(5);
		helper.submit_run(&take(&helper, &child).await?, &submit(json!({})), &random()).await?;
		let query = AskQuery { work_item_id: Some(child.id), ..Default::default() };
		let ask = p.list_asks(id, &query).await?.items.remove(0);
		assert_eq!(ask.to, Party::Member(o.workspace.escalation_contact.clone()));
		assert_eq!(ask.pass_reason, Some(PassReason::NotIndependent));
		guild.clean().await?;
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_judge_counts_check_part_workers_and_reviewers_at_claim() -> Outcome {
	for reviewed in [false, true] {
		let (guild, o, root, order) = part_parent(10).await?;
		let (id, p) = (&o.workspace.id, &o.person);
		let review = ReviewPolicy::Reviewer { reviewer: Party::Agent(o.agents[6].id.clone()) };
		let part = CreateWorkItem { parent_id: Some(order.id), review, ..o.task(5) };
		let part = p.create_work_item(id, &part, &random()).await?;
		let helper = o.worker(5);
		let held = take(&helper, &part).await?;
		helper.submit_run(&held, &submit(json!({})), &random()).await?;
		let query = AskQuery { work_item_id: Some(part.id), ..Default::default() };
		let ask = p.list_asks(id, &query).await?.items.remove(0);
		let answer = Answer::Review { verdict: Verdict::Approve, feedback: String::new() };
		o.worker(6).answer_ask(id, &ask.id, &AnswerAsk { answer, usage: None }, &random()).await?;
		check(&o, &root, 19, "keeps_data", 0, "Data kept").await?;
		check(&o, &root, 10, "safe", 1, "Risk found").await?;
		let order = step(&o, &root, 18).await?;
		let judge = Party::Agent(o.agents[3].id.clone());
		if reviewed {
			guild.edit("asks", &format!("{id}/{}", ask.id), |doc| doc["ask"]["answered_by"] = json!(judge)).await?;
		} else {
			guild.edit("runs", &format!("{id}/{}", held.run_id), |doc| doc["run"]["holder"] = json!(judge)).await?;
		}
		assert!(take(&o.worker(3), &order).await.is_err());
		assert_eq!(p.get_work_item(id, order.id.as_str()).await?.status, Status::Failed);
		guild.clean().await?;
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn replacing_a_part_reviewer_releases_the_other_review_in_the_same_call() -> Outcome {
	let (guild, o) = with_agents(2, 8).await?;
	let (cid, mut approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let reviewer = Party::Agent(o.agents[5].id.clone());
	let team = serde_json::from_value(
		json!({"name":"Break","leader":leads(&reviewer),"members":[reviewer],"routing":"open"}),
	)?;
	let team = p.create_department(id, &team, &random()).await?;
	approval.roles.insert("breaker".into(), Assignee::from(team.id));
	let root = begin(&o, &cid, &approval, false, true).await?;
	to_reviews(&o, &root).await?;
	let read = step(&o, &root, 7).await?;
	let part = CreateWorkItem { parent_id: Some(read.id), review: ReviewPolicy::Reviewer { reviewer }, ..o.task(6) };
	let part = p.create_work_item(id, &part, &random()).await?;
	let helper = o.worker(6);
	let mut part = helper.submit_run(&take(&helper, &part).await?, &submit(json!({})), &random()).await?;
	let mut holds = vec![step(&o, &root, 8).await?.holds];
	for n in [7, 5] {
		let review = ReviewPolicy::Reviewer { reviewer: Party::Agent(o.agents[n].id.clone()) };
		let edit = UpdateWorkItem { review: Some(review), ..Default::default() };
		part = p.update_work_item(id, &part.id, part.revision, &edit, &random()).await?;
		holds.push(step(&o, &root, 8).await?.holds);
	}
	let query = AskQuery { work_item_id: Some(part.id), state: Some(AskState::Open), ..Default::default() };
	let ask = p.list_asks(id, &query).await?.items.remove(0);
	let pass = PassAsk { reason: PassReason::NeedsPerson, note: None, usage: None };
	o.worker(5).pass_ask(id, &ask.id, ask.revision, &pass, &random()).await?;
	holds.push(step(&o, &root, 8).await?.holds);
	assert_eq!(holds, [vec![Hold::Capacity], vec![], vec![Hold::Capacity], vec![]]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_read_leaves_out_whoever_reviewed_a_part() -> Outcome {
	let (guild, o) = with_agents(2, 7).await?;
	let (cid, mut approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let members = [1, 5].map(|n| Party::Agent(o.agents[n].id.clone()));
	let team =
		serde_json::from_value(json!({"name":"Read","leader":leads(&members[0]),"members":members,"routing":"open"}))?;
	let team = p.create_department(id, &team, &random()).await?;
	approval.roles.insert("reader".into(), Assignee::from(team.id));
	let root = begin(&o, &cid, &approval, false, true).await?;
	answer(&o, &root, 1, 4, plan_values()).await?;
	answer(&o, &root, 2, 1, json!({"approved":true})).await?;
	let build = step(&o, &root, 3).await?;
	let part = CreateWorkItem { parent_id: Some(build.id.clone()), ..o.task(6) };
	let part = p.create_work_item(id, &part, &random()).await?;
	let reviewer = Party::Agent(o.agents[5].id.clone());
	let nested =
		CreateWorkItem { parent_id: Some(part.id.clone()), review: ReviewPolicy::Reviewer { reviewer }, ..o.task(6) };
	let nested = p.create_work_item(id, &nested, &random()).await?;
	let helper = o.worker(6);
	helper.submit_run(&take(&helper, &nested).await?, &submit(json!({})), &random()).await?;
	let query = AskQuery { work_item_id: Some(nested.id), ..Default::default() };
	let ask = p.list_asks(id, &query).await?.items.remove(0);
	let verdict = Answer::Review { verdict: Verdict::Approve, feedback: String::new() };
	o.worker(5).answer_ask(id, &ask.id, &AnswerAsk { answer: verdict, usage: None }, &random()).await?;
	helper.submit_run(&take(&helper, &part).await?, &submit(json!({})), &random()).await?;
	let built = json!({"commit":COMMIT, "link":"https://example.org/change",
		"failed_before":"Empty input failed", "evidence":"The empty case passes"});
	answer(&o, &root, 3, 4, built).await?;
	for (number, command) in [(4, "test"), (5, "prove"), (6, "rules")] {
		check(&o, &root, number, command, 0, if number == 5 { "Length preserved" } else { "" }).await?;
	}
	let read = step(&o, &root, 7).await?;
	let refused = o.worker(5).claim_work_item(id, &read.id, &claim(None), &random()).await;
	assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::NotIndependent));
	answer(&o, &root, 7, 1, json!({"approved":true,"commit":COMMIT})).await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_can_open_a_shortened_finding_by_its_id() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let root = begin(&o, &cid, &approval, false, true).await?;
	to_reviews(&o, &root).await?;
	let text = format!("{} Only for new accounts.", "a".repeat(600));
	let read = answer(&o, &root, 7, 1, json!({"approved":true,"commit":COMMIT,"findings":text})).await?;
	answer(&o, &root, 8, 2, json!({"approved":true,"commit":COMMIT,"findings":"Tried both paths"})).await?;
	check(&o, &root, 10, "safe", 1, "Risk found").await?;
	check(&o, &root, 19, "keeps_data", 0, "Data kept").await?;
	let order = step(&o, &root, 18).await?;
	let judge = o.worker(3);
	let brief = judge.claim_work_item(id, &order.id, &claim(None), &random()).await?;
	let goal = &brief.work_item.goal;
	assert!(!goal.contains("new accounts"), "{goal}");
	// A runner's tools take an id, and a judge cannot search the workspace.
	let named = goal.split_once(&format!("… (see {}, ", read.key)).and_then(|(_, rest)| rest.split_once(')'));
	let source: WorkItemId = serde_json::from_value(json!(named.expect("an id after the key").0))?;
	assert_eq!(source, read.id);
	assert_eq!(judge.get_work_item(id, source.as_str()).await?.result, read.result);
	let mut refusal = submit(json!({"approved":false,"commit":COMMIT,"findings":" "}));
	refusal.result.summary = "New accounts can lose data".into();
	judge.submit_run(&Held::from(&brief), &refusal, &random()).await?;
	let output = stopped_output(p.get_work_item(id, &root.key).await?.result);
	assert_eq!(output["open_points"].as_array().unwrap().last().unwrap()["findings"], "New accounts can lose data");
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_judge_can_open_a_finding_that_long_reports_push_out() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let root = begin(&o, &cid, &approval, false, true).await?;
	let plan = step(&o, &root, 1).await?;
	let mut result = submit(plan_values());
	result.result.summary = "p".repeat(2200);
	o.worker(4).submit_run(&take(&o.worker(4), &plan).await?, &result, &random()).await?;
	answer(&o, &root, 2, 1, json!({"approved":true})).await?;
	let built = json!({"commit":COMMIT, "link":"https://example.org/change",
		"failed_before":"Empty input failed", "evidence":"The empty case passes"});
	answer(&o, &root, 3, 4, built).await?;
	// Every line of a report becomes a quotation, so this one more than doubles.
	let report = "ok\n\n\n".repeat(392);
	for (number, command) in [(4, "test"), (5, "prove"), (6, "rules")] {
		check(&o, &root, number, command, 0, &report).await?;
	}
	let mut read = vec![];
	for (number, worker) in [(7, 1), (8, 2)] {
		let found = json!({"approved":true,"commit":COMMIT,"findings":"f".repeat(600)});
		read.push(answer(&o, &root, number, worker, found).await?);
	}
	check(&o, &root, 10, "safe", 1, "Risk found").await?;
	check(&o, &root, 19, "keeps_data", 0, "Data kept").await?;
	let order = step(&o, &root, 18).await?;
	let brief = o.worker(3).claim_work_item(&o.workspace.id, &order.id, &claim(None), &random()).await?;
	let goal = &brief.work_item.goal;
	assert!(goal.chars().count() <= 16_000);
	for review in read {
		assert!(goal.contains(&format!("{}, {}", review.key, review.id)), "{}: {goal}", review.key);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_review_a_part_counts_the_review_that_just_moved() -> Outcome {
	let (guild, o) = with_agents(2, 9).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	p.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let runtime = p.get_runtime(&o.runtime_id).await?;
	let public = UpdateRuntime { visibility: Some(RuntimeVisibility::Public), ..Default::default() };
	p.update_runtime(&runtime.id, runtime.revision, &public, &random()).await?;
	for n in [5, 6] {
		register(&o, n, json!({"owner":{"type":"person","id":"bob"}})).await?;
	}
	let root = begin(&o, &cid, &approval, false, true).await?;
	to_reviews(&o, &root).await?;
	let mut parts = vec![];
	for (number, reviewer, helper) in [(7, 5, 7), (8, 6, 8)] {
		let parent_id = Some(step(&o, &root, number).await?.id);
		let reviewer = Party::Agent(o.agents[reviewer].id.clone());
		let part = CreateWorkItem { parent_id, review: ReviewPolicy::Reviewer { reviewer }, ..o.task(helper) };
		let part = p.create_work_item(id, &part, &random()).await?;
		let helper = o.worker(helper);
		helper.submit_run(&take(&helper, &part).await?, &submit(json!({})), &random()).await?;
		parts.push(part.id);
	}
	// One call takes both reviews from Bob's agents.
	let bob = p.put_member(id, "bob", &PutMember::new("Bob", Role::Viewer)).await?;
	assert_eq!(bob.role, Role::Viewer);
	let (mut reviews, mut stopped) = (vec![], 0);
	for part in parts {
		let query = AskQuery { work_item_id: Some(part), state: Some(AskState::Open), ..Default::default() };
		for ask in p.list_asks(id, &query).await?.items {
			assert_eq!(ask.to, Party::Member(o.workspace.escalation_contact.clone()));
			match ask.body {
				AskBody::Review { .. } => reviews.push(ask),
				AskBody::Decision { reason: StopReason::NoReviewer, .. } => stopped += 1,
				other => panic!("{other:?}"),
			}
		}
	}
	assert_eq!((reviews.len(), stopped), (1, 1));
	let verdict = Answer::Review { verdict: Verdict::Approve, feedback: String::new() };
	let answered = p.answer_ask(id, &reviews[0].id, &AnswerAsk { answer: verdict, usage: None }, &random()).await?;
	assert_eq!(answered.state, AskState::Answered);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_judge_is_separate_from_every_fixed_check() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, mut approval) = reviewed(&guild, &o).await?;
	approval.roles.insert("judge".into(), Assignee::Agent(o.agents[0].id.clone()));
	let refusal = o.person.approve_contract(&o.workspace.id, &cid, 1, &approval).await;
	let Err(guild_client::Error::Refused(error)) = refusal else { panic!("expected a refusal") };
	assert_eq!(error.problem.code, ErrorCode::NotIndependent);
	assert_eq!(error.problem.errors[0].field, "/roles/judge");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_judge_does_not_change_earlier_outlines() -> Outcome {
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	register(&o, 2, json!({})).await?;
	let reviewer = Party::Agent(o.agents[1].id.clone());
	let part = CreateWorkItem { parent_id: Some(first.id), review: ReviewPolicy::Reviewer { reviewer }, ..o.task(2) };
	p.create_work_item(id, &part, &random()).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_judge_sees_the_exit_code_alongside_a_missing_report() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	for (exit, timeout, report, expected) in [
		(0, false, "", "no report"),
		(101, false, "", "Exit code 101. Reason: no report."),
		(101, true, "", "Timed out. Exit code 101. Reason: no report."),
		(101, true, "Incomplete", "Timed out. Exit code 101."),
	] {
		let root = begin(&o, &cid, &approval, false, true).await?;
		to_risks(&o, &root).await?;
		let mut values = json!({"command":"safe","exit_code":exit,"timed_out":timeout,"commit":COMMIT,"duration_ms":1,"output_sha256":"a".repeat(64)});
		if !report.is_empty() {
			values["report"] = json!(report);
		}
		answer(&o, &root, 10, 0, values).await?;
		check(&o, &root, 19, "keeps_data", 0, "Data kept").await?;
		answer(&o, &root, 18, 3, json!({"approved":false,"commit":COMMIT})).await?;
		let item = o.person.get_work_item(&o.workspace.id, &root.key).await?;
		let output = stopped_output(item.result);
		assert_eq!(output["open_points"][0]["reason"], expected);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn both_risk_steps_require_reports_at_approval_and_start() -> Outcome {
	let (guild, o) = with_agents(2, 5).await?;
	let (cid, approval) = reviewed(&guild, &o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	p.approve_contract(id, &cid, 1, &approval).await?;
	for index in [9, 18] {
		guild
			.edit("contract_versions", &format!("{id}/{cid}/0000000001"), |doc| {
				// Use a built version without source so the outline alone controls the report requirement.
				doc["version"]["source"] = Value::Null;
				let steps = &mut doc["version"]["outline"]["steps"];
				steps[9]["report"] = json!(true);
				steps[18]["report"] = json!(true);
				steps[index]["report"] = json!(false);
			})
			.await?;
		for error in [
			p.approve_contract(id, &cid, 1, &approval).await.unwrap_err(),
			p.start_contract(id, &cid, &needs(false, true), &random()).await.unwrap_err(),
		] {
			let guild_client::Error::Refused(error) = error else { panic!("expected a refusal") };
			assert_eq!(error.problem.code, ErrorCode::InvalidRequest);
			assert_eq!(error.problem.detail, format!("/steps/{index}/report: a risk check needs a report"));
		}
	}
	guild.clean().await
}
