mod support;
#[path = "contract_fixture/workflow.rs"]
mod workflow;
use workflow::*;

#[path = "contract_fixture/builder.rs"]
mod builder;
#[path = "contract_fixture/decisions.rs"]
mod decisions;
#[cfg(guild_builtin = "chrono-harness-engineering-v2")]
#[path = "contract_fixture/harness_v2.rs"]
mod harness_v2;
#[path = "contract_fixture/repairs.rs"]
mod repairs;
#[path = "contract_fixture/reviewed.rs"]
mod reviewed;
#[path = "contract_fixture/reviewed_setup.rs"]
mod reviewed_setup;
use reviewed_setup::register;

use base64::{Engine, prelude::BASE64_STANDARD};
use guild_client::contract::{
	common::{Assignee, PageQuery},
	confirmation::body_digest,
	contracts::*,
	error::ErrorCode,
	ids::*,
	lifecycle::Status,
	runtime::Delivery,
	values::ValueType,
	work::*,
};
use serde_json::{Value, json};
use support::*;

async fn setup(n: usize) -> Outcome<(Guild, Office)> {
	with_agents(n, 3).await
}

async fn with_agents(n: usize, agents: usize) -> Outcome<(Guild, Office)> {
	let guild =
		Guild::with(n, vec![("GUILD_CONTRACTS", "true".into()), ("GUILD_REVIEWED_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, agents, 2).await?;
	Ok((guild, office))
}

#[tokio::test(flavor = "multi_thread")]
async fn first_turn_is_atomic_scoped_and_repeatable() -> Outcome {
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let (cid, approval) = build(&guild, &office, outline()).await?;
	let error = person.start_contract(id, &cid, &start(1), &random()).await.unwrap_err();
	assert_eq!(error.code(), Some(ErrorCode::InvalidState));
	person.approve_contract(id, &cid, 1, &approval).await?;
	for needs in [json!({}), json!({"part":1.5}), json!({"part":9007199254740992u64})] {
		let bad = StartContract { needs: serde_json::from_value(needs)?, ..start(1) };
		let result = person.start_contract(id, &cid, &bad, &random()).await;
		let Err(guild_client::Error::Refused(error)) = result else { panic!() };
		assert_eq!(error.problem.errors[0].field, "/needs/part");
	}
	let key = random();
	let root = person.start_contract(id, &cid, &start(1), &key).await?;
	assert_eq!(person.start_contract(id, &cid, &start(1), &key).await?, root);
	assert_eq!(
		person.start_contract(id, &cid, &start(2), &key).await.unwrap_err().code(),
		Some(ErrorCode::IdempotencyConflict)
	);
	assert_eq!(root.contract.as_ref().unwrap().head, 2);
	assert_eq!(root.root_id, root.id);
	let run = person.get_contract_run(id, &root.id).await?;
	assert_eq!(run.steps, StepCounts { ordered: 1, open: 1, limit: 8 });
	let steps = children(&office, &root.id).await?;
	assert_eq!(steps.len(), 1);
	let child = &steps[0];
	assert_eq!(child.step.as_ref().unwrap().run_item_id, root.id);
	assert_eq!(child.assignee.as_ref(), approval.roles.get("writer"));
	assert_eq!(child.expected_values[0].name, "note");
	assert_eq!(child.status, Status::Queued);
	for item in [&root, child] {
		for edit in [
			UpdateWorkItem { on_failure: Some(OnFailure::End), ..Default::default() },
			UpdateWorkItem { blocker_failed: Some(BlockerFailed::Cancel), ..Default::default() },
		] {
			let refused = person.update_work_item(id, &item.id, item.revision, &edit, &random()).await;
			assert_eq!(refused.unwrap_err().code(), Some(ErrorCode::InvalidState));
		}
	}
	let mut page = PageQuery { limit: Some(1), ..Default::default() };
	let first = person.list_contract_history(id, &root.id, &page).await?;
	let entry = &first.items[0];
	assert_eq!(entry.prev, "0".repeat(64));
	assert_eq!(entry.kind, ChainKind::Started);
	let body = entry.body.as_ref().unwrap();
	assert_eq!(body["module_sha256"], body_digest(GUEST));
	assert_eq!(body["logic_sha256"], "1".repeat(64));
	assert_eq!(body["limits"]["fuel"], guild_contract_kit::FUEL_PER_CALL);
	assert!(!serde_json::to_string(&body)?.contains("A private subject"));
	page.cursor = Some(first.next_cursor.ok_or("missing cursor")?);
	let second = person.list_contract_history(id, &root.id, &page).await?;
	assert_eq!(second.items[0].kind, ChainKind::Turn);
	assert_eq!(second.items[0].prev, entry.hash);
	assert_eq!(second.items[0].hash, run.head.hash);
	assert_eq!(office.worker(2).get_contract_run(id, &root.id).await.unwrap_err().code(), Some(ErrorCode::NotFound));
	for n in [2, -1] {
		let (input, key) = (start(n), random());
		let call = person.start_contract(id, &cid, &input, &key);
		tokio::pin!(call);
		if n == -1 {
			let other = async {
				tokio::time::sleep(std::time::Duration::from_millis(10)).await;
				person.list_built_in_contracts().await
			};
			tokio::select! {
				response = other => { response?; }
				_ = &mut call => panic!("the loop ended before another caller got through"),
			}
		}
		let bad = call.await?;
		assert_eq!(bad.contract.as_ref().unwrap().state, ContractRunState::Failed);
		assert_eq!(bad.status, Status::Failed);
		let code = if n == 2 { "step_not_allowed" } else { "too_much_computing" };
		invalid_turn(&office, &bad.id, code).await?;
		assert!(children(&office, &bad.id).await?.is_empty());
	}
	guild.clean().await
}

use guild_client::{
	Client, Held,
	contract::ask::{Answer, AnswerAsk, AskBody, AskQuery},
};

#[tokio::test(flavor = "multi_thread")]
async fn archiving_blocks_new_contract_versions_approvals_and_runs() -> Outcome {
	use guild_client::contract::org::Lifecycle;
	let (guild, office) = setup(2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let approved = person.get_contract_version(id, &cid, 1).await?.approval.unwrap();
	let approval = ApproveContract { hash: approved.hash, roles: approved.roles, checks: approved.checks };
	let files = CreateContract::Source { outline: outline().to_string(), source: "fn start() {}".into() };
	let (publish_key, start_key) = (random(), random());
	let version = person.publish_contract_version(id, &cid, &files, &publish_key).await?;
	let root = person.start_contract(id, &cid, &start(3), &start_key).await?;
	guild.edit("contracts", &format!("{id}/{cid}"), |doc| doc["contract"]["state"] = json!("archived")).await?;

	assert_eq!(person.get_contract(id, &cid).await?.state, Lifecycle::Archived);
	assert_eq!(person.publish_contract_version(id, &cid, &files, &publish_key).await?, version);
	assert_eq!(person.start_contract(id, &cid, &start(3), &start_key).await?, root);
	let publish = person.publish_contract_version(id, &cid, &files, &random()).await;
	let approve = person.approve_contract(id, &cid, 1, &approval).await;
	let start = person.start_contract(id, &cid, &start(3), &random()).await;
	for error in [publish.unwrap_err(), approve.unwrap_err(), start.unwrap_err()] {
		assert_eq!(error.status().unwrap().as_u16(), 409);
		assert_eq!(error.code(), Some(ErrorCode::InvalidState));
	}
	person.revoke_contract_approval(id, &cid, 1).await?;
	assert!(person.get_contract_version(id, &cid, 1).await?.approval.is_none());
	write(&office, &children(&office, &root.id).await?[0]).await?;
	assert_eq!(person.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	follows(&office, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_or_changed_modules_cannot_start_a_run() -> Outcome {
	let (guild, office) = setup(1).await?;
	let id = &office.workspace.id;
	let cid = approve(&guild, &office, steps()).await?;
	let key = format!("{id}/{cid}/0000000001");
	for missing in [true, false] {
		guild
			.edit("contract_versions", &key, |doc| {
				if missing {
					doc.as_object_mut().unwrap().remove("module");
				} else {
					doc["module"] = json!(BASE64_STANDARD.encode(b"other"));
				}
			})
			.await?;
		let error = office.person.start_contract(id, &cid, &start(1), &random()).await.unwrap_err();
		assert_eq!(error.code(), Some(ErrorCode::InvalidState));
		for kind in ["work_items", "contract_runs", "contract_history"] {
			assert!(guild.all(kind).await?.is_empty());
		}
	}
	guild.clean().await
}

async fn approve(guild: &Guild, office: &Office, spec: Value) -> Outcome<ContractId> {
	let (cid, mut approval) = build(guild, office, spec).await?;
	let id = &office.workspace.id;
	for n in 0..2 {
		register(office, n, json!({})).await?;
	}
	approval.roles.insert("owner".into(), approval.roles["writer"].clone());
	approval.roles.insert("reader".into(), Assignee::Agent(office.agents[1].id.clone()));
	approval.checks.insert("validate".into(), office.agents[0].id.clone());
	office.person.approve_contract(id, &cid, 1, &approval).await?;
	Ok(cid)
}

async fn workspace_limits(o: &Office, limits: Value) -> Outcome {
	let (id, p) = (&o.workspace.id, &o.person);
	let settings = serde_json::from_value(json!({"limits":limits}))?;
	p.update_workspace(id, p.get_workspace(id).await?.revision, &settings, &random()).await?;
	Ok(())
}

async fn department_with_limits(o: &Office, limits: Value) -> Outcome<DepartmentId> {
	let leader = guild_client::contract::common::Leader::Agent(o.agents[2].id.clone());
	let team = serde_json::from_value(json!({"name":"Team","leader":leader,"routing":"open","limits":limits}))?;
	Ok(o.person.create_department(&o.workspace.id, &team, &random()).await?.id)
}

async fn split_and_finish(guild: &Guild, o: &Office, department_id: Option<DepartmentId>) -> Outcome {
	use guild_client::contract::ask::{Choice, StopReason};
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(guild, o, steps()).await?;
	register(o, 2, json!({})).await?;
	let mut approval = repairs::approval(o, &cid).await?;
	approval.roles.insert("writer".into(), Assignee::Agent(o.agents[2].id.clone()));
	p.approve_contract(id, &cid, 1, &approval).await?;
	let input = StartContract { department_id, ..start(1) };
	let root = p.start_contract(id, &cid, &input, &random()).await?;
	let step = children(o, &root.id).await?.remove(0);
	let writer = o.worker(2);
	let held = take(&writer, &step).await?;
	let part = CreateWorkItem { parent_id: Some(step.id.clone()), ..o.task(2) };
	for _ in 0..2 {
		let item = writer.during(&held).create_work_item(id, &part, &random()).await?;
		writer.submit_run(&take(&writer, &item).await?, &submit(json!({})), &random()).await?;
	}
	let Err(guild_client::Error::Refused(e)) = writer.during(&held).create_work_item(id, &part, &random()).await else {
		panic!("the worker could split the step into three parts")
	};
	assert_eq!(e.problem.limit, Some(StopReason::Children));
	let Some(WaitFor::Decision { ask_id }) = p.get_work_item(id, step.id.as_str()).await?.waiting_for else { panic!() };
	let answer = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	p.answer_ask(id, &ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
	writer.submit_run(&take(&writer, &step).await?, &draft(), &random()).await?;
	let run = p.get_contract_run(id, &root.id).await?;
	assert_eq!(run.state, ContractRunState::Running, "{:?}", run.ended);
	let items = children(o, &root.id).await?;
	let (checker, reviewer) = (o.worker(0), o.worker(1));
	checker.submit_run(&take(&checker, &items[1]).await?, &report(), &random()).await?;
	let yes = submit(json!({"approved":true,"commit":"a".repeat(40)}));
	reviewer.submit_run(&take(&reviewer, &items[2]).await?, &yes, &random()).await?;
	choose(o, &children(o, &root.id).await?[3], "Publish").await?;
	let run = p.get_contract_run(id, &root.id).await?;
	assert_eq!(run.state, ContractRunState::Done);
	assert_eq!(run.steps, StepCounts { ordered: 5, open: 0, limit: 8 });
	follows(o, &root.id).await
}

#[tokio::test(flavor = "multi_thread")]
async fn workspace_child_limit_applies_to_parts_below_workflow_orders() -> Outcome {
	let (guild, o) = setup(2).await?;
	workspace_limits(&o, json!({"max_children":2})).await?;
	split_and_finish(&guild, &o, None).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn department_child_limit_applies_to_parts_below_workflow_orders() -> Outcome {
	let (guild, o) = setup(2).await?;
	let department = department_with_limits(&o, json!({"max_children":2})).await?;
	split_and_finish(&guild, &o, Some(department)).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_orders_can_start_and_continue_with_no_children_allowed() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(4), &random()).await?;
	workspace_limits(&o, json!({"max_children":0})).await?;
	let next = p.start_contract(id, &cid, &start(4), &random()).await?;
	for run in [next, root] {
		assert_eq!(run.contract.unwrap().state, ContractRunState::Running);
		write(&o, &children(&o, &run.id).await?[0]).await?;
		let items = children(&o, &run.id).await?;
		assert_eq!(items.len(), 2);
		choose(&o, &items[1], "Publish").await?;
		assert_eq!(p.get_contract_run(id, &run.id).await?.state, ContractRunState::Done);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn workflow_orders_must_fit_the_descendant_limit_before_start() -> Outcome {
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let refused = async |input: StartContract, field: &str, limit: &str| -> Outcome {
		let Err(guild_client::Error::Refused(e)) = p.start_contract(id, &cid, &input, &random()).await else {
			panic!("started without room for all eight orders")
		};
		assert_eq!(e.problem.code, ErrorCode::InvalidRequest);
		assert_eq!(e.problem.errors[0].field, field);
		for text in ["max_descendants", limit, "8"] {
			assert!(e.problem.detail.contains(text), "{}", e.problem.detail);
			assert!(e.problem.errors[0].message.contains(text));
		}
		for kind in ["work_items", "contract_runs", "contract_history"] {
			assert!(guild.all(kind).await?.is_empty());
		}
		Ok(())
	};
	workspace_limits(&o, json!({"max_descendants":7})).await?;
	refused(start(1), "", "7").await?;
	workspace_limits(&o, json!({"max_descendants":8})).await?;
	let team = department_with_limits(&o, json!({"max_descendants":6})).await?;
	let input = StartContract { department_id: Some(team), version: Some(1), ..start(1) };
	refused(input, "/version", "6").await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	assert_eq!(root.contract.unwrap().state, ContractRunState::Running);
	workspace_limits(&o, json!({"max_descendants":2})).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	assert_eq!(children(&o, &root.id).await?.len(), 1);
	let run = p.get_contract_run(id, &root.id).await?;
	assert_eq!(run.state, ContractRunState::Failed);
	assert_eq!(run.ended.unwrap().reason, ContractEndReason::WorkLimit);
	follows(&o, &root.id).await?;
	guild.clean().await
}

async fn expire_unclaimed(guild: &Guild, item: &WorkItem) -> Outcome {
	// A wake before the first clock reading postpones the notice until the next offer.
	let steady = async || Ok(guild.all("outages").await?.first().and_then(|doc| doc["outages"]["reached_ms"].as_i64()));
	until("the record of outages begins", 20, steady).await?;
	let due = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1);
	let key = format!("{}/{}", item.workspace_id, item.id);
	guild
		.edit_due(("work_items", "i.wake"), &key, due, |doc| {
			assert!(doc["wake_ms"].is_number());
			doc["wake_ms"] = due.as_millisecond().into();
			doc["offered_since_ms"] = 1.into();
		})
		.await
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

async fn take(client: &Client, item: &WorkItem) -> Outcome<Held> {
	Ok(Held::from(&client.claim_work_item(&item.workspace_id, &item.id, &claim(None), &random()).await?))
}

fn submit(values: Value) -> Submit {
	serde_json::from_value(json!({"result":{"summary":"Ready","output":{"values":values}}})).unwrap()
}

fn draft() -> Submit {
	submit(json!({"note":"Short note","revision":"a".repeat(40),"branch":"draft/one"}))
}

fn target(item: &WorkItem, branch: &str, commit: &str) {
	let input = item.input.as_ref().unwrap();
	assert_eq!(input["branch"], branch);
	assert_eq!(input["commit"], commit);
	assert!(item.goal.contains(branch) && item.goal.contains(commit));
	if item.step.as_ref().unwrap().kind == StepKind::Check {
		assert_eq!(input["check"], json!({"run":"validate","commit":commit}));
	}
	if item.step.as_ref().unwrap().kind == StepKind::Review {
		for (name, kind) in [("commit", ValueType::Commit), ("approved", ValueType::Boolean)] {
			assert!(item.expected_values.iter().any(|v| v.required && v.name == name && v.kind == kind));
		}
	}
}

async fn write(office: &Office, step: &WorkItem) -> Outcome {
	let run = take(&office.person, step).await?;
	office.person.submit_run(&run, &draft(), &random()).await?;
	Ok(())
}

fn report() -> Submit {
	submit(json!({"command":"validate","exit_code":0,"duration_ms":18,"output_sha256":"3".repeat(64),
		"commit":"a".repeat(40),"timed_out":false,"argv_sha256":"4".repeat(64),"output_bytes":11}))
}

fn why(question: &WorkItem, reason: &str) {
	let (opening, _) = question.goal.split_once("\n\nYour role:").unwrap();
	assert_eq!(opening, format!("{}\n\nWhy you are asked:\n{reason}", question.title));
}

async fn choose(office: &Office, step: &WorkItem, choice: &str) -> Outcome<AskId> {
	let id = &office.workspace.id;
	let query = AskQuery { work_item_id: Some(step.id.clone()), ..Default::default() };
	let asks = office.person.list_asks(id, &query).await?.items;
	assert_eq!(asks.len(), 1);
	let ask = &asks[0];
	assert!(matches!(&ask.body, AskBody::Question { text, closed: true, .. } if text == &step.goal));
	let answer = |text: &str| AnswerAsk { answer: Answer::Question { text: text.into(), note: None }, usage: None };
	let error = office.person.answer_ask(id, &ask.id, &answer("different"), &random()).await.unwrap_err();
	let guild_client::Error::Refused(error) = error else { panic!() };
	assert_eq!(error.problem.errors[0].field, "/answer/text");
	let answered = office.person.answer_ask(id, &ask.id, &answer(choice), &random()).await?;
	let link = step.step.as_ref().unwrap();
	let graph = office.person.get_contract_graph(id, &link.run_item_id).await?;
	let node = graph.nodes.iter().find(|n| n.number == link.number).unwrap();
	let Some(Evidence::Decide { at, .. }) = node.evidence.as_ref() else { panic!("missing decision") };
	assert_eq!(Some(*at), answered.answered_at);
	Ok(answered.id)
}

#[tokio::test(flavor = "multi_thread")]
async fn two_replicas_serialize_answers_and_replay_each_once() -> Outcome {
	let (guild, office) = setup(2).await?;
	let id = &office.workspace.id;
	let cid = approve(&guild, &office, steps()).await?;
	let root = office.person.start_contract(id, &cid, &start(1), &random()).await?;
	let first = children(&office, &root.id).await?;
	write(&office, &first[0]).await?;
	let items = children(&office, &root.id).await?;
	assert_eq!(items.len(), 3);
	assert_eq!(items[1].checks_id.as_ref(), Some(&items[0].id));
	assert_eq!(items[1].input.as_ref().unwrap()["check"]["commit"], "a".repeat(40));
	let worker = |n: usize| client(&guild.replicas[n].url, "dev-service-svc").as_agent(&office.agents[n].id);
	let (a, b) = (worker(0), worker(1));
	let (check, review) = (take(&a, &items[1]).await?, take(&b, &items[2]).await?);
	for (name, value) in [("commit", json!("b".repeat(40))), ("command", json!("other"))] {
		let mut wrong = report();
		wrong.result.output.as_mut().unwrap()["values"][name] = value;
		assert!(a.submit_run(&check, &wrong, &random()).await.is_err());
	}
	let head = office.person.get_contract_run(id, &root.id).await?.head;
	for wrong in [
		json!({"approved":false,"commit":"b".repeat(40)}),
		json!({"approved":true,"commit":"b".repeat(40)}),
		json!({"approved":true}),
	] {
		let Err(guild_client::Error::Refused(error)) = b.submit_run(&review, &submit(wrong), &random()).await else {
			panic!("a review without the requested commit counted");
		};
		assert_eq!(error.problem.errors[0].field, "/result/output/values/commit");
		assert_eq!(office.person.get_contract_run(id, &root.id).await?.head, head);
	}
	let (yes, ok) = (submit(json!({"approved":true,"by":999,"commit":"a".repeat(40)})), report());
	let (x, y) = (random(), random());
	let (one, two) = tokio::try_join!(a.submit_run(&check, &ok, &x), b.submit_run(&review, &yes, &y))?;
	assert_eq!(a.submit_run(&check, &ok, &x).await?, one);
	assert_eq!(b.submit_run(&review, &yes, &y).await?, two);
	let items = children(&office, &root.id).await?;
	assert_eq!(items.len(), 4);
	let waiting = office.person.get_contract_graph(id, &root.id).await?;
	assert_eq!(waiting.nodes[4].waits_for, Some(WaitReason::Decision));
	assert!(waiting.nodes[4].ask_id.is_some());
	assert_eq!(waiting.nodes[4].wave, 3);
	assert_eq!(waiting.edges.iter().filter(|e| e.to == "4").count(), 3);
	choose(&office, &items[3], "Publish").await?;
	let graph = office.person.get_contract_graph(id, &root.id).await?;
	assert_eq!(graph.nodes.iter().map(|n| n.wave).collect::<Vec<_>>(), [0, 1, 2, 2, 3, 4]);
	assert!(
		matches!(&graph.nodes[2].evidence, Some(Evidence::Check { passed: true, timed_out:false, argv_sha256:Some(hash), output_bytes:Some(11),.. }) if *hash == "4".repeat(64))
	);
	assert_eq!(graph.nodes[2].step, Some(2));
	assert!(graph.nodes.iter().all(|node| node.version == Some(1)));
	assert!(matches!(graph.nodes[3].evidence, Some(Evidence::Review { approved: true, .. })));
	assert!(matches!(&graph.nodes[4].evidence,Some(Evidence::Decide{choice,..}) if choice=="Publish"));
	assert_eq!(graph.nodes[5].subject, graph.nodes[2].subject);
	assert_eq!(graph.nodes[5].outcome, Some(NodeOutcome::Done));
	let run = office.person.get_contract_run(id, &root.id).await?;
	assert_eq!(run.state, ContractRunState::Done);
	assert_eq!(run.steps.open, 0);
	assert_eq!(run.steps.ordered, 5);
	let item = office.person.get_work_item(id, root.id.as_str()).await?;
	assert_eq!(item.result, Some(draft().result));
	let entries = office.person.list_contract_history(id, &root.id, &PageQuery::default()).await?.items;
	assert_eq!(entries.len(), 11);
	for node in &graph.nodes[1..=3] {
		let event = entries
			.iter()
			.find(|entry| entry.kind == ChainKind::Event && entry.body.as_ref().unwrap()["order"] == node.number)
			.unwrap();
		assert_eq!(event.evidence, node.evidence);
	}
	assert!(entries.windows(2).all(|w| w[1].prev == w[0].hash));
	let review = entries.iter().filter_map(|e| e.body.as_ref()).find(|body| body.get("order") == Some(&json!(3)));
	let review = review.unwrap();
	assert_eq!(review["facts"]["same_result"], true);
	assert_eq!(review["facts"]["identity"]["person"], false);
	let event = BASE64_STANDARD.decode(review["event"].as_str().unwrap())?;
	let decoded = guild_contract_kit::wire::decode_event(&event).unwrap();
	let guild_contract_kit::kit::What::Reviewed { by, .. } = decoded.what else { panic!() };
	assert_ne!(by.0, 999);
	assert!(matches!(&graph.nodes[3].evidence, Some(Evidence::Review {
		by: Some(guild_client::contract::common::Party::Agent(id)), ..
	}) if id == &office.agents[1].id));
	let mut answers: Vec<_> = entries
		.iter()
		.filter(|e| e.kind == ChainKind::Event)
		.map(|e| e.body.as_ref().unwrap()["order"].as_u64().unwrap())
		.collect();
	answers.sort();
	assert_eq!(answers, [1, 2, 3, 4]);
	follows(&office, &root.id).await?;
	legacy_end(&guild, &office, &root.id, "contract").await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_step_or_negative_review_can_lead_to_another_attempt() -> Outcome {
	let (guild, office) = setup(1).await?;
	let id = &office.workspace.id;
	let cid = approve(&guild, &office, steps()).await?;
	for failed in [true, false] {
		let root = office.person.start_contract(id, &cid, &start(1), &random()).await?;
		write(&office, &children(&office, &root.id).await?[0]).await?;
		let items = children(&office, &root.id).await?;
		let a = office.worker(0);
		let check = take(&a, &items[1]).await?;
		if failed {
			let body = Fail {
				failure: Failure { code: "unavailable".into(), message: "Unavailable".into() },
				retryable: false,
				usage: None,
			};
			a.fail_run(&check, &body, &random()).await?;
		} else {
			a.submit_run(&check, &report(), &random()).await?;
		}
		let b = office.worker(1);
		let review = take(&b, &items[2]).await?;
		b.submit_run(&review, &submit(json!({"approved":failed,"commit":"a".repeat(40)})), &random()).await?;
		let items = children(&office, &root.id).await?;
		assert_eq!(items.len(), 4);
		for item in &items[1..] {
			target(item, "draft/one", &"a".repeat(40));
		}
		write(&office, &items[3]).await?;
		let changed = office.person.get_contract_graph(id, &root.id).await?;
		assert_eq!(changed.nodes[1].state, NodeState::Stale);
		assert_eq!(changed.nodes[3].replaced_by, None);
		assert_eq!(changed.nodes[3].state, NodeState::Done);
		if !failed {
			assert_eq!(changed.nodes[3].outcome, Some(NodeOutcome::Changes));
		}
		assert_eq!(changed.edges.iter().filter(|e| e.to == "4" && e.kind == EdgeKind::After).count(), 3);
		choose(&office, &children(&office, &root.id).await?[4], "Stop").await?;
		assert_eq!(office.person.get_contract_run(id, &root.id).await?.state, ContractRunState::Stopped);
		follows(&office, &root.id).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_plan_and_its_challenge_stay_in_the_next_briefing() -> Outcome {
	let (guild, office) = setup(2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let mut spec = steps();
	spec["states"][0]["phase"] = json!("Planning");
	let cid = approve(&guild, &office, spec).await?;
	let root = person.start_contract(id, &cid, &start(1), &random()).await?;
	let plan = children(&office, &root.id).await?.remove(0);
	let mut proposal = draft();
	let text = "First proposal ".repeat(1400);
	proposal.result.output.as_mut().unwrap()["values"]["note"] = json!(text);
	person.submit_run(&take(person, &plan).await?, &proposal, &random()).await?;
	let items = children(&office, &root.id).await?;
	let (checker, reviewer) = (office.worker(0), office.worker(1));
	checker.submit_run(&take(&checker, &items[1]).await?, &report(), &random()).await?;
	let challenge = "Explain the last part ".repeat(1000);
	let no = submit(json!({"approved":false,"commit":"a".repeat(40),"findings":challenge}));
	reviewer.submit_run(&take(&reviewer, &items[2]).await?, &no, &random()).await?;
	let revision = children(&office, &root.id).await?.remove(3);
	let briefing = person.claim_work_item(id, &revision.id, &claim(None), &random()).await?;
	let goal = &briefing.work_item.goal;
	assert!(goal.chars().count() <= 16_000);
	for (item, beginning, full) in [(&plan, "First proposal", text), (&items[2], "Explain the last part", challenge)] {
		assert!(goal.contains(beginning) && goal.contains(&format!("… (see {}, {})", item.key, item.id)));
		let prior = briefing.related.iter().find(|r| r.work_item_id == item.id).unwrap();
		assert!(json!(prior.result).to_string().contains(&full));
	}
	let history = person.list_contract_history(id, &root.id, &PageQuery::default()).await?;
	assert!(history.items.iter().any(|e| matches!(&e.evidence, Some(Evidence::Review {
		approved:false, findings, cut:true, ..
	}) if findings.starts_with("Explain the last part"))));
	guild.clean().await
}

async fn another_writer(guild: &Guild, office: &Office, cid: &ContractId) -> Outcome<Client> {
	use guild_client::contract::org::{PutMember, Role};
	let (id, person) = (&office.workspace.id, &office.person);
	let member = person.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let mut approved = person.get_contract_version(id, cid, 1).await?.approval.unwrap();
	approved.roles.insert("writer".into(), Assignee::Member(member.id));
	let wanted = ApproveContract { hash: approved.hash, roles: approved.roles, checks: approved.checks };
	person.approve_contract(id, cid, 1, &wanted).await?;
	Ok(client(&guild.url, "dev-person-bob"))
}

fn revisions() -> Value {
	let mut spec = steps();
	spec["states"][2]["next"] = json!([{"to":4},{"to":7}]);
	spec["states"].as_array_mut().unwrap().extend([
		json!({"number":7,"name":"Combine","steps":[1],"next":[{"to":10}]}),
		json!({"number":8,"name":"Checked","steps":[],"next":[{"to":4}]}),
		json!({"number":9,"name":"Reviewed","steps":[],"next":[{"to":4}]}),
		json!({"number":10,"name":"Inspect","steps":[2,3],"next":[{"to":8},{"to":9}]}),
	]);
	spec
}

#[tokio::test(flavor = "multi_thread")]
async fn later_phases_use_the_new_result_and_keep_the_starter() -> Outcome {
	let (guild, office) = setup(2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, revisions()).await?;
	let writer = another_writer(&guild, &office, &cid).await?;
	let root = person.start_contract(id, &cid, &start(5), &random()).await?;
	assert_eq!(root.originator, office.workspace.escalation_contact);
	let first = take(&writer, &children(&office, &root.id).await?[0]).await?;
	writer.submit_run(&first, &draft(), &random()).await?;
	choose(&office, &children(&office, &root.id).await?[1], "Publish").await?;
	let items = children(&office, &root.id).await?;
	target(&items[2], "draft/one", &"a".repeat(40));
	assert!(items[2].goal.contains("Decided in this run: Publish? Publish, by "));
	let combined = take(&writer, &items[2]).await?;
	let commit = "b".repeat(64);
	let updated = submit(json!({"note":"New note","revision":commit,"branch":"final/two"}));
	writer.submit_run(&combined, &updated, &random()).await?;
	let items = children(&office, &root.id).await?;
	assert_eq!(items.len(), 5);
	assert!(items.iter().all(|item| item.originator == root.originator));
	for item in &items[3..] {
		target(item, "final/two", &commit);
		assert!(!item.goal.contains("draft/one"));
		assert!(!item.goal.contains("Decided in this run:"));
	}
	let (a, b) = (office.worker(0), office.worker(1));
	let review = take(&b, &items[4]).await?;
	let old = submit(json!({"commit":"a".repeat(40),"approved":true}));
	assert!(b.submit_run(&review, &old, &random()).await.is_err());
	b.submit_run(&review, &submit(json!({"commit":commit,"approved":true})), &random()).await?;
	let check = take(&a, &items[3]).await?;
	assert!(a.submit_run(&check, &report(), &random()).await.is_err());
	let mut ok = report();
	ok.result.output.as_mut().unwrap()["values"]["commit"] = json!(commit);
	a.submit_run(&check, &ok, &random()).await?;
	assert_eq!(person.get_work_item(id, root.id.as_str()).await?.result, Some(updated.result));
	let graph = person.get_contract_graph(id, &root.id).await?;
	assert_eq!(graph.nodes[5].ordered_in, Some(10));
	assert_eq!(graph.nodes[5].subject.as_ref().unwrap().of, "3");
	follows(&office, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn reviews_of_text_need_only_a_verdict() -> Outcome {
	let (guild, office) = setup(1).await?;
	let mut spec = steps();
	spec["steps"][0]["gives"] = outline()["steps"][0]["gives"].take();
	let cid = approve(&guild, &office, spec).await?;
	let id = &office.workspace.id;
	let root = office.person.start_contract(id, &cid, &start(1), &random()).await?;
	let first = take(&office.person, &children(&office, &root.id).await?[0]).await?;
	office.person.submit_run(&first, &submit(json!({"note":"A note"})), &random()).await?;
	let items = children(&office, &root.id).await?;
	assert_eq!(items[2].expected_values.len(), 2);
	assert_eq!(items[2].expected_values[1].name, "findings");
	assert!(!items[2].expected_values[1].required);
	assert_eq!(items[2].expected_values[0].name, "approved");
	assert_eq!(
		items[2].goal,
		"Review\n\nYour role: reader. Review\n\nWhat this run is for:\npart: 1\ntopic: A private subject\n\nAbout the result of order 1, Draft."
	);
	assert_eq!(
		items[2].expected_values[0].description,
		"True if the work can go on as it is. False if something has to change first."
	);
	assert_eq!(
		items[2].expected_values[1].description,
		"What has to change, one point after the other, so that the next worker can act on it without asking."
	);
	let reader = office.worker(1);
	let review = take(&reader, &items[2]).await?;
	reader.submit_run(&review, &submit(json!({"approved":true})), &random()).await?;
	follows(&office, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_batch_creates_no_child_even_if_its_first_order_fits() -> Outcome {
	let (guild, office) = setup(1).await?;
	for field in ["steps", "at_once"] {
		let mut spec = steps();
		spec["limits"][field] = json!(if field == "steps" { 2 } else { 1 });
		let id = &office.workspace.id;
		let cid = approve(&guild, &office, spec).await?;
		let root = office.person.start_contract(id, &cid, &start(1), &random()).await?;
		write(&office, &children(&office, &root.id).await?[0]).await?;
		assert_eq!(children(&office, &root.id).await?.len(), 1);
		let run = office.person.get_contract_run(id, &root.id).await?;
		assert_eq!(run.state, ContractRunState::Failed);
		assert_eq!((run.steps.ordered, run.steps.open), (1, 0), "a refused turn does not count");
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_during_the_history_write_leaves_the_previous_turn_intact() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let mut guild = Guild::with(
		1,
		vec![
			("GUILD_CONTRACTS", "true".into()),
			("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port)),
		],
	)
	.await?;
	guild.settings.retain(|(name, _)| *name != "GUILD_MONGODB_URL");
	guild.add().await?;
	let writer = client(&guild.replicas[0].url, "dev-person-alice");
	let reader = client(&guild.replicas[1].url, "dev-person-alice");
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 3, 2).await?;
	let cid = approve(&guild, &office, steps()).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let root = person.start_contract(id, &cid, &start(1), &random()).await?;
	let held = take(person, &children(&office, &root.id).await?[0]).await?;
	let key = random();
	line.heard();
	line.hold(Stall::With(b"contract_history"));
	let cut = async {
		until("the history write", 10, async || {
			Ok(line
				.heard()
				.iter()
				.any(|c| c.names("contract_history") || c.what.ends_with(" contract_history"))
				.then_some(()))
		})
		.await?;
		let checked = reader.verify_contract_run(id, &root.id).await?;
		assert!(checked.ok && checked.head.number == 2, "{checked:?}");
		line.set(false);
		assert_eq!(guild.all("contract_history").await?.len(), 2);
		assert_eq!(guild.all("work_items").await?.len(), 2);
		assert_eq!(guild.all("runs").await?[0]["run"]["state"], "active");
		tokio::time::sleep(std::time::Duration::from_millis(300)).await;
		line.hold(Stall::Nothing);
		line.set(true);
		Outcome::Ok(())
	};
	let body = draft();
	let ((), _) = tokio::try_join!(cut, async { Outcome::Ok(writer.submit_run(&held, &body, &key).await) })?;
	follows(&office, &root.id).await?;
	until("the repeated answer", 20, async || Ok(person.submit_run(&held, &body, &key).await.ok())).await?;
	assert_eq!(person.get_contract_run(id, &root.id).await?.head.number, 4);
	follows(&office, &root.id).await?;
	assert_eq!(children(&office, &root.id).await?.len(), 3);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_checks_a_deadline_after_the_first_order_went_out() -> Outcome {
	let (guild, office) = setup(1).await?;
	let id = &office.workspace.id;
	let mut spec = steps();
	spec["steps"][3].as_object_mut().unwrap().remove("release");
	let cid = approve(&guild, &office, spec).await?;
	let root = office.person.start_contract(id, &cid, &start(4), &random()).await?;
	write(&office, &children(&office, &root.id).await?[0]).await?;
	choose(&office, &children(&office, &root.id).await?[1], "Stop").await?;
	assert_eq!(office.person.get_contract_run(id, &root.id).await?.state, ContractRunState::Stopped);
	follows(&office, &root.id).await?;
	let root = office.person.start_contract(id, &cid, &start(1), &random()).await?;
	let due = jiff::Timestamp::now() - std::time::Duration::from_secs(5);
	guild
		.edit_due(("work_items", "i.wake"), &format!("{id}/{}", root.id), due, |doc| {
			assert!(doc["wake_ms"].is_i64());
			doc["wake_ms"] = json!(due.as_millisecond());
		})
		.await?;
	until("the run expires", 20, async || {
		Ok((office.person.get_contract_run(id, &root.id).await?.state == ContractRunState::Failed).then_some(()))
	})
	.await?;
	assert_eq!(children(&office, &root.id).await?[0].status, Status::Canceled);
	follows(&office, &root.id).await?;
	legacy_end(&guild, &office, &root.id, "time_limit").await?;
	let mut accepted = vec![];
	for summary in [
		json!({"reason":"work_limit"}),
		json!({"reason":"order_refused"}),
		json!({"reason":"time_limit","detail":"extra"}),
		json!({"reason":"time_limit","limit":"depth"}),
	] {
		if replay_with_end(&guild, &office, &root.id, &summary).await? {
			accepted.push(summary);
		}
	}
	assert!(accepted.is_empty(), "after issue: {accepted:?}");
	guild.clean().await
}

async fn legacy_end(guild: &Guild, office: &Office, root: &WorkItemId, reason: &str) -> Outcome {
	let id = &office.workspace.id;
	let history = office.person.list_contract_history(id, root, &PageQuery::default()).await?;
	let body = history.items.last().unwrap().body.as_ref().unwrap();
	assert_eq!(body["reason"], reason);
	assert!(!body.contains_key("code"));
	guild
		.edit("contract_runs", &format!("{id}/{root}"), |doc| {
			doc["run"].as_object_mut().unwrap().remove("ended");
		})
		.await?;
	follows(office, root).await
}

async fn follows(office: &Office, root: &WorkItemId) -> Outcome {
	let checked = office.person.verify_contract_run(&office.workspace.id, root).await?;
	assert!(checked.ok, "{checked:?}");
	assert_eq!(checked.entries.len(), checked.head.number as usize);
	assert!(checked.entries.iter().all(|e| e.result == VerificationResult::Follows));
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_a_step_delivers_failure_and_closing_the_root_ends_the_run() -> Outcome {
	let (guild, office) = setup(2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	for close_root in [true, false] {
		let root = person.start_contract(id, &cid, &start(1), &random()).await?;
		let child = &children(&office, &root.id).await?[0];
		let held = take(person, child).await?;
		let close = Close { outcome: CloseAs::Canceled, reason: "Withdrawn".into() };
		let target = if close_root { &root.id } else { &child.id };
		let key = random();
		let closed = person.close_work_item(id, target, &close, &key).await?;
		assert_eq!(person.close_work_item(id, target, &close, &key).await?, closed);
		assert_eq!(
			person.submit_run(&held, &draft(), &random()).await.unwrap_err().code(),
			Some(ErrorCode::StaleFence)
		);
		let run = person.get_contract_run(id, &root.id).await?;
		assert_eq!((run.steps.ordered, run.steps.open), (if close_root { 1 } else { 2 }, 0));
		assert_eq!(run.state, if close_root { ContractRunState::Canceled } else { ContractRunState::Stopped });
		assert_eq!(json!(run)["ended"], json!({"reason":if close_root { "closed" } else { "contract" }}));
		assert_eq!(run.head.number, if close_root { 3 } else { 5 });
		assert_eq!(children(&office, &root.id).await?[0].status, Status::Canceled);
		follows(&office, &root.id).await?;
		legacy_end(&guild, &office, &root.id, if close_root { "closed" } else { "contract" }).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_result_can_arrive_while_the_workspace_is_stopped() -> Outcome {
	use guild_client::contract::org::StopWorkspace;
	let (guild, office) = setup(2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let root = person.start_contract(id, &cid, &start(1), &random()).await?;
	let held = take(person, &children(&office, &root.id).await?[0]).await?;
	let admin = client(&guild.url, "dev-person-root");
	admin.stop_workspace(id, &StopWorkspace { reason: "Pause the workspace".into() }).await?;
	person.submit_run(&held, &draft(), &random()).await?;
	let items = children(&office, &root.id).await?;
	assert_eq!(items.len(), 3);
	assert!(take(&office.worker(0), &items[1]).await.is_err());
	follows(&office, &root.id).await?;
	admin.resume_workspace(id).await?;
	take(&office.worker(0), &items[1]).await?;
	follows(&office, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_follows_stops_and_detects_a_changed_body() -> Outcome {
	use guild_client::contract::org::StopWorkspace;
	let (guild, office) = setup(2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let root = person.start_contract(id, &cid, &start(3), &random()).await?;
	follows(&office, &root.id).await?;
	let admin = client(&guild.url, "dev-person-root");
	let stop = StopWorkspace { reason: "Pause the workspace".into() };
	for _ in 0..2 {
		admin.stop_workspace(id, &stop).await?;
	}
	let held = person.get_contract_run(id, &root.id).await?;
	assert_eq!(held.state, ContractRunState::Running);
	follows(&office, &root.id).await?;
	assert!(held.ended_at.is_none());
	for _ in 0..2 {
		admin.resume_workspace(id).await?;
	}
	write(&office, &children(&office, &root.id).await?[0]).await?;
	let run = person.get_contract_run(id, &root.id).await?;
	assert_eq!(run.state, ContractRunState::Done);
	assert_eq!(run.head.number, 7);
	let chain = person.list_contract_history(id, &root.id, &PageQuery::default()).await?.items;
	assert_eq!(chain[2].kind, ChainKind::Stopped);
	assert_eq!(chain[3].kind, ChainKind::Continued);
	follows(&office, &root.id).await?;
	guild
		.edit("contract_history", &format!("{id}/{}/{:020}", root.id, 6), |d| {
			d["entry"]["body"]["orders"] = json!("Ag==");
		})
		.await?;
	let result = person.verify_contract_run(id, &root.id).await?;
	assert!(!result.ok);
	assert_eq!(result.entries[5].result, VerificationResult::Differs);
	assert_eq!(result.head, run.head);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_erased_contract_version_precedes_run_cleanup() -> Outcome {
	let (guild, office) = setup(2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let root = person.start_contract(id, &cid, &start(1), &random()).await?.id;
	write(&office, &children(&office, &root).await?[0]).await?;
	let worker = office.worker(0);
	let check = take(&worker, &children(&office, &root).await?[1]).await?;
	let mut history = person.list_contract_history(id, &root, &PageQuery::default()).await?.items;
	assert!(history.iter().any(|e| e.evidence.is_some()));
	person.revoke_contract_approval(id, &cid, 1).await?;
	let key = format!("{id}/{cid}/0000000001");
	guild
		.edit("contract_versions", &key, |doc| {
			doc.as_object_mut().unwrap().remove("module");
			doc.as_object_mut().unwrap().remove("image_id");
			let version = &mut doc["version"];
			version.as_object_mut().unwrap().remove("source");
			version.as_object_mut().unwrap().remove("build");
			version["state"] = json!("refused");
			version["outline"] = json!({
				"name":"Erased", "limits":version["outline"]["limits"],
				"needs":[], "roles":[], "commands":[], "steps":[], "states":[]
			});
		})
		.await?;

	let rejected = worker.submit_run(&check, &report(), &random()).await.unwrap_err();
	assert_eq!(rejected.status().unwrap().as_u16(), 409);
	assert_eq!(rejected.code(), Some(ErrorCode::InvalidState));
	let graph = person.get_contract_graph(id, &root).await?;
	assert!(graph.partial && graph.edges.is_empty());
	assert_eq!(graph.contract.name, "Erased");
	assert_eq!(graph.nodes.len(), 1);
	assert_eq!(graph.nodes[0].kind, NodeKind::Start);
	for entry in &mut history {
		entry.evidence = None;
	}
	assert_eq!(person.list_contract_history(id, &root, &PageQuery::default()).await?.items, history);
	let verified = person.verify_contract_run(id, &root).await?;
	assert!(!verified.ok);
	assert_eq!(verified.entries.len(), history.len());
	assert!(verified.entries.iter().all(|e| e.result == VerificationResult::Erased));

	guild.edit("contract_versions", &key, |doc| doc["version"]["hash"] = json!("0".repeat(64))).await?;
	let mismatch = person.verify_contract_run(id, &root).await?;
	assert!(!mismatch.ok);
	assert_eq!(mismatch.entries[0].result, VerificationResult::Differs);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_or_missing_contract_version_still_differs() -> Outcome {
	use mongodb::bson::{Document, doc};
	let (guild, office, root) = successful_run().await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let run = person.get_contract_run(id, &root).await?;
	let key = format!("{id}/{}/0000000001", run.contract_id);
	guild.edit("contract_versions", &key, |doc| doc["version"]["state"] = json!("refused")).await?;
	let changed = person.verify_contract_run(id, &root).await?;
	assert!(!changed.ok);
	assert_eq!(changed.entries[0].result, VerificationResult::Differs);
	guild.data().await?.collection::<Document>("contract_versions").delete_one(doc! {"_id":key}).await?;
	let missing = person.verify_contract_run(id, &root).await?;
	assert!(!missing.ok);
	assert_eq!(missing.entries[0].result, VerificationResult::Differs);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn erasing_a_writer_removes_copies_from_other_workers_steps() -> Outcome {
	use guild_client::contract::erasure::{CreateErasure, ErasureState};
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let writer = another_writer(&guild, &office, &cid).await?;
	let root = person.start_contract(id, &cid, &start(1), &random()).await?;
	let held = take(&writer, &children(&office, &root.id).await?[0]).await?;
	writer.submit_run(&held, &draft(), &random()).await?;
	let items = children(&office, &root.id).await?;
	target(&items[2], "draft/one", &"a".repeat(40));
	person.remove_member(id, "bob").await?;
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
	for kind in ["work_items", "contract_runs", "contract_history"] {
		let data = serde_json::to_string(&guild.all(kind).await?)?;
		assert!(!data.contains("draft/one") && !data.contains(&"a".repeat(40)), "{kind}");
	}
	assert_eq!(person.get_contract_run(id, &root.id).await?.state, ContractRunState::Canceled);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn erasing_the_author_removes_bodies_and_keeps_the_chain() -> Outcome {
	use guild_client::contract::{
		erasure::{CreateErasure, ErasureState},
		org::{PutMember, Role},
	};
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let root = person.start_contract(id, &cid, &start(3), &random()).await?;
	write(&office, &children(&office, &root.id).await?[0]).await?;
	let continuing = person.start_contract(id, &cid, &start(4), &random()).await?;
	write(&office, &children(&office, &continuing.id).await?[0]).await?;
	let refused = person.start_contract(id, &cid, &start(1), &random()).await?;
	register(&office, 1, json!({"supports":[]})).await?;
	write(&office, &children(&office, &refused.id).await?[0]).await?;
	ended(&office, &refused.id, "order_refused", "reader").await?;
	register(&office, 1, json!({})).await?;
	workspace_limits(&office, json!({"max_depth":0})).await?;
	let limited = person.start_contract(id, &cid, &start(1), &random()).await?;
	let before = person.list_contract_history(id, &root.id, &PageQuery::default()).await?.items;
	let admin = client(&guild.url, "dev-person-root");
	let other = client(&guild.url, "dev-person-bob");
	person.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	person.put_member(id, "bob", &PutMember::new("Bob", Role::Owner)).await?;
	other.remove_member(id, "alice").await?;
	let wanted = CreateErasure {
		workspace_id: id.clone(),
		member: "alice".into(),
		erase_text: true,
		erase_workspace: false,
		new_owner: None,
	};
	let erase = admin.create_erasure(&wanted, &random()).await?;
	guild.age_erasure(&erase.id).await?;
	until("erasure", 120, async || Ok((admin.get_erasure(&erase.id).await?.state == ErasureState::Done).then_some(())))
		.await?;
	let graph = other.get_contract_graph(id, &root.id).await?;
	assert!(graph.partial && graph.nodes.len() == 1);
	assert!(!serde_json::to_string(&graph)?.contains("Short note"));
	let after = other.list_contract_history(id, &root.id, &PageQuery::default()).await?.items;
	assert_eq!(before.len(), after.len());
	for (old, new) in before.iter().zip(after) {
		assert_eq!(old.body_sha256, new.body_sha256);
		assert_eq!(old.hash, new.hash);
		assert!(new.erased && new.body.is_none());
	}
	let result = other.verify_contract_run(id, &root.id).await?;
	assert!(!result.ok);
	assert!(result.entries.iter().all(|e| e.result == VerificationResult::Erased));
	assert_eq!(other.get_contract_run(id, &continuing.id).await?.state, ContractRunState::Stopped);
	let run = other.get_contract_run(id, &refused.id).await?;
	assert_eq!(json!(run)["ended"], json!({"reason":"order_refused"}));
	let run = other.get_contract_run(id, &limited.id).await?;
	assert_eq!(json!(run)["ended"], json!({"reason":"work_limit","limit":"depth"}));
	for kind in ["work_items", "contract_runs", "contract_versions", "contract_history", "asks"] {
		let data = serde_json::to_string(&guild.all(kind).await?)?;
		for gone in ["A private subject", "Publish?", "Short note", "Drafting", "Publish a note"] {
			assert!(!data.contains(gone), "{kind} still includes {gone}");
		}
	}
	guild.clean().await
}

fn rehash(entry: &mut ChainEntry) -> Outcome {
	use sha2::{Digest, Sha256};
	let kind = json!(&entry.kind);
	let kind = kind.as_str().unwrap();
	// The test bodies have only ASCII keys and no floating point numbers.
	let mut body = json!(entry.body);
	body.sort_all_objects();
	let digest = Sha256::digest(serde_json::to_vec(&body)?);
	entry.body_sha256 = digest.iter().map(|b| format!("{b:02x}")).collect();
	let mut h = Sha256::new();
	h.update(b"guild-contract-history-1\n");
	h.update(entry.number.to_be_bytes());
	for hash in [&entry.prev, &entry.contract] {
		for i in (0..64).step_by(2) {
			h.update([u8::from_str_radix(&hash[i..i + 2], 16)?]);
		}
	}
	h.update((kind.len() as u64).to_be_bytes());
	h.update(kind.as_bytes());
	h.update(entry.at.0.as_millisecond().to_be_bytes());
	h.update(digest);
	entry.hash = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
	Ok(())
}

async fn replay_with_end(guild: &Guild, office: &Office, root: &WorkItemId, fields: &Value) -> Outcome<bool> {
	let (id, person) = (&office.workspace.id, &office.person);
	let mut end = person.list_contract_history(id, root, &PageQuery::default()).await?.items.pop().unwrap();
	end.kind = ChainKind::Ended;
	let summary: ContractEnd = serde_json::from_value(fields.clone())?;
	let state = match summary.reason {
		ContractEndReason::Closed => ContractRunState::Canceled,
		ContractEndReason::AssigneeGone => ContractRunState::Stopped,
		_ => ContractRunState::Failed,
	};
	let mut body = fields.clone();
	body["outcome"] = json!(state);
	end.body = Some(serde_json::from_value(body)?);
	rehash(&mut end)?;
	let key = format!("{id}/{root}/{:020}", end.number);
	guild.edit("contract_history", &key, |doc| doc["entry"] = json!(end)).await?;
	guild
		.edit("contract_runs", &format!("{id}/{root}"), |doc| {
			doc["run"]["state"] = json!(state);
			doc["run"]["ended_at"] = json!(end.at);
			doc["run"]["head"]["hash"] = json!(end.hash);
			doc["run"]["ended"] = json!(summary);
		})
		.await?;
	Ok(person.verify_contract_run(id, root).await?.ok)
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_checks_that_a_running_run_has_no_end() -> Outcome {
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let root = person.start_contract(id, &cid, &start(1), &random()).await?;
	guild
		.edit("contract_runs", &format!("{id}/{}", root.id), |doc| {
			doc["run"]["ended"] = json!({"reason":"closed"});
		})
		.await?;
	let result = person.verify_contract_run(id, &root.id).await?;
	assert!(!result.ok, "running with ended: {}", result.ok);
	guild.clean().await
}

/// A run whose next orders no longer fit once `orders` of them are out.
async fn limited_run(orders: u32) -> Outcome<(Guild, Office, WorkItemId)> {
	let (guild, office) = setup(1).await?;
	let mut spec = steps();
	spec["steps"][3].as_object_mut().unwrap().remove("release");
	let cid = approve(&guild, &office, spec).await?;
	if orders == 0 {
		workspace_limits(&office, json!({"max_depth":0})).await?;
	}
	let root = office.person.start_contract(&office.workspace.id, &cid, &start(4), &random()).await?;
	if orders > 0 {
		workspace_limits(&office, json!({"max_descendants":orders})).await?;
	}
	Ok((guild, office, root.id))
}

async fn work_limit(office: &Office, root: &WorkItemId, limit: &str) -> Outcome {
	let (id, person) = (&office.workspace.id, &office.person);
	let run = person.get_contract_run(id, root).await?;
	assert_eq!(run.state, ContractRunState::Failed);
	assert_eq!(json!(run)["ended"], json!({"reason":"work_limit","limit":limit}));
	let history = person.list_contract_history(id, root, &PageQuery::default()).await?;
	let end = history.items.last().unwrap();
	assert_eq!(end.kind, ChainKind::Ended);
	let body = end.body.as_ref().unwrap();
	assert_eq!(body["reason"], "work_limit");
	assert_eq!(body.get("limit"), Some(&json!(limit)));
	follows(office, root).await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_accepts_a_children_limit() -> Outcome {
	let (guild, office, root) = limited_run(0).await?;
	let summary = json!({"reason":"work_limit","limit":"children"});
	assert!(replay_with_end(&guild, &office, &root, &summary).await?);
	work_limit(&office, &root, "children").await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_accepts_an_older_work_limit_but_rejects_an_unrelated_limit() -> Outcome {
	let (guild, office, root) = limited_run(0).await?;
	let summary = json!({"reason":"work_limit"});
	assert!(replay_with_end(&guild, &office, &root, &summary).await?);
	let wrong = json!({"reason":"work_limit","limit":"handoffs"});
	assert!(!replay_with_end(&guild, &office, &root, &wrong).await?);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_checks_a_first_turn_that_could_not_issue_orders() -> Outcome {
	let (guild, office, root) = limited_run(0).await?;
	assert!(children(&office, &root).await?.is_empty());
	work_limit(&office, &root, "depth").await?;
	legacy_end(&guild, &office, &root, "work_limit").await?;
	let mut accepted = vec![];
	for reason in ["order_refused", "time_limit", "closed"] {
		if replay_with_end(&guild, &office, &root, &json!({"reason":reason})).await? {
			accepted.push(reason);
		}
	}
	assert!(accepted.is_empty(), "before issue: {accepted:?}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_rejects_assignee_gone_before_the_decision_went_out() -> Outcome {
	let (guild, office, root) = limited_run(1).await?;
	write(&office, &children(&office, &root).await?[0]).await?;
	work_limit(&office, &root, "descendants").await?;
	legacy_end(&guild, &office, &root, "work_limit").await?;
	assert!(!replay_with_end(&guild, &office, &root, &json!({"reason":"assignee_gone"})).await?);
	guild.clean().await
}

/// A step that the history does not know, in the phase of the last turn.
async fn another_step(guild: &Guild, root: &WorkItemId) -> Outcome<(u64, Value)> {
	let doc = guild.all("contract_runs").await?.remove(0);
	let mut step = doc["steps"][0].clone();
	step["item"] = json!(root);
	step["phase"] = doc["run"]["ordered_in"].clone();
	Ok((doc["run"]["steps"]["ordered"].as_u64().unwrap(), step))
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_checks_the_question_and_phase_of_a_decision() -> Outcome {
	let (guild, office, root) = limited_run(1).await?;
	write(&office, &children(&office, &root).await?[0]).await?;
	let id = &office.workspace.id;
	let key = format!("{id}/{root}");
	let (_, mut decision) = another_step(&guild, &root).await?;
	decision["ask"] = json!(root.as_str().replacen("wrk_", "ask_", 1));
	guild
		.edit("contract_runs", &key, |doc| {
			doc["steps"] = json!([doc["steps"][0], decision]);
			doc["run"]["steps"]["ordered"] = json!(2);
		})
		.await?;
	assert!(replay_with_end(&guild, &office, &root, &json!({"reason":"assignee_gone"})).await?);
	for (field, wrong) in [("phase", json!(1)), ("ask", Value::Null)] {
		guild.edit("contract_runs", &key, |doc| doc["steps"][1][field] = wrong.clone()).await?;
		assert!(!office.person.verify_contract_run(id, &root).await?.ok, "{field}");
		guild.edit("contract_runs", &key, |doc| doc["steps"][1] = decision.clone()).await?;
		assert!(office.person.verify_contract_run(id, &root).await?.ok, "{field}");
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_checks_the_issued_steps_of_a_running_run() -> Outcome {
	let (guild, office, root) = limited_run(1).await?;
	let id = &office.workspace.id;
	follows(&office, &root).await?;
	let key = format!("{id}/{root}");
	guild.edit("contract_runs", &key, |doc| doc["steps"][0]["phase"] = json!(2)).await?;
	let wrong_phase = office.person.verify_contract_run(id, &root).await?.ok;
	guild
		.edit("contract_runs", &key, |doc| {
			doc["steps"] = json!([]);
			doc["run"]["steps"]["ordered"] = json!(0);
		})
		.await?;
	let missing_step = office.person.verify_contract_run(id, &root).await?.ok;
	assert_eq!([wrong_phase, missing_step], [false, false]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_checks_that_each_order_has_work_of_its_own() -> Outcome {
	let (guild, office) = setup(2).await?;
	let id = &office.workspace.id;
	let cid = approve(&guild, &office, steps()).await?;
	let root = office.person.start_contract(id, &cid, &start(1), &random()).await?.id;
	write(&office, &children(&office, &root).await?[0]).await?;
	follows(&office, &root).await?;
	let key = format!("{id}/{root}");
	let saved = guild.all("contract_runs").await?[0]["steps"].clone();
	assert!(saved[2].is_object(), "{saved}");
	guild.edit("contract_runs", &key, |doc| doc["steps"][2]["item"] = doc["steps"][1]["item"].clone()).await?;
	assert!(!office.person.verify_contract_run(id, &root).await?.ok);
	guild.edit("contract_runs", &key, |doc| doc["steps"] = saved.clone()).await?;
	follows(&office, &root).await?;
	guild.clean().await
}

async fn successful_run() -> Outcome<(Guild, Office, WorkItemId)> {
	let (guild, office) = setup(1).await?;
	let id = &office.workspace.id;
	let cid = approve(&guild, &office, steps()).await?;
	let root = office.person.start_contract(id, &cid, &start(3), &random()).await?.id;
	write(&office, &children(&office, &root).await?[0]).await?;
	assert_eq!(office.person.get_contract_run(id, &root).await?.state, ContractRunState::Done);
	follows(&office, &root).await?;
	Ok((guild, office, root))
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_checks_the_step_count_after_access_loss_and_success() -> Outcome {
	let mut accepted = vec![];
	for (guild, office, root) in [lost_membership_run().await?, successful_run().await?] {
		let id = &office.workspace.id;
		let key = format!("{id}/{root}");
		let (ordered, step) = another_step(&guild, &root).await?;
		guild.edit("contract_runs", &key, |doc| doc["run"]["steps"]["ordered"] = json!(ordered + 1)).await?;
		let count = office.person.verify_contract_run(id, &root).await?.ok;
		guild
			.edit("contract_runs", &key, |doc| {
				doc["run"]["steps"]["ordered"] = json!(ordered);
				doc["steps"].as_array_mut().unwrap().push(step.clone());
			})
			.await?;
		accepted.push([count, office.person.verify_contract_run(id, &root).await?.ok]);
		guild.edit("contract_runs", &key, |doc| drop(doc["steps"].as_array_mut().unwrap().pop())).await?;
		assert!(office.person.verify_contract_run(id, &root).await?.ok);
		guild.clean().await?;
	}
	assert_eq!(accepted, [[false, false], [false, false]]);
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_checks_the_adopted_result_after_a_work_limit_and_success() -> Outcome {
	let (guild, office, root) = limited_run(1).await?;
	write(&office, &children(&office, &root).await?[0]).await?;
	follows(&office, &root).await?;
	let id = &office.workspace.id;
	guild.edit("contract_runs", &format!("{id}/{root}"), |doc| doc["adopted"] = json!(1)).await?;
	let failed = office.person.verify_contract_run(id, &root).await?.ok;
	guild.clean().await?;
	let (guild, office, root) = successful_run().await?;
	let id = &office.workspace.id;
	guild.edit("contract_runs", &format!("{id}/{root}"), |doc| doc["adopted"] = json!(2)).await?;
	let done = office.person.verify_contract_run(id, &root).await?.ok;
	assert_eq!([failed, done], [false, false]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_checks_the_run_after_each_step() -> Outcome {
	let (guild, office) = setup(2).await?;
	let id = &office.workspace.id;
	let cid = approve(&guild, &office, steps()).await?;
	let root = office.person.start_contract(id, &cid, &start(1), &random()).await?.id;
	follows(&office, &root).await?;
	write(&office, &children(&office, &root).await?[0]).await?;
	follows(&office, &root).await?;
	let items = children(&office, &root).await?;
	let review = submit(json!({"approved":true,"commit":"a".repeat(40)}));
	for (i, answer) in [report(), review].into_iter().enumerate() {
		let worker = office.worker(i);
		let held = take(&worker, &items[i + 1]).await?;
		worker.submit_run(&held, &answer, &random()).await?;
		follows(&office, &root).await?;
	}
	choose(&office, &children(&office, &root).await?[3], "Publish").await?;
	assert_eq!(office.person.get_contract_run(id, &root).await?.state, ContractRunState::Done);
	follows(&office, &root).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_rejects_a_result_on_a_work_limit() -> Outcome {
	let (guild, office, root) = limited_run(0).await?;
	let end = json!({"reason":"work_limit","result_of":1});
	assert!(!replay_with_end(&guild, &office, &root, &end).await?);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_rejects_open_steps_after_a_work_limit() -> Outcome {
	let (guild, office, root) = limited_run(0).await?;
	let id = &office.workspace.id;
	guild.edit("contract_runs", &format!("{id}/{root}"), |doc| doc["run"]["steps"]["open"] = json!(1)).await?;
	let result = office.person.verify_contract_run(id, &root).await?;
	assert!(!result.ok, "{result:?}");
	guild.clean().await
}

async fn replay_before_issue(stopped: bool, reason: &str) -> Outcome {
	use guild_client::contract::org::StopWorkspace;
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let root = person.start_contract(id, &cid, &start(1), &random()).await?.id;
	if stopped {
		let admin = client(&guild.url, "dev-person-root");
		admin.stop_workspace(id, &StopWorkspace { reason: "Pause the workspace".into() }).await?;
		admin.resume_workspace(id).await?;
	}
	follows(&office, &root).await?;
	guild
		.edit("contract_runs", &format!("{id}/{root}"), |doc| {
			doc["steps"] = json!([]);
			doc["run"]["steps"]["ordered"] = json!(0);
			doc["run"]["steps"]["open"] = json!(0);
			if !stopped {
				doc["batches"] = json!([]);
				doc["state"] = json!("");
				doc["run"].as_object_mut().unwrap().remove("ordered_in");
			}
		})
		.await?;
	assert!(!replay_with_end(&guild, &office, &root, &json!({"reason":reason})).await?, "{reason}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_rejects_a_stop_between_a_turn_and_its_refusal() -> Outcome {
	replay_before_issue(true, "work_limit").await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_rejects_access_lost_before_the_first_answer() -> Outcome {
	replay_before_issue(false, "access_lost").await
}

async fn invalid_turn(office: &Office, root: &WorkItemId, code: &str) -> Outcome {
	let (id, person) = (&office.workspace.id, &office.person);
	let run = person.get_contract_run(id, root).await?;
	assert_eq!(run.state, ContractRunState::Failed);
	let history = person.list_contract_history(id, root, &PageQuery::default()).await?;
	let end = history.items.last().unwrap();
	assert_eq!(end.kind, ChainKind::Ended);
	let body = end.body.as_ref().unwrap();
	assert_eq!(body["reason"], "invalid_turn");
	assert_eq!(body.get("code"), Some(&json!(code)));
	assert!(!body.contains_key("detail"));
	assert_eq!(json!(run)["ended"], json!({"reason":"invalid_turn","code":code}));
	follows(office, root).await
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_turn_on_next_records_memory_limit() -> Outcome {
	let (guild, office) = setup(1).await?;
	let cid = approve(&guild, &office, steps()).await?;
	let root = office.person.start_contract(&office.workspace.id, &cid, &start(12), &random()).await?;
	write(&office, &children(&office, &root.id).await?[0]).await?;
	invalid_turn(&office, &root.id, "too_much_memory").await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_turn_replay_accepts_old_records_but_rejects_a_different_code() -> Outcome {
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let (cid, approval) = build(&guild, &office, outline()).await?;
	person.approve_contract(id, &cid, 1, &approval).await?;
	let root = person.start_contract(id, &cid, &start(2), &random()).await?;
	follows(&office, &root.id).await?;
	let mut end = person.list_contract_history(id, &root.id, &PageQuery::default()).await?.items.pop().unwrap();
	assert_eq!(end.kind, ChainKind::Ended);
	for code in [None, Some("too_much_computing")] {
		let body = end.body.as_mut().unwrap();
		body.remove("code");
		if let Some(value) = code {
			body.insert("code".into(), json!(value));
		}
		rehash(&mut end)?;
		let key = format!("{id}/{}/{:020}", root.id, end.number);
		guild.edit("contract_history", &key, |doc| doc["entry"] = json!(end)).await?;
		guild
			.edit("contract_runs", &format!("{id}/{}", root.id), |doc| {
				doc["run"]["head"]["hash"] = json!(end.hash);
				doc["run"].as_object_mut().unwrap().remove("ended");
			})
			.await?;
		let result = person.verify_contract_run(id, &root.id).await?;
		assert_eq!(result.ok, code.is_none(), "{result:?}");
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_checks_membership_even_when_the_hashes_match() -> Outcome {
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let root = person.start_contract(id, &cid, &start(1), &random()).await?;
	write(&office, &children(&office, &root.id).await?[0]).await?;
	let mut entries = person.list_contract_history(id, &root.id, &PageQuery::default()).await?.items;
	let facts = entries[2].body.as_mut().unwrap().get_mut("facts").unwrap();
	assert_eq!(facts["member"], true);
	facts["member"] = json!(false);
	let mut prev = entries[1].hash.clone();
	for entry in &mut entries[2..] {
		entry.prev = prev;
		rehash(entry)?;
		let key = format!("{id}/{}/{:020}", root.id, entry.number);
		guild.edit("contract_history", &key, |doc| doc["entry"] = json!(entry)).await?;
		prev = entry.hash.clone();
	}
	guild.edit("contract_runs", &format!("{id}/{}", root.id), |doc| doc["run"]["head"]["hash"] = json!(prev)).await?;
	let result = person.verify_contract_run(id, &root.id).await?;
	assert!(!result.ok);
	assert_eq!(result.entries[1].result, VerificationResult::Follows);
	assert_eq!(result.entries[2].result, VerificationResult::Differs);
	assert!(result.entries[2].problem.as_ref().unwrap().contains("recorded run"));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn matching_hashes_do_not_hide_a_different_meter_reading() -> Outcome {
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let root = person.start_contract(id, &cid, &start(1), &random()).await?;
	let mut turn = person.list_contract_history(id, &root.id, &PageQuery::default()).await?.items.remove(1);
	let body = turn.body.as_mut().unwrap();
	let fuel = body["fuel"].as_u64().unwrap();
	body.insert("fuel".into(), json!(fuel + 1));
	rehash(&mut turn)?;
	guild.edit("contract_history", &format!("{id}/{}/{:020}", root.id, 2), |doc| doc["entry"] = json!(turn)).await?;
	guild
		.edit("contract_runs", &format!("{id}/{}", root.id), |doc| doc["run"]["head"]["hash"] = json!(turn.hash))
		.await?;
	let result = person.verify_contract_run(id, &root.id).await?;
	assert!(!result.ok);
	assert_eq!(result.entries[0].result, VerificationResult::Follows);
	assert_eq!(result.entries[1].result, VerificationResult::Differs);
	assert!(result.entries[1].problem.as_ref().unwrap().contains("recorded run"));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn graph_uses_live_work_and_never_shows_private_children() -> Outcome {
	let (guild, office) = setup(2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let root = person.start_contract(id, &cid, &start(1), &random()).await?;
	let read = async || person.get_contract_graph(id, &root.id).await;
	let queued = read().await?;
	assert!(!queued.partial);
	assert_eq!(queued.nodes[1].state, NodeState::Queued);
	assert_eq!(queued.edges[0], GraphEdge { from: "0".into(), to: "1".into(), kind: EdgeKind::Order });
	let held = take(person, &children(&office, &root.id).await?[0]).await?;
	let active = read().await?;
	assert_eq!(active.nodes[1].state, NodeState::Working);
	assert!(active.nodes[1].who.is_some() && active.nodes[1].started_at.is_some());
	person.submit_run(&held, &draft(), &random()).await?;
	let checked = read().await?;
	assert_eq!(checked.nodes.len(), 4);
	assert_eq!(checked.nodes[2].subject, checked.nodes[3].subject);
	assert_eq!(checked.nodes[2].subject.as_ref().unwrap().commit, Some("a".repeat(40)));
	assert_eq!(checked.edges.len(), 3);
	assert_eq!(checked.edges[1].kind, EdgeKind::Result);
	assert_eq!(checked.nodes[3].wave, 2);
	assert!(matches!(checked.nodes[1].evidence, Some(Evidence::Work { .. })));
	let guest = office.worker(2);
	assert_eq!(guest.get_contract_graph(id, &root.id).await.unwrap_err().code(), Some(ErrorCode::NotFound));
	person.put_participant(id, &root.id, office.agents[2].id.as_str()).await?;
	let partial = guest.get_contract_graph(id, &root.id).await?;
	assert!(partial.partial);
	assert_eq!(partial.nodes.len(), 1);
	assert!(partial.edges.is_empty());
	assert!(!serde_json::to_string(&partial)?.contains("Short note"));
	let page = PageQuery::default();
	let visible = person.list_contract_history(id, &root.id, &page).await?.items;
	let hidden = guest.list_contract_history(id, &root.id, &page).await?.items;
	assert_eq!(json!(visible[2])["evidence"], json!(checked.nodes[1].evidence));
	assert_eq!(hidden.len(), visible.len());
	for (event, public) in hidden.iter().zip(visible) {
		assert_eq!(event.hash, public.hash);
		assert!(json!(event).get("evidence").is_none());
	}
	guild.clean().await
}

async fn read_run(caller: &Client, root: &WorkItem, expected: ContractRunState) -> Outcome {
	let (id, item) = (&root.workspace_id, &root.id);
	let run = caller.get_contract_run(id, item).await?;
	assert_eq!(run.state, expected);
	let graph = caller.get_contract_graph(id, item).await?;
	assert_eq!(graph.run.as_ref().unwrap().head, run.head.number);
	let history = caller.list_contract_history(id, item, &PageQuery::default()).await?;
	assert_eq!(history.items.last().unwrap().hash, run.head.hash);
	let verified = caller.verify_contract_run(id, item).await?;
	assert!(verified.ok);
	assert_eq!(verified.head, run.head);
	let moved = caller.move_contract_run(id, item, &MoveContractRun { to_version: 2 }, &random()).await;
	let error = moved.unwrap_err();
	assert_eq!(error.code(), Some(ErrorCode::NotFound));
	let guild_client::Error::Refused(refusal) = error else { panic!("expected a refusal") };
	assert!(refusal.problem.detail.contains("Moving a contract run"));
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connected_application_and_an_agent_key_keep_their_own_rights() -> Outcome {
	use guild_client::contract::{
		common::Actor,
		runtime::{PutConnection, Scope},
	};
	use support::nyxid::NyxId;
	let identity = NyxId::start().await?;
	let mut guild = Guild::serve(&identity).await?;
	for (key, value) in &mut guild.settings {
		match *key {
			"GUILD_NYXID_CLIENTS" => *value = "board, runner, reader".into(),
			"GUILD_NYXID_PEOPLE_CLIENTS" => *value = "board, reader".into(),
			_ => {}
		}
	}
	guild.settings.push(("GUILD_CONTRACTS", "true".into()));
	guild.settings.push(("GUILD_SEAL_TEXT", "true".into()));
	guild.add().await?;
	guild.add().await?;
	let callers = [
		client(&guild.url, &identity.access_for("reader", "alice")),
		client(&guild.url, &identity.access_for("runner", "svc")),
	];
	let office = Office::open_as(callers, Delivery::Stream, 3, 2).await?;
	let (person, id) = (&office.person, &office.workspace.id);
	let app = client(&guild.url, &identity.access_for("runner", "alice"));
	let (token, key_id) = identity.agent_key("alice");
	let agent = client(&guild.url, &token);
	let worker = &office.agents[2].id;
	let cid = approve(&guild, &office, steps()).await?;
	let approval = person.get_contract_version(id, &cid, 1).await?.approval.unwrap();
	let wanted = ApproveContract { hash: approval.hash, roles: approval.roles, checks: approval.checks };
	assert_eq!(
		agent.start_contract(id, &cid, &start(3), &random()).await.unwrap_err().code(),
		Some(ErrorCode::Unauthenticated)
	);
	person.put_agent_key(id, worker, &key_id).await?;
	assert_eq!(
		agent.start_contract(id, &cid, &start(3), &random()).await.unwrap_err().code(),
		Some(ErrorCode::Forbidden)
	);
	for denied in [&agent, &app] {
		assert_eq!(
			denied.approve_contract(id, &cid, 1, &wanted).await.unwrap_err().code(),
			Some(ErrorCode::PersonRequired)
		);
		assert_eq!(
			denied.revoke_contract_approval(id, &cid, 1).await.unwrap_err().code(),
			Some(ErrorCode::PersonRequired)
		);
	}
	person.list_built_in_contracts().await?;
	app.list_built_in_contracts().await?;
	assert_eq!(agent.list_built_in_contracts().await.unwrap_err().code(), Some(ErrorCode::Forbidden));
	let scopes = |extra: &[Scope]| PutConnection::new([&[Scope::WorkPerform, Scope::AgentsManage][..], extra].concat());
	person.put_connection(id, &office.runtime_id, &scopes(&[Scope::WorkCreate, Scope::WorkspaceRead])).await?;
	for author in [person, &app, &agent] {
		let files = CreateContract::Source { outline: outline().to_string(), source: "fn start() {}".into() };
		let made = author.create_contract(id, &files, &random()).await?;
		author.publish_contract_version(id, &made.id, &files, &random()).await?;
		assert_eq!(author.get_contract(id, &made.id).await?.newest_version, 2);
		assert!(author.list_contracts(id, &ContractQuery::default()).await?.items.iter().any(|c| c.id == made.id));
		assert_eq!(author.list_contract_versions(id, &made.id, &PageQuery::default()).await?.items.len(), 2);
		assert_eq!(author.get_contract_version(id, &made.id, 2).await?.published_by, made.created_by);
	}
	let mut spec = steps();
	spec["roles"][0]["person"] = json!(true);
	let personal = approve(&guild, &office, spec).await?;
	let named = person.start_contract(id, &personal, &start(3), &random()).await?;
	let step = children(&office, &named.id).await?.remove(0);
	let denial = app.claim_work_item(id, &step.id, &claim(None), &random()).await.unwrap_err();
	assert_eq!(denial.code(), Some(ErrorCode::PersonRequired));
	write(&office, &step).await?;
	follows(&office, &named.id).await?;
	let person_run = app.start_contract(id, &cid, &start(3), &random()).await?;
	assert!(matches!(person_run.created_by, Actor::Member(_)));
	write(&office, &children(&office, &person_run.id).await?[0]).await?;
	read_run(&app, &person_run, ContractRunState::Done).await?;
	read_run(person, &person_run, ContractRunState::Done).await?;
	let (check_key, check_id) = identity.agent_key("alice");
	let checker = client(&guild.url, &check_key);
	person.put_agent_key(id, &office.agents[0].id, &check_id).await?;
	let checked = person.start_contract(id, &cid, &start(1), &random()).await?;
	write(&office, &children(&office, &checked.id).await?[0]).await?;
	let items = children(&office, &checked.id).await?;
	assert!(take(&agent, &items[1]).await.is_err());
	let held = take(&checker, &items[1]).await?;
	assert_eq!(
		checker.during(&held).start_contract(id, &cid, &start(3), &random()).await.unwrap_err().code(),
		Some(ErrorCode::InvalidRequest)
	);
	let mut negative = report();
	negative.result.output.as_mut().unwrap()["values"]["exit_code"] = json!(u32::MAX);
	checker.submit_run(&held, &negative, &random()).await?;
	let graph = checker.get_contract_graph(id, &checked.id).await?;
	assert!(matches!(&graph.nodes[2].evidence,
		Some(Evidence::Check { passed: false, exit_code: u32::MAX, run_id: Some(run), .. }) if run == &held.run_id
	));
	follows(&office, &checked.id).await?;
	person.put_connection(id, &office.runtime_id, &scopes(&[Scope::WorkCreate])).await?;
	assert_eq!(agent.get_contract(id, &cid).await.unwrap_err().code(), Some(ErrorCode::Forbidden));
	let acting = office.worker(2);
	let key = random();
	let body = StartContract { creator_ref: Some("local".into()), ..start(4) };
	let root = agent.start_contract(id, &cid, &body, &key).await?;
	assert_eq!(root.created_by, Actor::Agent(worker.clone()));
	assert_eq!(root.originator, office.workspace.escalation_contact);
	assert_eq!(root.creator_ref.as_deref(), Some("local"));
	assert_eq!(agent.start_contract(id, &cid, &body, &key).await?, root);
	for caller in [&acting, &agent] {
		read_run(caller, &root, ContractRunState::Running).await?;
		assert_eq!(caller.get_contract_run(id, &person_run.id).await.unwrap_err().code(), Some(ErrorCode::NotFound));
		assert_eq!(caller.get_contract_graph(id, &person_run.id).await.unwrap_err().code(), Some(ErrorCode::NotFound));
		assert_eq!(
			caller.list_contract_history(id, &person_run.id, &PageQuery::default()).await.unwrap_err().code(),
			Some(ErrorCode::NotFound)
		);
		assert_eq!(caller.verify_contract_run(id, &person_run.id).await.unwrap_err().code(), Some(ErrorCode::NotFound));
	}
	write(&office, &children(&office, &root.id).await?[0]).await?;
	let graph = agent.get_contract_graph(id, &root.id).await?;
	let ask = graph.nodes[2].ask_id.as_ref().unwrap();
	let answer = AnswerAsk { answer: Answer::Question { text: "Publish".into(), note: None }, usage: None };
	let close = Close { outcome: CloseAs::Canceled, reason: "No decision".into() };
	let step = graph.nodes[2].work_item_id.as_ref().unwrap();
	assert_eq!(
		app.close_work_item(id, step, &close, &random()).await.unwrap_err().code(),
		Some(ErrorCode::PersonRequired)
	);
	assert!(agent.answer_ask(id, ask, &answer, &random()).await.is_err());
	assert_eq!(app.answer_ask(id, ask, &answer, &random()).await.unwrap_err().code(), Some(ErrorCode::PersonRequired));
	person.answer_ask(id, ask, &answer, &random()).await?;
	assert!(children(&office, &root.id).await?.iter().all(|item| item.originator == root.originator));
	read_run(&agent, &root, ContractRunState::Done).await?;
	let pending = agent.start_contract(id, &cid, &start(4), &random()).await?;
	person.put_connection(id, &office.runtime_id, &PutConnection::new(vec![Scope::WorkCreate])).await?;
	write(&office, &children(&office, &pending.id).await?[0]).await?;
	assert_eq!(person.get_contract_run(id, &pending.id).await?.state, ContractRunState::Failed);
	assert_eq!(children(&office, &pending.id).await?.len(), 1);
	ended(&office, &pending.id, "access_lost", "right to give work").await?;
	person.put_connection(id, &office.runtime_id, &scopes(&[])).await?;
	assert_eq!(agent.start_contract(id, &cid, &body, &key).await.unwrap_err().code(), Some(ErrorCode::Forbidden));
	person.revoke_contract_approval(id, &cid, 1).await?;
	person.approve_contract(id, &cid, 1, &wanted).await?;
	person.remove_agent_key(id, worker, &key_id).await?;
	assert_eq!(agent.get_contract_run(id, &root.id).await.unwrap_err().code(), Some(ErrorCode::Unauthenticated));
	use mongodb::bson::{Document, doc};
	for name in ["contract_runs", "contract_history"] {
		let row = guild.data().await?.collection::<Document>(name).find_one(doc! {}).await?.ok_or("missing record")?;
		assert!(row.contains_key("s") && !row.contains_key("b"));
		assert!(!row.get_document("i")?.to_string().contains("A private subject"));
	}
	guild.clean().await
}

#[cfg(guild_builtin = "write-a-text")]
#[tokio::test(flavor = "multi_thread")]
async fn write_a_text_from_the_catalog_through_approval_revision_and_refusal() -> Outcome {
	let (guild, office) = setup(2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let catalog = person.list_built_in_contracts().await?;
	let entry = catalog.items.iter().find(|c| c.key == "write-a-text").unwrap();
	let request = CreateContract::BuiltIn { built_in: entry.key.clone() };
	let cid = person.create_contract(id, &request, &random()).await?.id;
	let version = person.get_contract_version(id, &cid, 1).await?;
	assert_eq!(entry.version.build, version.build);
	assert!(version.source.is_some());
	for example in &version.examples {
		assert_eq!(example.graph.contract.id.as_ref(), Some(&cid));
		for node in &example.graph.nodes {
			assert_eq!(node.version, Some(1));
			assert_eq!(node.step.is_some(), !matches!(node.kind, NodeKind::Start | NodeKind::End));
		}
	}
	for n in 0..2 {
		register(&office, n, json!({"supports":["expected_values"],"capabilities":[]})).await?;
	}
	let roles = [
		("writer".into(), Assignee::Agent(office.agents[0].id.clone())),
		("reader".into(), Assignee::Agent(office.agents[1].id.clone())),
		("approver".into(), Assignee::Member(office.workspace.escalation_contact.clone())),
	]
	.into();
	let approval = ApproveContract { hash: version.hash, roles, checks: Default::default() };
	person.approve_contract(id, &cid, 1, &approval).await?;
	let (writer, reader) = (office.worker(0), office.worker(1));
	let input = serde_json::from_value(json!({"needs":{"topic":"Opening hours"}}))?;
	for (changes, choice) in [(0, "Approve"), (1, "Approve"), (0, "Stop"), (2, "Stop")] {
		let root = person.start_contract(id, &cid, &input, &random()).await?;
		for round in 0..=changes {
			let items = children(&office, &root.id).await?;
			let work = items.last().unwrap();
			assert_eq!(work.step.as_ref().unwrap().step, Some(if round == 0 { 1 } else { 3 }));
			assert_eq!(work.step.as_ref().unwrap().version, Some(1));
			assert_eq!(work.expected_values[0].name, "text");
			assert_eq!(work.input.as_ref().unwrap()["needs"]["topic"], "Opening hours");
			let writing = writer.claim_work_item(id, &work.id, &claim(None), &random()).await?;
			if round > 0 {
				assert!(writing.work_item.goal.contains(&format!("Draft {}", round - 1)));
				assert!(writing.work_item.goal.contains("Give the closing time"));
				assert!(writing.related.iter().any(|item| {
					let output = item.result.as_ref().and_then(|result| result.output.as_ref());
					output.is_some_and(|v| v["values"]["findings"] == "Give the closing time")
				}));
			}
			let draft = submit(json!({"text":format!("Draft {round}")}));
			writer.submit_run(&Held::from(&writing), &draft, &random()).await?;
			let items = children(&office, &root.id).await?;
			let review = items.last().unwrap();
			assert_eq!(review.checks_id.as_ref(), Some(&work.id));
			assert_eq!(review.step.as_ref().unwrap().step, Some(2));
			let reading = reader.claim_work_item(id, &review.id, &claim(None), &random()).await?;
			if round > 0 {
				assert!(reading.work_item.goal.contains("Give the closing time"));
				assert!(reading.work_item.goal.contains("not approved"));
			}
			let prior = reading.related.iter().find(|item| item.work_item_id == work.id).unwrap();
			assert_eq!(prior.result.as_ref(), Some(&draft.result));
			let held = Held::from(&reading);
			let verdict = if changes < 2 && round == changes {
				json!({"approved":true})
			} else {
				json!({"approved":false,"findings":"Give the closing time"})
			};
			reader.submit_run(&held, &submit(verdict), &random()).await?;
		}
		let items = children(&office, &root.id).await?;
		let decision = items.last().unwrap();
		assert_eq!(decision.step.as_ref().unwrap().step, Some(if changes == 2 { 5 } else { 4 }));
		assert!(decision.goal.contains(&format!("text: Draft {changes}")));
		assert!(decision.goal.contains("Summary: Ready"));
		assert!(decision.goal.contains("worker 0") && decision.goal.contains("worker 1"));
		assert!(decision.goal.contains("Read the draft"));
		assert_eq!(decision.goal.contains("not approved"), changes == 2);
		assert_eq!(decision.goal.contains("Give the closing time"), changes == 2);
		assert!(decision.goal.ends_with("What this run is for:\ntopic: Opening hours"));
		if changes > 0 {
			assert!(!decision.goal.contains("text: Draft 0"));
		}
		choose(&office, decision, choice).await?;
		let run = person.get_contract_run(id, &root.id).await?;
		let done = choice == "Approve";
		assert_eq!(run.state, if done { ContractRunState::Done } else { ContractRunState::Stopped });
		let result = person.get_work_item(id, root.id.as_str()).await?.result;
		assert_eq!(result, done.then(|| submit(json!({"text":format!("Draft {changes}")})).result));
		let graph = person.get_contract_graph(id, &root.id).await?;
		assert_eq!(graph.nodes.len(), items.len() + 2);
		assert!(matches!(&graph.nodes[items.len()].evidence, Some(Evidence::Decide { choice: c, .. }) if c == choice));
		follows(&office, &root.id).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_escalation_can_name_a_failed_order() -> Outcome {
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	for escalation in [true, false] {
		let mut spec = steps();
		if escalation {
			spec["steps"][3].as_object_mut().unwrap().remove("release");
		}
		let cid = approve(&guild, &office, spec).await?;
		let root = person.start_contract(id, &cid, &start(6), &random()).await?;
		let child = &children(&office, &root.id).await?[0];
		let close = Close { outcome: CloseAs::Canceled, reason: "Withdrawn".into() };
		person.close_work_item(id, &child.id, &close, &random()).await?;
		let items = children(&office, &root.id).await?;
		if escalation {
			assert_eq!(items.len(), 2);
			assert_eq!(items[1].input.as_ref().unwrap()["subject"]["of"], "1");
			choose(&office, &items[1], "Stop").await?;
			assert_eq!(person.get_contract_run(id, &root.id).await?.state, ContractRunState::Stopped);
		} else {
			assert_eq!(items.len(), 1);
			assert_eq!(person.get_contract_run(id, &root.id).await?.state, ContractRunState::Failed);
		}
		follows(&office, &root.id).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn timing_out_is_distinct_from_exiting_with_code_124() -> Outcome {
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	for (code, timeout) in [(0, true), (124, false)] {
		let root = person.start_contract(id, &cid, &start(1), &random()).await?;
		write(&office, &children(&office, &root.id).await?[0]).await?;
		let checker = office.worker(0);
		let held = take(&checker, &children(&office, &root.id).await?[1]).await?;
		let mut answer = report();
		let values = &mut answer.result.output.as_mut().unwrap()["values"];
		values["exit_code"] = json!(code);
		values["timed_out"] = json!(timeout);
		checker.submit_run(&held, &answer, &random()).await?;
		let graph = person.get_contract_graph(id, &root.id).await?;
		assert!(matches!(&graph.nodes[2].evidence, Some(Evidence::Check { timed_out, exit_code, passed: false, .. })
				if *timed_out == timeout && *exit_code == code));
		follows(&office, &root.id).await?;
	}
	guild.clean().await
}

async fn ended(office: &Office, root: &WorkItemId, reason: &str, detail: &str) -> Outcome {
	let id = &office.workspace.id;
	let run = office.person.get_contract_run(id, root).await?;
	assert_eq!(run.state, ContractRunState::Failed);
	let history = office.person.list_contract_history(id, root, &PageQuery::default()).await?;
	let end = history.items.last().unwrap();
	assert_eq!(end.kind, ChainKind::Ended);
	let body = end.body.as_ref().unwrap();
	assert_eq!(body["reason"], reason);
	let recorded = body["detail"].as_str().unwrap();
	assert!(recorded.contains(detail));
	assert_eq!(json!(run)["ended"], json!({"reason":reason,"detail":recorded}));
	follows(office, root).await
}

#[tokio::test(flavor = "multi_thread")]
async fn starting_rechecks_even_assignments_that_are_not_in_the_first_turn() -> Outcome {
	use guild_client::contract::org::{PutMember, Role};
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	person.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let bob = client(&guild.url, "dev-person-bob");
	for (n, settings, role) in [
		(1, json!({"supports":[]}), "/roles/reader"),
		(1, json!({"access":"owner"}), "/roles/reader"),
		(1, json!({"takes_work":false}), "/roles/reader"),
		(1, json!({"state":"paused"}), "/roles/reader"),
		(0, json!({"supports":["commands"]}), "/checks/validate"),
		(0, json!({"supports":["expected_values"]}), "/checks/validate"),
		(0, json!({"capabilities":["command:validate_extended"]}), "/checks/validate"),
		(1, json!({"state":"archived"}), "/roles/reader"),
	] {
		register(&office, n, settings).await?;
		for (version, field) in [(None, ""), (Some(1), "/version")] {
			let request = StartContract { version, ..start(1) };
			let Err(guild_client::Error::Refused(err)) = bob.start_contract(id, &cid, &request, &random()).await else {
				panic!("started despite {role}")
			};
			assert_eq!(err.problem.errors[0].field, field);
			assert!(err.problem.detail.contains(role.rsplit('/').next().unwrap()));
		}
		assert!(guild.all("work_items").await?.is_empty());
		register(&office, n, json!({"state":"active","takes_work":true})).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_later_batch_rechecks_assignments_before_issuing_any_order() -> Outcome {
	let (guild, office) = setup(2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	for (n, settings, role) in
		[(0, json!({"capabilities":["command:other"]}), "validate"), (1, json!({"supports":[]}), "reader")]
	{
		let root = person.start_contract(id, &cid, &start(1), &random()).await?;
		register(&office, n, settings).await?;
		write(&office, &children(&office, &root.id).await?[0]).await?;
		let items = children(&office, &root.id).await?;
		assert_eq!(items.len(), 1);
		assert_eq!(items[0].status, Status::Completed);
		ended(&office, &root.id, "order_refused", role).await?;
		legacy_end(&guild, &office, &root.id, "order_refused").await?;
		register(&office, n, json!({})).await?;
	}
	guild.clean().await
}

async fn lost_membership_run() -> Outcome<(Guild, Office, WorkItemId)> {
	use guild_client::contract::org::{PutMember, Role};
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	let bob = client(&guild.url, "dev-person-bob");
	person.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let root = bob.start_contract(id, &cid, &start(1), &random()).await?;
	let first = children(&office, &root.id).await?.remove(0);
	let held = take(person, &first).await?;
	person.remove_member(id, "bob").await?;
	person.submit_run(&held, &draft(), &random()).await?;
	ended(&office, &root.id, "access_lost", "membership").await?;
	Ok((guild, office, root.id))
}

#[tokio::test(flavor = "multi_thread")]
async fn losing_membership_is_distinct_from_losing_the_right_to_give_work() -> Outcome {
	let (guild, office, root) = lost_membership_run().await?;
	legacy_end(&guild, &office, &root, "access_lost").await?;
	guild.clean().await
}

#[cfg(guild_builtin = "chrono-harness-engineering")]
async fn engineering() -> Outcome<(Guild, Office, ContractId, ContractVersion)> {
	let (guild, office) = setup(2).await?;
	let (cid, version) = approve_engineering(&office).await?;
	Ok((guild, office, cid, version))
}

#[cfg(guild_builtin = "chrono-harness-engineering")]
async fn approve_engineering(office: &Office) -> Outcome<(ContractId, ContractVersion)> {
	use guild_client::contract::common::Party;
	let (id, person) = (&office.workspace.id, &office.person);
	let source = CreateContract::BuiltIn { built_in: "chrono-harness-engineering".into() };
	let cid = person.create_contract(id, &source, &random()).await?.id;
	let version = person.get_contract_version(id, &cid, 1).await?;
	let checker = office.agents[0].id.clone();
	for n in 0..3 {
		register(office, n, json!({"capabilities":["command:test","command:safe","command:deployed"]})).await?;
	}
	let reviewers = [Party::Agent(office.agents[1].id.clone()), Party::Agent(office.agents[2].id.clone())];
	let team = serde_json::from_value(
		json!({"name":"Review","leader":leads(&reviewers[0]),"members":reviewers,"routing":"open"}),
	)?;
	let team = person.create_department(id, &team, &random()).await?;
	let member = Assignee::Member(office.workspace.escalation_contact.clone());
	let roles = [
		("planner".into(), member.clone()),
		("builder".into(), member.clone()),
		("approver".into(), member.clone()),
		("merger".into(), member),
		("reviewer".into(), Assignee::from(team.id)),
		("tester".into(), Assignee::Agent(office.agents[1].id.clone())),
	]
	.into();
	let checks = version.outline.commands.iter().map(|c| (c.clone(), checker.clone())).collect();
	let approval = ApproveContract { hash: version.hash.clone(), roles, checks };
	person.approve_contract(id, &cid, 1, &approval).await?;
	Ok((cid, version))
}

#[cfg(guild_builtin = "chrono-harness-engineering")]
async fn original_engineering() -> Outcome<(Guild, Office, ContractId)> {
	let (guild, office, cid, _) = engineering().await?;
	let id = &office.workspace.id;
	let module = include_bytes!("contract_fixture/version-one.wasm");
	guild
		.edit("contract_versions", &format!("{id}/{cid}/0000000001"), |doc| {
			doc["module"] = json!(BASE64_STANDARD.encode(module));
			let build = &mut doc["version"]["build"];
			build["module_sha256"] = json!(body_digest(module));
			build["logic_sha256"] = json!("d53e16d90123cf7a6380e55fac439700a1090fb6435dbf7e2a9aed0dedebddd8");
			build["library"] = json!("0.1.0+69cce8c71b7e4181b340677025fd6ef7e404ad9b09b8950849b9b3cf25e6a8e6");
		})
		.await?;
	Ok((guild, office, cid))
}

#[cfg(guild_builtin = "chrono-harness-engineering")]
#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_workspace_copy_starts_continues_and_replays_with_its_original_build() -> Outcome {
	let (guild, office, cid) = original_engineering().await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let original = "141dc59ae9e14aa187014d884d5003cb6e142b79a488ee4a43cf4b930e3ab3e7";
	let proof = "d53e16d90123cf7a6380e55fac439700a1090fb6435dbf7e2a9aed0dedebddd8";
	let input = serde_json::from_value(json!({"needs":{"goal":"Review a change","ask_before_merge":true}}))?;
	let root = person.start_contract(id, &cid, &input, &random()).await?;
	let history = person.list_contract_history(id, &root.id, &PageQuery::default()).await?;
	let start = history.items[0].body.as_ref().unwrap();
	assert_eq!(start["module_sha256"], original);
	assert_eq!(start["logic_sha256"], proof);
	follows(&office, &root.id).await?;
	let plan = children(&office, &root.id).await?.remove(0);
	let held = take(person, &plan).await?;
	person.submit_run(&held, &submit(json!({})), &random()).await?;
	assert_eq!(children(&office, &root.id).await?[1].step.as_ref().unwrap().step, Some(2));
	follows(&office, &root.id).await?;
	guild.clean().await
}

#[cfg(guild_builtin = "chrono-harness-engineering")]
#[tokio::test(flavor = "multi_thread")]
async fn the_merged_result_gets_its_own_check_and_review() -> Outcome {
	let (guild, office, cid, version) = engineering().await?;
	let (id, person) = (&office.workspace.id, &office.person);
	for vote in [false, true] {
		let input = serde_json::from_value(json!({"needs":{"goal":"Test the change","ask_before_merge":vote}}))?;
		let root = person.start_contract(id, &cid, &input, &random()).await?;
		let mut sequence = vec![1, 2, 3, 5, 5, if vote { 7 } else { 4 }, 8, 9, 10];
		if !vote {
			sequence.splice(5..5, [6, 3, 5, 5]);
		}
		let mut commit = String::new();
		let mut branch = "proposal";
		let mut reviewer = 1;
		for (i, step) in sequence.into_iter().enumerate() {
			let items = children(&office, &root.id).await?;
			let item = &items[i];
			assert_eq!(item.step.as_ref().unwrap().step, Some(step));
			if matches!(step, 7 | 8) {
				assert!(item.goal.contains("Run tests") && item.goal.contains("passed"));
				assert_eq!(item.goal.matches("Review the change").count(), 2);
				assert_eq!(item.goal.matches(": approved.").count(), 2);
				for worker in ["worker 0", "worker 1", "worker 2"] {
					assert!(item.goal.contains(worker));
				}
			}
			if step == 7 {
				why(item, "Every check and review of this result passed. This workflow asks a person here.");
			}
			if step == 8 {
				assert_eq!(
					item.goal.contains("Decided in this run: Merge this change? No ends the run. Yes, by "),
					vote
				);
				assert_eq!(item.goal.contains(&format!("It is about exactly this commit: {commit}.")), vote);
				assert_eq!(
					item.goal.contains(
						"No person has to approve: safe passed for this commit, and the run was started with ask_before_merge = no."
					),
					!vote
				);
			}
			if step == 10 {
				assert!(item.goal.contains("Check the merged commit on the test system"));
				assert!(item.goal.contains("worker 0") && item.goal.contains("passed"));
				assert!(!item.goal.contains("Decided in this run:"));
			}
			if step > 2 {
				assert_eq!(item.input.as_ref().unwrap()["commit"], commit);
				assert_eq!(item.input.as_ref().unwrap()["branch"], branch);
				assert!(item.goal.contains(branch));
				let pinned = item.goal.find(&format!("\nCommit {commit}")).unwrap();
				assert!(pinned < item.goal.find("What this run is for:").unwrap(), "step {step}");
			}
			let (worker, answer) = match step {
				1 => (person.clone(), submit(json!({}))),
				2 | 6 | 8 => {
					assert_eq!(item.expected_values, version.outline.steps[step as usize - 1].gives);
					commit = step.to_string().repeat(40);
					if step == 8 {
						branch = "merged";
					}
					let mut values = json!({"branch":branch,"commit":commit});
					if step != 8 {
						values["link"] = json!("https://example.org/change");
					}
					(person.clone(), submit(values))
				}
				3 | 4 | 9 => {
					let mut answer = report();
					let values = &mut answer.result.output.as_mut().unwrap()["values"];
					values["command"] = json!(version.outline.steps[step as usize - 1].run);
					values["commit"] = json!(commit);
					(office.worker(0), answer)
				}
				5 | 10 => {
					let client = office.worker(if step == 10 { 1 } else { reviewer });
					reviewer = 3 - reviewer;
					(client, submit(json!({"approved":vote || i!=3,"commit":commit})))
				}
				7 => {
					choose(&office, item, "Yes").await?;
					continue;
				}
				_ => unreachable!(),
			};
			let held = take(&worker, item).await?;
			worker.submit_run(&held, &answer, &random()).await?;
		}
		assert_eq!(person.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
		let graph = person.get_contract_graph(id, &root.id).await?;
		for node in &graph.nodes[1..] {
			let replaced = !vote && matches!(node.number, 2..=5);
			assert_eq!(node.state == NodeState::Stale, replaced, "node {}", node.number);
			assert_eq!(node.replaced_by.is_some(), replaced);
		}
		let final_item = person.get_work_item(id, root.id.as_str()).await?;
		assert_eq!(final_item.result.unwrap().output.unwrap()["values"]["commit"], commit);
		follows(&office, &root.id).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fixed_reviewers_new_owner_is_checked_at_start_claim_and_delivery() -> Outcome {
	use guild_client::contract::{
		org::{PutMember, Role},
		runtime::{RuntimeVisibility, UpdateRuntime},
	};
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let mut spec = steps();
	spec["roles"][1]["apart"] = json!("owners");
	let (cid, mut approval) = build(&guild, &office, spec).await?;
	person.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let runtime = person.get_runtime(&office.runtime_id).await?;
	let public = UpdateRuntime { visibility: Some(RuntimeVisibility::Public), ..Default::default() };
	person.update_runtime(&runtime.id, runtime.revision, &public, &random()).await?;
	register(&office, 0, json!({})).await?;
	register(&office, 1, json!({"owner":{"type":"person","id":"bob"}})).await?;
	approval.roles.insert("owner".into(), approval.roles["writer"].clone());
	approval.roles.insert("reader".into(), Assignee::Agent(office.agents[1].id.clone()));
	approval.checks.insert("validate".into(), office.agents[0].id.clone());
	person.approve_contract(id, &cid, 1, &approval).await?;
	let root = person.start_contract(id, &cid, &start(1), &random()).await?;
	let first = children(&office, &root.id).await?.remove(0);
	let held = take(person, &first).await?;
	let another = person.start_contract(id, &cid, &start(1), &random()).await?;
	register(&office, 1, json!({"owner":{"type":"workspace"}})).await?;
	let err = person.start_contract(id, &cid, &start(1), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	let item = children(&office, &another.id).await?.remove(0);
	let err = person.claim_work_item(id, &item.id, &claim(None), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	let err = person.submit_run(&held, &draft(), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	assert_eq!(children(&office, &root.id).await?.len(), 1);
	register(&office, 1, json!({"owner":{"type":"person","id":"bob"}})).await?;
	person.submit_run(&held, &draft(), &random()).await?;
	assert_eq!(children(&office, &root.id).await?.len(), 3);
	follows(&office, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn later_orders_use_the_starters_access_even_when_the_worker_can_assign() -> Outcome {
	use guild_client::contract::org::{PutMember, Role};
	let (guild, office) = setup(2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = approve(&guild, &office, steps()).await?;
	person.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let bob = client(&guild.url, "dev-person-bob");
	let root = bob.start_contract(id, &cid, &start(1), &random()).await?;
	register(&office, 1, json!({"access":"owner"})).await?;
	write(&office, &children(&office, &root.id).await?[0]).await?;
	assert_eq!(children(&office, &root.id).await?.len(), 1);
	ended(&office, &root.id, "order_refused", "reader").await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_needs_support_at_approval_start_order_and_claim() -> Outcome {
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	for step in [0, 2, 3] {
		for flag in [true, false] {
			let mut spec = steps();
			spec["steps"][step]["report"] = json!(flag);
			let files = CreateContract::Source { outline: spec.to_string(), source: "fn start() {}".into() };
			assert_eq!(
				p.create_contract(id, &files, &random()).await.unwrap_err().code(),
				Some(ErrorCode::InvalidRequest)
			);
		}
	}
	let (cid, approval) = reporting(&guild, &o).await?;
	let able = json!({"supports":["expected_values","commands","check_reports"]});
	let refused = |error, field: &str| {
		let guild_client::Error::Refused(err) = error else { panic!() };
		assert_eq!(err.problem.errors[0].field, field);
		assert!(err.problem.errors[0].message.contains("validate"));
	};
	register(&o, 0, json!({})).await?;
	refused(p.approve_contract(id, &cid, 1, &approval).await.unwrap_err(), "/checks/validate");
	register(&o, 0, able.clone()).await?;
	p.approve_contract(id, &cid, 1, &approval).await?;
	register(&o, 0, json!({})).await?;
	refused(p.start_contract(id, &cid, &start(1), &random()).await.unwrap_err(), "");
	register(&o, 0, able.clone()).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	register(&o, 0, json!({})).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	ended(&o, &root.id, "order_refused", "validate").await?;
	register(&o, 0, able).await?;
	let (check, _) = to_check(&o, &cid, &"a".repeat(40)).await?;
	register(&o, 0, json!({})).await?;
	refused(o.worker(0).claim_work_item(id, &check.id, &claim(None), &random()).await.unwrap_err(), "/checks/validate");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_is_required_even_when_the_command_returns_zero() -> Outcome {
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let (cid, approval) = reporting(&guild, &o).await?;
	register(&o, 0, json!({"supports":["expected_values","commands","check_reports"]})).await?;
	p.approve_contract(id, &cid, 1, &approval).await?;
	for text in [None, Some(" \n\t".into()), Some("é".repeat(1024) + "x"), Some("é".repeat(1024))] {
		let (check, _) = to_check(&o, &cid, &"a".repeat(40)).await?;
		let worker = o.worker(0);
		let held = take(&worker, &check).await?;
		let mut answer = report();
		if let Some(value) = &text {
			answer.result.output.as_mut().unwrap()["values"]["report"] = json!(value);
		}
		let key = random();
		let saved = worker.submit_run(&held, &answer, &key).await?;
		assert_eq!(saved.status, Status::Completed);
		assert_eq!(worker.submit_run(&held, &answer, &key).await?, saved);
		let graph = p.get_contract_graph(id, &check.root_id).await?;
		let evidence = json!(graph.nodes[2].evidence);
		assert_eq!(evidence["passed"], text.as_ref().is_some_and(|s| s.len() == 2048));
		let entries = p.list_contract_history(id, &check.root_id, &PageQuery::default()).await?.items;
		assert_eq!(entries.iter().filter(|e| json!(e)["evidence"] == evidence).count(), 1);
		follows(&o, &check.root_id).await?;
	}
	guild.clean().await
}
