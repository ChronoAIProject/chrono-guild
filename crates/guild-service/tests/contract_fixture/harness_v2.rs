use super::*;
use guild_client::contract::{
	ask::{Choice, StopReason},
	common::Party,
	org::UpdateDepartment,
};

const KEY: &str = "chrono-harness-engineering-v2";
const PROOF: &str = "Length preserved for every valid input";

fn source() -> CreateContract {
	CreateContract::BuiltIn { built_in: KEY.into() }
}

async fn team(o: &Office, version: &ContractVersion) -> Outcome<ApproveContract> {
	let agent = |n: usize| Assignee::Agent(o.agents[n].id.clone());
	let person = Assignee::Member(o.workspace.escalation_contact.clone());
	let (work, judge, challenger) = match o.agents.len() {
		3 => (person.clone(), agent(0), agent(0)),
		4.. => (agent(0), agent(3), agent(1)),
		_ => panic!("expected at least three agents"),
	};
	let commands = &version.outline.commands;
	let capabilities = commands.iter().map(|c| format!("command:{c}")).collect::<Vec<_>>();
	for n in 0..o.agents.len() {
		let options = if n == 1 {
			json!({"capabilities":capabilities,"supports":["commands","expected_values","check_reports"]})
		} else if n == 0 {
			json!({"capabilities":["command:test","command:safe","command:deployed"]})
		} else {
			json!({})
		};
		register(o, n, options).await?;
	}
	let roles = [
		("planner".into(), work.clone()),
		("challenger".into(), challenger.clone()),
		("builder".into(), work.clone()),
		("reader".into(), agent(1)),
		("breaker".into(), agent(2)),
		("approver".into(), person),
		("judge".into(), judge),
		("merger".into(), work),
		("tester".into(), challenger),
	]
	.into();
	let checks = commands.iter().map(|c| (c.clone(), o.agents[1].id.clone())).collect();
	Ok(ApproveContract { hash: version.hash.clone(), roles, checks })
}

async fn create(o: &Office) -> Outcome<(ContractId, ApproveContract)> {
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = p.create_contract(id, &source(), &random()).await?.id;
	let version = p.get_contract_version(id, &cid, 1).await?;
	Ok((cid, team(o, &version).await?))
}

async fn ready() -> Outcome<(Guild, Office, ContractId)> {
	let (guild, o) = with_agents(2, 4).await?;
	let (cid, approval) = create(&o).await?;
	o.person.approve_contract(&o.workspace.id, &cid, 1, &approval).await?;
	Ok((guild, o, cid))
}

fn inputs(show: bool, vote: bool, delegate: bool) -> StartContract {
	serde_json::from_value(json!({"needs":{"goal":"Keep the last entry","show_plan":show,
		"ask_before_merge":vote,"agents_decide":delegate}}))
	.unwrap()
}

struct Run<'a> {
	o: &'a Office,
	root: WorkItemId,
}

fn step(item: &WorkItem) -> u32 {
	item.step.as_ref().unwrap().step.unwrap()
}

fn why(question: &WorkItem, reason: &str) {
	let (opening, _) = question.goal.split_once("\n\nYour role:").unwrap();
	assert_eq!(opening, format!("{}\n\nWhy you are asked:\n{reason}", question.title));
}

fn build_result(commit: &str) -> Submit {
	submit(json!({
		"link":"https://example.org/change", "commit":commit,
		"failed_before":"The single-entry test lost its only entry",
		"evidence":"Length proven, round trip tested, valid input assumed"
	}))
}

impl<'a> Run<'a> {
	async fn start(o: &'a Office, cid: &ContractId, vote: bool) -> Outcome<Self> {
		Self::with_options(o, cid, false, vote, false).await
	}

	async fn with_options(o: &'a Office, cid: &ContractId, show: bool, vote: bool, delegate: bool) -> Outcome<Self> {
		let input = inputs(show, vote, delegate);
		let root = o.person.start_contract(&o.workspace.id, cid, &input, &random()).await?;
		Ok(Self { o, root: root.id })
	}

	async fn open<const N: usize>(&self, expected: [u32; N]) -> Outcome<[WorkItem; N]> {
		let query = WorkItemQuery { parent_id: Some(self.root.clone()), limit: Some(63), ..Default::default() };
		let mut items = self.o.person.list_work_items(&self.o.workspace.id, &query).await?.items;
		items.retain(|item| !item.status.is_terminal());
		items.sort_by_key(|item| item.step.as_ref().unwrap().number);
		assert_eq!(items.iter().map(step).collect::<Vec<_>>(), expected);
		Ok(items.try_into().unwrap())
	}

	async fn send(&self, item: &WorkItem, answer: Submit) -> Outcome {
		let worker = match item.assignee.as_ref().unwrap() {
			Assignee::Member(_) => self.o.person.clone(),
			Assignee::Agent(id) => self.o.runtime.as_agent(id),
			Assignee::Department { id, .. } => self.department_worker(id, item).await?,
		};
		worker.submit_run(&take(&worker, item).await?, &answer, &random()).await?;
		Ok(())
	}

	async fn department_worker(&self, department: &DepartmentId, item: &WorkItem) -> Outcome<Client> {
		let (id, p) = (&self.o.workspace.id, &self.o.person);
		let first = self.o.worker(0);
		if !item.holds.contains(&Hold::Capacity) {
			return Ok(first);
		}
		let refused = first.claim_work_item(id, &item.id, &claim(None), &random()).await.unwrap_err();
		assert_eq!(refused.code(), Some(ErrorCode::NotIndependent));
		let graph = p.get_contract_graph(id, &self.root).await?;
		let waiting = &graph.nodes[item.step.as_ref().unwrap().number as usize];
		assert_eq!(waiting.state, NodeState::Queued);
		assert_eq!(waiting.who, None);
		assert_eq!(waiting.waits_for, Some(WaitReason::Capacity));
		let (other, worker) = match waiting.role.as_deref().unwrap() {
			"builder" | "merger" => (Party::Member(self.o.workspace.escalation_contact.clone()), p.clone()),
			role => {
				let n = if role == "breaker" { 2 } else { 1 };
				(Party::Agent(self.o.agents[n].id.clone()), self.o.worker(n))
			}
		};
		let mut team = p.get_department(id, department).await?;
		team.members.push(other);
		let add = UpdateDepartment { members: Some(team.members), ..Default::default() };
		p.update_department(id, department, team.revision, &add, &random()).await?;
		Ok(worker)
	}

	async fn plan(&self) -> Outcome<WorkItem> {
		let [plan] = self.open([1]).await?;
		let answer = submit(reviewed_setup::plan_values());
		self.send(&plan, answer).await?;
		let [challenge] = self.open([2]).await?;
		Ok(challenge)
	}

	async fn build(&self, number: u32, commit: &str) -> Outcome<[WorkItem; 3]> {
		let [build] = self.open([number]).await?;
		self.send(&build, build_result(commit)).await?;
		let checks = self.open([4, 5, 6]).await?;
		for item in &checks {
			assert_eq!(item.input.as_ref().unwrap()["check"]["commit"], commit);
		}
		Ok(checks)
	}

	async fn proposed(&self, commit: &str) -> Outcome<[WorkItem; 3]> {
		let challenge = self.plan().await?;
		self.send(&challenge, submit(json!({"approved":true}))).await?;
		self.build(3, commit).await
	}

	async fn stop(&self) -> Outcome {
		let [question] = self.open([16]).await?;
		choose(self.o, &question, "I take over").await?;
		let run = self.o.person.get_contract_run(&self.o.workspace.id, &self.root).await?;
		assert_eq!(run.state, ContractRunState::Stopped);
		follows(self.o, &self.root).await
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn disabling_reviewed_contracts_blocks_new_runs_but_keeps_claims_and_answers() -> Outcome {
	let mut guild = Guild::with(1, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let url = &guild.replicas[0].url;
	let callers = [client(url, "dev-person-alice"), client(url, "dev-service-svc")];
	let o = Office::open_as(callers, Delivery::Stream, 4, 2).await?;
	let (id, off) = (&o.workspace.id, &o.person);
	let catalog = off.list_built_in_contracts().await?;
	assert!(!catalog.items.iter().any(|c| c.key == KEY));
	let (cid, _) = approve_engineering(&o).await?;
	let files = CreateContract::Source {
		outline: include_str!("../../../../contracts/builder/tests/reviewed-basic/outline.json").into(),
		source: include_str!("../../../../contracts/builder/tests/reviewed-basic/contract.rs").into(),
	};
	let disabled = |err| {
		let guild_client::Error::Refused(e) = err else { panic!("expected a refusal") };
		assert_eq!(e.problem.code, ErrorCode::InvalidState);
		assert_eq!(e.problem.detail, "Reviewed contracts are switched off.");
	};
	for request in [&source(), &files] {
		disabled(off.create_contract(id, request, &random()).await.unwrap_err());
		disabled(off.publish_contract_version(id, &cid, request, &random()).await.unwrap_err());
	}
	guild.settings.push(("GUILD_REVIEWED_CONTRACTS", "true".into()));
	guild.add().await?;
	let on = client(&guild.replicas[1].url, "dev-person-alice");
	assert!(on.list_built_in_contracts().await?.items.iter().any(|c| c.key == KEY));
	let custom = on.create_contract(id, &files, &random()).await?;
	on.publish_contract_version(id, &custom.id, &files, &random()).await?;
	let next = on.publish_contract_version(id, &cid, &source(), &random()).await?;
	assert_eq!(next.number, 2);
	on.approve_contract(id, &cid, 2, &team(&o, &next).await?).await?;
	let input = inputs(true, false, true);
	let key = random();
	let root = on.start_contract(id, &cid, &input, &key).await?;
	guild.replicas[1].kill().await;
	assert_eq!(off.start_contract(id, &cid, &input, &key).await?, root);
	disabled(off.start_contract(id, &cid, &input, &random()).await.unwrap_err());
	disabled(off.start_contract(id, &custom.id, &input, &random()).await.unwrap_err());
	let run = Run { o: &o, root: root.id };
	let challenge = run.plan().await?;
	run.send(&challenge, submit(json!({"approved":true}))).await?;
	let [question] = run.open([17]).await?;
	why(&question, "The plan is waiting for your answer.");
	choose(&o, &question, "Stop").await?;
	assert_eq!(off.get_contract_run(id, &run.root).await?.state, ContractRunState::Stopped);
	run.open([]).await?;
	follows(&o, &run.root).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn catalog_links_both_versions() -> Outcome {
	let (guild, o) = with_agents(2, 4).await?;
	let catalog = o.person.list_built_in_contracts().await?;
	let entry = |key: &str| catalog.items.iter().find(|v| v.key == key).unwrap();
	let first = entry("chrono-harness-engineering");
	let second = entry(KEY);
	assert_eq!(first.name, second.name);
	assert!(json!(first).get("replaces").is_none());
	assert_eq!(json!(second)["replaces"], first.key);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn conflicting_fixed_roles_are_named_at_approval() -> Outcome {
	let (guild, o) = with_agents(2, 4).await?;
	let (cid, approval) = create(&o).await?;
	let refuse = async |bad: ApproveContract, field: &str| -> Outcome {
		let result = o.person.approve_contract(&o.workspace.id, &cid, 1, &bad).await;
		let Err(guild_client::Error::Refused(err)) = result else { panic!("accepted conflict at {field}") };
		assert_eq!(err.problem.code, ErrorCode::NotIndependent);
		assert_eq!(err.problem.errors[0].field, field);
		Ok(())
	};
	let mut same = approval.clone();
	same.roles.insert("breaker".into(), approval.roles["reader"].clone());
	refuse(same, "/roles/breaker").await?;

	let work = ["planner", "builder", "merger"];
	for role in work {
		let mut one = approval.clone();
		for other in work {
			if other != role {
				one.roles.insert(other.into(), approval.roles["approver"].clone());
			}
		}
		for reviewer in ["challenger", "reader", "breaker", "tester"] {
			let mut bad = one.clone();
			bad.roles.insert(reviewer.into(), one.roles[role].clone());
			refuse(bad, &format!("/roles/{reviewer}")).await?;
		}
		one.checks.insert("test".into(), o.agents[0].id.clone());
		refuse(one, "/checks/test").await?;
	}
	let mut swapped = approval.clone();
	swapped.roles.insert("reader".into(), approval.roles["breaker"].clone());
	swapped.roles.insert("breaker".into(), approval.roles["reader"].clone());
	o.person.approve_contract(&o.workspace.id, &cid, 1, &swapped).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn fixed_assignments_and_department_claims_follow_the_same_role_table() -> Outcome {
	let roles = [
		("judge", &[][..]),
		("checks", &[]),
		("approver", &[]),
		("planner", &["approver"]),
		("challenger", &["approver", "judge", "checks"]),
		("builder", &["approver", "planner"]),
		("reader", &["approver", "challenger", "checks"]),
		("breaker", &["approver", "challenger", "checks"]),
		("merger", &["approver", "planner", "builder"]),
		("tester", &["approver", "challenger", "reader", "breaker", "judge", "checks"]),
	];
	let (guild, o) = with_agents(2, roles.len() - 1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let (cid, mut fixed) = create(&o).await?;
	let mut members = o.agents.iter().map(|a| Party::Agent(a.id.clone())).collect::<Vec<_>>();
	members.insert(2, Party::Member(o.workspace.escalation_contact.clone()));
	let pool = serde_json::from_value(json!({
		"name":"Engineering","leader":leads(&members[0]),"members":members,"routing":"open"
	}))?;
	let dept = p.create_department(id, &pool, &random()).await?;
	let assignee = |i: usize| match &members[i] {
		Party::Agent(id) => Assignee::Agent(id.clone()),
		Party::Member(id) => Assignee::Member(id.clone()),
	};
	for (i, &(role, _)) in roles.iter().enumerate() {
		if role != "checks" {
			fixed.roles.insert(role.into(), assignee(i));
		}
	}
	let mut pooled = fixed.clone();
	for &(role, _) in &roles[3..] {
		pooled.roles.insert(role.into(), Assignee::from(dept.id.clone()));
	}
	for (i, &(role, allowed)) in roles.iter().enumerate().skip(3) {
		for (j, &(other, _)) in roles[..i].iter().enumerate() {
			let mut pair = fixed.clone();
			pair.roles.insert(role.into(), assignee(j));
			let result = p.approve_contract(id, &cid, 1, &pair).await;
			if allowed.contains(&other) {
				result?;
			} else {
				assert_eq!(result.unwrap_err().code(), Some(ErrorCode::NotIndependent), "{role} with {other}");
			}
		}
	}
	p.approve_contract(id, &cid, 1, &pooled).await?;
	for (i, &(role, allowed)) in roles.iter().enumerate().skip(3) {
		for (j, &(other, _)) in roles[..i].iter().enumerate() {
			let run = Run::with_options(&o, &cid, true, false, true).await?;
			for (k, &(name, _)) in roles.iter().enumerate().skip(3) {
				let item = children(&o, &run.root)
					.await?
					.into_iter()
					.find(|item| item.step.as_ref().unwrap().role.as_deref() == Some(name))
					.unwrap();
				let worker = match &members[if k == i { j } else { k }] {
					Party::Member(_) => p.clone(),
					Party::Agent(id) => o.runtime.as_agent(id),
				};
				let result = worker.claim_work_item(id, &item.id, &claim(None), &random()).await;
				if k == i && !allowed.contains(&other) {
					assert_eq!(result.unwrap_err().code(), Some(ErrorCode::NotIndependent), "{role} with {other}");
					break;
				}
				let held = Held::from(&result?);
				let answer = match name {
					"planner" => submit(reviewed_setup::plan_values()),
					"challenger" => submit(json!({"approved":true})),
					"builder" => build_result(&"a".repeat(40)),
					"merger" => submit(json!({"commit":"b".repeat(40)})),
					_ => verdict(&item, true),
				};
				worker.submit_run(&held, &answer, &random()).await?;
				match name {
					"challenger" => {
						choose(&o, &run.open([17]).await?[0], "Build it").await?;
					}
					"builder" => run.green(&run.open([4, 5, 6]).await?).await?,
					"breaker" => {
						let [safe, data] = run.open([10, 19]).await?;
						run.send(&safe, verdict(&safe, false)).await?;
						run.green(&[data]).await?;
						run.green(&run.open([18]).await?).await?;
					}
					"merger" => run.green(&run.open([13, 14]).await?).await?,
					"tester" => assert_eq!(p.get_contract_run(id, &run.root).await?.state, ContractRunState::Done),
					_ => {}
				}
			}
		}
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn approval_names_missing_assignments_and_start_rechecks_report_support() -> Outcome {
	let (guild, o) = with_agents(2, 4).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let (cid, approval) = create(&o).await?;
	for (field, message) in [("/roles/breaker", "needs an assignee"), ("/checks/prove", "needs a check agent")] {
		let mut bad = approval.clone();
		if field.starts_with("/roles") {
			bad.roles.remove("breaker");
		} else {
			bad.checks.remove("prove");
		}
		let result = p.approve_contract(id, &cid, 1, &bad).await;
		let Err(guild_client::Error::Refused(e)) = result else { panic!("accepted missing {field}") };
		assert_eq!(e.problem.errors[0].field, field);
		assert!(e.problem.errors[0].message.contains(message), "{e:?}");
	}
	p.approve_contract(id, &cid, 1, &approval).await?;
	register(&o, 1, json!({"capabilities":["command:test","command:prove"]})).await?;
	let input = StartContract { version: Some(1), ..inputs(false, true, false) };
	let result = p.start_contract(id, &cid, &input, &random()).await;
	let Err(guild_client::Error::Refused(e)) = result else { panic!("started without report support") };
	assert_eq!(e.problem.errors[0].field, "/version");
	assert_eq!(e.problem.errors[0].message, "/checks/prove: choose an agent that can report what prove checked");
	guild.clean().await
}

async fn retry(o: &Office, item: &WorkItem, attempt: u32, more: bool) -> Outcome {
	let (id, p) = (&o.workspace.id, &o.person);
	let worker = o.worker(1);
	let before = p.get_contract_run(id, &item.root_id).await?;
	let held = take(&worker, item).await?;
	let failure = Failure { code: "unavailable".into(), message: "Tool missing".into() };
	let fail = Fail { failure, retryable: true, usage: None };
	let result = worker.fail_run(&held, &fail, &random()).await?;
	assert_eq!(p.get_contract_run(id, &item.root_id).await?, before);
	assert_eq!(result.id, item.id);
	assert_eq!(result.attempts, attempt);
	assert_eq!(p.list_runs(id, &item.id, &PageQuery::default()).await?.items.len(), attempt as usize);
	if more {
		assert_eq!(result.status, Status::Queued);
		return until("retry on the same item", 30, async || {
			tokio::time::sleep(std::time::Duration::from_secs(1)).await;
			Ok(p.get_work_item(id, item.id.as_str()).await?.holds.is_empty().then_some(()))
		})
		.await;
	}
	cancel_attempts(o, &result, &held, "Tool missing").await
}

async fn cancel_attempts(o: &Office, item: &WorkItem, held: &Held, reason: &str) -> Outcome {
	let (id, p) = (&o.workspace.id, &o.person);
	assert_eq!(item.status, Status::Waiting, "step {}", step(item));
	let Some(WaitFor::Decision { ask_id }) = &item.waiting_for else { panic!() };
	let ask = p.get_ask(id, ask_id).await?;
	let AskBody::Decision { reason: StopReason::Attempts, detail: Some(detail), .. } = ask.body else { panic!() };
	for part in [&item.title, reason, "log", held.run_id.as_str()] {
		assert!(detail.contains(part), "{detail}");
	}
	let answer = Answer::Decision { choice: Choice::Cancel, assignee: None, note: String::new() };
	p.answer_ask(id, ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_asks_after_two_attempts() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let run = Run::start(&o, &cid, true).await?;
	let item = run.plan().await?;
	retry(&o, &item, 1, true).await?;
	retry(&o, &item, 2, false).await?;
	run.stop().await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_counted_return_names_the_step_and_run_at_the_attempt_limit() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let run = Run::start(&o, &cid, false).await?;
	let item = run.plan().await?;
	let worker = o.worker(1);
	let release = Release { counts: true, reason: "Restarting".into(), usage: None, continuation: None };
	let first = worker.release_run(&take(&worker, &item).await?, &release, &random()).await?;
	assert_eq!(first.attempts, 1);
	next_check_attempt(&guild, &o, &first).await?;
	let last = take(&worker, &item).await?;
	let result = worker.release_run(&last, &release, &random()).await?;
	assert_eq!(result.attempts, 2);
	cancel_attempts(&o, &result, &last, &release.reason).await?;
	run.stop().await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_without_a_reason_still_names_the_step_and_ordinary_work_keeps_its_note() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let update = serde_json::from_value(json!({"limits":{"max_attempts":1}}))?;
	p.update_workspace(id, p.get_workspace(id).await?.revision, &update, &random()).await?;
	let worker = o.worker(1);
	let run = Run::start(&o, &cid, true).await?;
	let step = run.plan().await?;
	let held = take(&worker, &step).await?;
	let release = Release { reason: String::new(), counts: true, continuation: None, usage: None };
	let result = worker.release_run(&held, &release, &random()).await?;
	cancel_attempts(&o, &result, &held, "returned the step").await?;
	run.stop().await?;

	let work = o.assign(1).await?;
	let release = Release { reason: "restarting".into(), ..release };
	let result = worker.release_run(&take(&worker, &work).await?, &release, &random()).await?;
	let Some(WaitFor::Decision { ask_id }) = result.waiting_for else { panic!() };
	let ask = p.get_ask(id, &ask_id).await?;
	let AskBody::Decision { reason: StopReason::Attempts, detail, .. } = ask.body else { panic!() };
	assert_eq!(detail, Some(release.reason));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_asks_after_two_attempts_then_waits_for_its_siblings() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let run = Run::start(&o, &cid, true).await?;
	let [test, prove, rules] = run.proposed(&"a".repeat(40)).await?;
	retry(&o, &test, 1, true).await?;
	retry(&o, &test, 2, false).await?;
	run.open([5, 6]).await?;
	run.green(&[prove, rules]).await?;
	run.stop().await?;
	guild.clean().await
}

fn verdict(item: &WorkItem, pass: bool) -> Submit {
	let input = item.input.as_ref().unwrap();
	if item.step.as_ref().unwrap().kind == StepKind::Review {
		let n = step(item);
		return submit(json!({"approved":pass,"commit":input["commit"],"findings":format!("Finding {n}")}));
	}
	let mut answer = report();
	let values = &mut answer.result.output.as_mut().unwrap()["values"];
	values["command"] = input["check"]["run"].clone();
	values["commit"] = input["commit"].clone();
	values["exit_code"] = json!(u32::from(!pass));
	match input["check"]["run"].as_str() {
		Some("prove") => values["report"] = json!(PROOF),
		Some("safe") => values["report"] = json!(if pass { "No risk found" } else { "Needs review" }),
		Some("keeps_data") => values["report"] = json!(if pass { "Data kept" } else { "Deletion possible" }),
		_ => {}
	}
	answer
}

impl Run<'_> {
	async fn green(&self, items: &[WorkItem]) -> Outcome {
		for item in items {
			self.send(item, verdict(item, true)).await?;
		}
		Ok(())
	}

	async fn reviewed(&self, checks: &[WorkItem]) -> Outcome {
		self.green(checks).await?;
		self.green(&self.open([7, 8]).await?).await
	}

	async fn finish_with_vote(&self) -> Outcome {
		let (commit, merged) = ("a".repeat(40), "b".repeat(40));
		self.reviewed(&self.proposed(&commit).await?).await?;
		choose(self.o, &self.open([11]).await?[0], "Yes").await?;
		let trial = self.merge(&commit, &merged).await?;
		self.done(&trial, &merged).await
	}

	async fn merge(&self, commit: &str, merged: &str) -> Outcome<[WorkItem; 2]> {
		let [merge] = self.open([12]).await?;
		assert_eq!(merge.input.as_ref().unwrap()["commit"], commit);
		self.send(&merge, submit(json!({"commit":merged}))).await?;
		let trial = self.open([13, 14]).await?;
		for item in &trial {
			assert_eq!(item.input.as_ref().unwrap()["check"]["commit"], merged);
		}
		Ok(trial)
	}

	async fn done(&self, trial: &[WorkItem], merged: &str) -> Outcome {
		self.green(trial).await?;
		let [tester] = self.open([15]).await?;
		assert_eq!(tester.input.as_ref().unwrap()["commit"], merged);
		self.green(&[tester]).await?;
		let (p, id) = (&self.o.person, &self.o.workspace.id);
		assert_eq!(p.get_contract_run(id, &self.root).await?.state, ContractRunState::Done);
		let work = p.get_work_item(id, self.root.as_str()).await?;
		assert_eq!(work.result.unwrap().output.unwrap()["values"]["commit"], merged);
		follows(self.o, &self.root).await
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn four_agents_and_a_person_finish_with_and_without_a_vote() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let (commit, merged) = ("a".repeat(40), "b".repeat(40));
	for show in [false, true] {
		for delegate in [false, true] {
			for vote in [false, true] {
				let run = Run::with_options(&o, &cid, show, vote, delegate).await?;
				run.send(&run.plan().await?, submit(json!({"approved":true}))).await?;
				if show {
					choose(&o, &run.open([17]).await?[0], "Build it").await?;
				}
				let checks = run.build(3, &commit).await?;
				run.green(&checks).await?;
				let reviews = run.open([7, 8]).await?;
				let workers =
					[0, 1].map(|n| client(&guild.replicas[n].url, "dev-service-svc").as_agent(&o.agents[n + 1].id));
				for index in if vote { [1, 0] } else { [0, 1] } {
					let item = &reviews[index];
					let worker = &workers[index];
					let held = worker.claim_work_item(id, &item.id, &claim(None), &random()).await?;
					assert!(held.work_item.goal.contains(PROOF));
					let held = Held::from(&held);
					let answer = verdict(item, true);
					let key = random();
					let saved = worker.submit_run(&held, &answer, &key).await?;
					let other =
						client(&guild.replicas[1 - index].url, "dev-service-svc").as_agent(&o.agents[index + 1].id);
					assert_eq!(other.submit_run(&held, &answer, &key).await?, saved);
				}
				if vote {
					let [question] = run.open([11]).await?;
					why(&question, "All checks and reviews passed, and this run asks before every merge.");
					choose(&o, &question, "Yes").await?;
				} else {
					let [safe, data] = run.open([10, 19]).await?;
					if show {
						run.green(&[data]).await?;
						run.send(&safe, verdict(&safe, false)).await?;
						if delegate {
							run.green(&run.open([18]).await?).await?;
						} else {
							choose(&o, &run.open([11]).await?[0], "Yes").await?;
						}
					} else {
						run.green(&[safe, data]).await?;
					}
				}
				let trial = run.merge(&commit, &merged).await?;
				run.done(&trial, &merged).await?;
				let graph = p.get_contract_graph(id, &run.root).await?;
				let offset = usize::from(show);
				let nodes = &graph.nodes[4 + offset..=8 + offset];
				for (i, node) in nodes.iter().enumerate() {
					assert_eq!(node.kind, if i < 3 { NodeKind::Check } else { NodeKind::Review });
					assert_eq!(node.step, Some(4 + i as u32));
					assert_eq!(node.subject.as_ref().unwrap().commit.as_ref(), Some(&commit));
				}
				let evidence = &nodes[1].evidence;
				let Some(Evidence::Check { report: Some(text), passed: true, .. }) = evidence else { panic!() };
				assert_eq!(text, PROOF);
				let history = p.list_contract_history(id, &run.root, &PageQuery::default()).await?;
				assert_eq!(history.items.iter().filter(|entry| &entry.evidence == evidence).count(), 1);
				assert_eq!(
					history.items.iter().filter(|entry| entry.kind == ChainKind::Event).count(),
					13 + offset + usize::from(!vote) * (1 + offset)
				);
			}
		}
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn three_agents_suffice_when_the_approver_also_does_the_work() -> Outcome {
	let (guild, o) = with_agents(2, 3).await?;
	let (cid, approval) = create(&o).await?;
	o.person.approve_contract(&o.workspace.id, &cid, 1, &approval).await?;
	for role in ["challenger", "tester"] {
		assert_eq!(approval.roles[role], approval.roles["judge"]);
	}
	assert!(approval.checks.values().all(|worker| Assignee::Agent(worker.clone()) == approval.roles["reader"]));
	let run = Run::with_options(&o, &cid, true, false, true).await?;
	let (commit, merged) = ("a".repeat(40), "b".repeat(40));
	run.send(&run.plan().await?, submit(json!({"approved":true}))).await?;
	choose(&o, &run.open([17]).await?[0], "Build it").await?;
	run.reviewed(&run.build(3, &commit).await?).await?;
	let [safe, data] = run.open([10, 19]).await?;
	run.send(&safe, verdict(&safe, false)).await?;
	run.green(&[data]).await?;
	run.green(&run.open([18]).await?).await?;
	let trial = run.merge(&commit, &merged).await?;
	run.done(&trial, &merged).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_breaker_can_challenge_or_test_and_the_approver_can_review() -> Outcome {
	let (guild, o) = with_agents(2, 4).await?;
	for (role, shared) in [("challenger", "breaker"), ("tester", "breaker"), ("reader", "approver")] {
		let (cid, mut approval) = create(&o).await?;
		approval.roles.insert(role.into(), approval.roles[shared].clone());
		o.person.approve_contract(&o.workspace.id, &cid, 1, &approval).await?;
		let run = Run::start(&o, &cid, true).await?;
		run.finish_with_vote().await?;
		let graph = o.person.get_contract_graph(&o.workspace.id, &run.root).await?;
		assert_eq!(worker_for(&graph, role), worker_for(&graph, shared));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn publication_and_approval_keep_an_active_version_one_run_pinned() -> Outcome {
	let (guild, o) = with_agents(2, 4).await?;
	let (cid, old) = approve_engineering(&o).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let input = serde_json::from_value(json!({"needs":{"goal":"Keep the last entry","ask_before_merge":true}}))?;
	let root = p.start_contract(id, &cid, &input, &random()).await?;
	let run = Run { o: &o, root: root.id };
	let [plan] = run.open([1]).await?;
	let held = take(p, &plan).await?;
	let before = p.list_contract_history(id, &run.root, &PageQuery::default()).await?.items;
	assert_eq!(before.len(), 2);
	let next = p.publish_contract_version(id, &cid, &source(), &random()).await?;
	assert_eq!(next.number, 2);
	assert_eq!(next.contract_id.as_ref(), Some(&cid));
	let approval = team(&o, &next).await?;
	p.approve_contract(id, &cid, 2, &approval).await?;
	assert_eq!(p.list_contract_history(id, &run.root, &PageQuery::default()).await?.items, before);
	p.submit_run(&held, &submit(json!({})), &random()).await?;
	let [build] = run.open([2]).await?;
	assert_eq!(build.step.as_ref().unwrap().kind, StepKind::Work);
	let commit = "a".repeat(40);
	let result = submit(json!({"link":"https://example.org/change","commit":commit}));
	p.submit_run(&take(p, &build).await?, &result, &random()).await?;
	let [test, reader, breaker] = run.open([3, 5, 5]).await?;
	let pass = async |n, item: WorkItem| -> Outcome {
		let worker = o.worker(n);
		worker.submit_run(&take(&worker, &item).await?, &verdict(&item, true), &random()).await?;
		Ok(())
	};
	pass(0, test).await?;
	pass(1, reader).await?;
	pass(2, breaker).await?;
	choose(&o, &run.open([7]).await?[0], "Yes").await?;
	let [merge] = run.open([8]).await?;
	let merged = "b".repeat(40);
	p.submit_run(&take(p, &merge).await?, &submit(json!({"commit":merged})), &random()).await?;
	let [deployed] = run.open([9]).await?;
	pass(0, deployed).await?;
	let [tester] = run.open([10]).await?;
	pass(1, tester).await?;
	let pinned = p.get_contract_run(id, &run.root).await?;
	assert_eq!(pinned.state, ContractRunState::Done);
	assert_eq!((pinned.version, pinned.hash), (1, old.hash));
	let history = p.list_contract_history(id, &run.root, &PageQuery::default()).await?;
	assert!(history.items.starts_with(&before));
	follows(&o, &run.root).await?;
	let new = Run::start(&o, &cid, true).await?;
	let challenge = new.plan().await?;
	assert_eq!(challenge.step.unwrap().version, Some(2));
	follows(&o, &new.root).await?;
	guild.clean().await
}

async fn department_reviews(o: &Office, count: usize) -> Outcome<ContractId> {
	let (id, p) = (&o.workspace.id, &o.person);
	let (cid, mut approval) = create(o).await?;
	let reviewers = (1..=count).map(|n| Party::Agent(o.agents[n].id.clone())).collect::<Vec<_>>();
	let team = serde_json::from_value(
		json!({"name":"Review","leader":leads(&reviewers[0]),"members":reviewers,"routing":"open"}),
	)?;
	let department = p.create_department(id, &team, &random()).await?;
	for role in ["reader", "breaker"] {
		approval.roles.insert(role.into(), Assignee::from(department.id.clone()));
	}
	p.approve_contract(id, &cid, 1, &approval).await?;
	Ok(cid)
}

fn worker_for<'a>(graph: &'a ContractGraph, role: &str) -> &'a Party {
	graph.nodes.iter().find(|n| n.role.as_deref() == Some(role)).unwrap().who.as_ref().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_department_needs_different_workers_for_work_and_review() -> Outcome {
	let (guild, o) = with_agents(2, 4).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut shared = Vec::new();
	for (first, second) in [
		("planner", "reader"),
		("planner", "breaker"),
		("planner", "tester"),
		("challenger", "builder"),
		("challenger", "merger"),
		("reader", "merger"),
		("breaker", "merger"),
	] {
		let (cid, mut approval) = create(&o).await?;
		let team = serde_json::from_value(json!({
			"name":format!("{first} and {second}"), "leader":leads(&Party::Agent(o.agents[0].id.clone())), "routing":"open"
		}))?;
		let department = p.create_department(id, &team, &random()).await?;
		for role in ["planner", "builder", "merger"] {
			approval.roles.insert(role.into(), approval.roles["approver"].clone());
		}
		for role in [first, second] {
			approval.roles.insert(role.into(), Assignee::from(department.id.clone()));
		}
		p.approve_contract(id, &cid, 1, &approval).await?;
		let run = Run::start(&o, &cid, true).await?;
		run.finish_with_vote().await?;
		let graph = p.get_contract_graph(id, &run.root).await?;
		assert_eq!(worker_for(&graph, first), &Party::Agent(o.agents[0].id.clone()));
		if worker_for(&graph, first) == worker_for(&graph, second) {
			shared.push((first, second));
		}
	}
	assert!(shared.is_empty(), "one worker finished both roles in {shared:?}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_department_must_supply_two_different_reviewers_even_after_repair() -> Outcome {
	let (guild, o) = with_agents(2, 4).await?;
	let id = &o.workspace.id;
	let cid = department_reviews(&o, 2).await?;
	let worker = |replica: usize, agent: usize| {
		client(&guild.replicas[replica].url, "dev-service-svc").as_agent(&o.agents[agent + 1].id)
	};
	for (first, second) in [(0, 1), (1, 0)] {
		let run = Run::start(&o, &cid, true).await?;
		let mut checks = run.proposed(&"a".repeat(40)).await?;
		for repaired in [false, true] {
			run.green(&checks).await?;
			let reviews = run.open([7, 8]).await?;
			let a = worker(0, first);
			let b = worker(1, second);
			let held = take(&a, &reviews[first]).await?;
			let refused =
				worker(1, first).claim_work_item(id, &reviews[second].id, &claim(None), &random()).await.unwrap_err();
			assert_eq!(refused.code(), Some(ErrorCode::NotIndependent));
			let other = take(&b, &reviews[second]).await?;
			let graph = o.person.get_contract_graph(id, &run.root).await?;
			for (index, item) in reviews.iter().enumerate() {
				let node = &graph.nodes[item.step.as_ref().unwrap().number as usize];
				assert_eq!(node.state, NodeState::Working);
				assert_eq!(node.who, Some(Party::Agent(o.agents[index + 1].id.clone())));
			}
			for (index, client, lease) in [(first, &a, &held), (second, &b, &other)] {
				client.submit_run(lease, &verdict(&reviews[index], repaired || index == 0), &random()).await?;
			}
			if !repaired {
				checks = run.build(9, &"b".repeat(40)).await?;
			}
		}
		run.open([11]).await?;
		follows(&o, &run.root).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_department_with_one_reviewer_leaves_the_other_role_waiting() -> Outcome {
	let (guild, o) = with_agents(2, 4).await?;
	let id = &o.workspace.id;
	let cid = department_reviews(&o, 1).await?;
	let run = Run::start(&o, &cid, true).await?;
	run.green(&run.proposed(&"a".repeat(40)).await?).await?;
	let [reader, breaker] = run.open([7, 8]).await?;
	let [a, b] = [0, 1].map(|n| client(&guild.replicas[n].url, "dev-service-svc").as_agent(&o.agents[1].id));
	let held = take(&a, &reader).await?;
	for finished in [false, true] {
		if finished {
			a.submit_run(&held, &verdict(&reader, true), &random()).await?;
		}
		let refused = b.claim_work_item(id, &breaker.id, &claim(None), &random()).await.unwrap_err();
		assert_eq!(refused.code(), Some(ErrorCode::NotIndependent));
		let graph = o.person.get_contract_graph(id, &run.root).await?;
		let waiting = &graph.nodes[8];
		assert_eq!(waiting.role.as_deref(), Some("breaker"));
		assert_eq!(waiting.who, None);
		assert_eq!(waiting.waits_for, Some(WaitReason::Capacity));
	}
	run.open([8]).await?;
	follows(&o, &run.root).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tighter_workspace_limit_still_applies() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let update = serde_json::from_value(json!({"limits":{"max_attempts":1}}))?;
	p.update_workspace(id, p.get_workspace(id).await?.revision, &update, &random()).await?;
	let run = Run::start(&o, &cid, false).await?;
	let challenge = run.plan().await?;
	retry(&o, &challenge, 1, false).await?;
	run.stop().await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_third_refusal_of_the_plan_stops_before_the_build() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let run = Run::start(&o, &cid, true).await?;
	for _ in 0..3 {
		let challenge = run.plan().await?;
		run.send(&challenge, submit(json!({"approved":false,"findings":"Try an empty list"}))).await?;
	}
	run.stop().await?;
	let all = children(&o, &run.root).await?;
	assert_eq!(all.iter().map(step).collect::<Vec<_>>(), [1, 2, 1, 2, 1, 2, 16]);
	why(&all[6], &format!("- Challenge the plan ({}) requested changes.", all[5].key));
	assert_eq!(all[6].goal.matches("Try an empty list").count(), 1);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn one_retry_then_a_pass_keeps_the_same_check_and_build() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let run = Run::start(&o, &cid, false).await?;
	let checks = run.proposed(&"a".repeat(40)).await?;
	retry(&o, &checks[1], 1, true).await?;
	run.reviewed(&checks).await?;
	let attempts = o.person.list_runs(&o.workspace.id, &checks[1].id, &PageQuery::default()).await?;
	assert_eq!(attempts.items.len(), 2);
	run.open([10, 19]).await?;
	assert!(!children(&o, &run.root).await?.iter().any(|item| step(item) == 9));
	follows(&o, &run.root).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn every_red_check_and_a_missing_proof_report_require_a_new_round() -> Outcome {
	let (guild, o, cid) = ready().await?;
	for (red, missing) in [(4, false), (5, false), (6, false), (5, true)] {
		let run = Run::start(&o, &cid, true).await?;
		let checks = run.proposed(&"a".repeat(40)).await?;
		for item in &checks {
			let mut answer = verdict(item, step(item) != red || missing);
			if missing && step(item) == 5 {
				answer.result.output.as_mut().unwrap()["values"].as_object_mut().unwrap().remove("report");
			}
			run.send(item, answer).await?;
		}
		let graph = o.person.get_contract_graph(&o.workspace.id, &run.root).await?;
		for node in &graph.nodes[4..=6] {
			let Some(Evidence::Check { passed, exit_code, .. }) = node.evidence else { panic!() };
			assert_eq!(passed, node.number != red);
			assert_eq!(exit_code, u32::from(!passed && !missing));
		}
		let fresh = run.build(9, &"b".repeat(40)).await?;
		run.reviewed(&fresh).await?;
		run.open([11]).await?;
		follows(&o, &run.root).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approver_can_read_the_change_and_request_a_repair() -> Outcome {
	let (guild, o) = with_agents(2, 4).await?;
	let (cid, mut approval) = create(&o).await?;
	approval.roles.insert("reader".into(), approval.roles["approver"].clone());
	o.person.approve_contract(&o.workspace.id, &cid, 1, &approval).await?;
	let run = Run::start(&o, &cid, true).await?;
	run.green(&run.proposed(&"a".repeat(40)).await?).await?;
	let [reader, breaker] = run.open([7, 8]).await?;
	run.green(&[breaker]).await?;
	run.open([7]).await?;
	run.send(&reader, verdict(&reader, false)).await?;
	let [repair] = run.open([9]).await?;
	let worker = o.worker(0);
	let brief = worker.claim_work_item(&o.workspace.id, &repair.id, &claim(None), &random()).await?;
	let goal = &brief.work_item.goal;
	assert!(goal.contains("Finding 7"), "{goal}");
	assert!(!goal.contains("Why you are asked"));
	assert!(goal.lines().find(|line| line.starts_with("- ")).unwrap().contains(&reader.key), "{goal}");
	let fixed = "b".repeat(40);
	worker.submit_run(&Held::from(&brief), &build_result(&fixed), &random()).await?;
	run.reviewed(&run.open([4, 5, 6]).await?).await?;
	choose(&o, &run.open([11]).await?[0], "Yes").await?;
	let merged = "c".repeat(40);
	run.done(&run.merge(&fixed, &merged).await?, &merged).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn reviewers_confirm_their_own_findings_on_the_new_commit_only() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let (old, new) = ("a".repeat(40), "b".repeat(40));
	for refused in [7, 8] {
		let run = Run::start(&o, &cid, true).await?;
		run.green(&run.proposed(&old).await?).await?;
		let first = run.open([7, 8]).await?;
		for item in &first {
			run.send(item, verdict(item, step(item) != refused)).await?;
		}
		let checks = run.build(9, &new).await?;
		run.green(&checks).await?;
		for (index, item) in run.open([7, 8]).await?.iter().enumerate() {
			let worker = o.worker(index + 1);
			let claim = worker.claim_work_item(id, &item.id, &claim(None), &random()).await?;
			let goal = &claim.work_item.goal;
			assert!(goal.contains(&old) && goal.contains(&new) && goal.contains("Confirm the difference"), "{goal}");
			assert!(goal.contains(&format!("Finding {}", step(item))));
			assert!(!goal.contains(&format!("Finding {}", 15 - step(item))));
			let held = Held::from(&claim);
			let head = p.get_contract_run(id, &run.root).await?.head;
			let wrong = verdict(&first[index], true);
			let Err(guild_client::Error::Refused(e)) = worker.submit_run(&held, &wrong, &random()).await else {
				panic!()
			};
			assert_eq!(e.problem.errors[0].field, "/result/output/values/commit");
			assert_eq!(p.get_contract_run(id, &run.root).await?.head, head);
			worker.submit_run(&held, &verdict(item, true), &random()).await?;
		}
		run.open([11]).await?;
		follows(&o, &run.root).await?;
	}
	guild.clean().await
}

async fn failed(o: &Office, item: &WorkItem) -> Outcome {
	let worker = o.worker(if step(item) == 8 { 2 } else { 1 });
	let failure = Failure { code: "unavailable".into(), message: "Tool missing".into() };
	let fail = Fail { failure, retryable: false, usage: None };
	let result = worker.fail_run(&take(&worker, item).await?, &fail, &random()).await?;
	assert_eq!(result.status, Status::Failed);
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_in_any_position_outweighs_a_red_sibling_in_either_order() -> Outcome {
	let (guild, o, cid) = ready().await?;
	for n in [4, 5, 6, 7, 8, 13, 14] {
		for failure_first in [true, false] {
			let run = Run::start(&o, &cid, true).await?;
			let commit = "a".repeat(40);
			let checks = run.proposed(&commit).await?;
			let mut group = match n {
				4..=6 => checks.to_vec(),
				7 | 8 => {
					run.green(&checks).await?;
					run.open([7, 8]).await?.to_vec()
				}
				_ => {
					run.reviewed(&checks).await?;
					choose(&o, &run.open([11]).await?[0], "Yes").await?;
					run.merge(&commit, &"b".repeat(40)).await?.to_vec()
				}
			};
			let pos = group.iter().position(|item| step(item) == n).unwrap();
			let failure = group.remove(pos);
			if group.len() == 2 {
				run.green(&[group.pop().unwrap()]).await?;
			}
			let red = group.remove(0);
			if failure_first {
				failed(&o, &failure).await?;
				run.open([step(&red)]).await?;
				run.send(&red, verdict(&red, false)).await?;
			} else {
				run.send(&red, verdict(&red, false)).await?;
				run.open([n]).await?;
				failed(&o, &failure).await?;
			}
			run.stop().await?;
			let items = children(&o, &run.root).await?;
			assert!(!items.iter().any(|item| step(item) == 9));
			let question = &items.last().unwrap().goal;
			let (opening, details) = question.split_once("What was found about it:").unwrap();
			let keys = if failure_first { [&failure.key, &red.key] } else { [&red.key, &failure.key] };
			for part in [opening, details] {
				let mut lines = part.lines().filter(|line| line.starts_with("- "));
				for key in keys {
					assert!(lines.next().unwrap().contains(key), "{part}");
				}
			}
		}
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merge_question_leads_with_the_failed_data_check_and_quotes_its_report_once() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let run = Run::with_options(&o, &cid, false, false, true).await?;
	run.reviewed(&run.proposed(&"a".repeat(40)).await?).await?;
	let [safe, data] = run.open([10, 19]).await?;
	run.green(&[safe]).await?;
	let mut result = verdict(&data, false);
	let values = &mut result.result.output.as_mut().unwrap()["values"];
	values["exit_code"] = json!(4);
	values["report"] = json!("Deletion possible.\nThe last entry could be lost.");
	run.send(&data, result).await?;
	let [question] = run.open([11]).await?;
	why(&question, &format!("- Rule out data deletion on this commit ({}) did not pass. Exit code 4.", data.key));
	let (_, details) = question.goal.split_once("What was found about it:\n").unwrap();
	assert!(details.starts_with(&format!("- Rule out data deletion on this commit ({}), by ", data.key)));
	assert!(details.contains("Report:\n> Deletion possible.\n> The last entry could be lost.\n- Run tests"));
	assert_eq!(question.goal.matches("Deletion possible.").count(), 1);
	choose(&o, &question, "No").await?;
	follows(&o, &run.root).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn safety_needs_a_decision_for_exactly_this_commit() -> Outcome {
	let (guild, o, cid) = ready().await?;
	for failure in [false, true] {
		for yes in [true, false] {
			let run = Run::start(&o, &cid, false).await?;
			let commit = "a".repeat(40);
			run.reviewed(&run.proposed(&commit).await?).await?;
			let [safe, data] = run.open([10, 19]).await?;
			run.green(&[data]).await?;
			if failure {
				failed(&o, &safe).await?;
			} else {
				run.send(&safe, verdict(&safe, false)).await?;
			}
			let [vote] = run.open([11]).await?;
			assert!(vote.goal.contains(&commit));
			let result = if failure { "could not run." } else { "did not pass. Exit code 1." };
			why(&vote, &format!("- Check the risks of merging this commit ({}) {result}", safe.key));
			choose(&o, &vote, if yes { "Yes" } else { "No" }).await?;
			if yes {
				let merged = "b".repeat(40);
				let trial = run.merge(&commit, &merged).await?;
				run.done(&trial, &merged).await?;
			} else {
				assert_eq!(
					o.person.get_contract_run(&o.workspace.id, &run.root).await?.state,
					ContractRunState::Stopped
				);
				run.open([]).await?;
				follows(&o, &run.root).await?;
			}
		}
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn each_negative_trial_repeats_the_entire_path_including_the_vote() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let run = Run::start(&o, &cid, true).await?;
	let mut previous = None;
	for round in 0..4 {
		let commit = format!("{:040x}", round * 2);
		let merged = format!("{:040x}", round * 2 + 1);
		let checks = if round == 0 { run.proposed(&commit).await? } else { run.build(9, &commit).await? };
		run.reviewed(&checks).await?;
		let [question] = run.open([11]).await?;
		assert!(question.goal.contains(&commit));
		assert_eq!(question.input.as_ref().unwrap()["commit"], commit);
		let (id, p) = (&o.workspace.id, &o.person);
		if let Some(earlier) = previous {
			let yes = AnswerAsk { answer: Answer::Question { text: "Yes".into(), note: None }, usage: None };
			let err = p.answer_ask(id, &earlier, &yes, &random()).await.unwrap_err();
			assert_eq!(err.code(), Some(ErrorCode::AlreadyAnswered));
			assert_eq!(run.open([11]).await?[0].id, question.id);
		}
		previous = Some(choose(&o, &question, "Yes").await?);
		let trial = run.merge(&commit, &merged).await?;
		match round {
			0 | 1 => {
				for item in trial {
					run.send(&item, verdict(&item, step(&item) != 13 + round)).await?;
				}
			}
			2 => {
				run.green(&trial).await?;
				let [tester] = run.open([15]).await?;
				run.send(&tester, verdict(&tester, false)).await?;
			}
			_ => run.done(&trial, &merged).await?,
		}
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_single_repair_budget_spans_both_stages() -> Outcome {
	let (guild, o, cid) = ready().await?;
	let run = Run::start(&o, &cid, false).await?;
	let checks = run.proposed(&"a".repeat(40)).await?;
	for item in checks {
		run.send(&item, verdict(&item, step(&item) != 4)).await?;
	}
	for i in 1..=3 {
		let commit = i.to_string().repeat(40);
		let checks = run.build(9, &commit).await?;
		run.reviewed(&checks).await?;
		run.green(&run.open([10, 19]).await?).await?;
		let [full, deployed] = run.merge(&commit, &(i + 3).to_string().repeat(40)).await?;
		run.send(&deployed, verdict(&deployed, false)).await?;
		run.green(&[full]).await?;
	}
	run.stop().await?;
	let items = children(&o, &run.root).await?;
	assert_eq!(items.iter().filter(|item| step(item) == 9).count(), 3);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_replans_and_four_failed_trials_use_the_last_order() -> Outcome {
	let (guild, o, cid) = ready().await?;
	for delegate in [false, true] {
		let run = Run::with_options(&o, &cid, true, false, delegate).await?;
		for choice in ["Plan again", "Plan again", "Build it"] {
			run.send(&run.plan().await?, submit(json!({"approved":true}))).await?;
			choose(&o, &run.open([17]).await?[0], choice).await?;
		}
		for i in 1..=4 {
			let commit = i.to_string().repeat(40);
			let checks = run.build(if i == 1 { 3 } else { 9 }, &commit).await?;
			run.reviewed(&checks).await?;
			let [safe, data] = run.open([10, 19]).await?;
			run.green(&[data]).await?;
			run.send(&safe, verdict(&safe, false)).await?;
			if delegate {
				run.green(&run.open([18]).await?).await?;
			} else {
				choose(&o, &run.open([11]).await?[0], "Yes").await?;
			}
			let trial = run.merge(&commit, &(i + 4).to_string().repeat(40)).await?;
			run.green(&trial).await?;
			let [tester] = run.open([15]).await?;
			run.send(&tester, verdict(&tester, false)).await?;
		}
		if delegate {
			run.open([]).await?;
			let stopped = o.person.get_contract_run(&o.workspace.id, &run.root).await?;
			assert_eq!(stopped.state, ContractRunState::Stopped);
			follows(&o, &run.root).await?;
		} else {
			run.stop().await?;
		}
		let ordered = if delegate { 62 } else { 63 };
		let (id, p) = (&o.workspace.id, &o.person);
		assert_eq!(p.get_contract_run(id, &run.root).await?.steps, StepCounts { ordered, open: 0, limit: 63 });
		let history =
			p.list_contract_history(id, &run.root, &PageQuery { limit: Some(200), ..Default::default() }).await?;
		let mut open = 0;
		let mut peak = 0;
		let mut answers = 0;
		for entry in history.items {
			match entry.kind {
				ChainKind::Event => {
					open -= 1;
					answers += 1;
				}
				ChainKind::Turn => {
					let frame = BASE64_STANDARD.decode(entry.body.unwrap()["orders"].as_str().unwrap())?;
					let orders = guild_contract_kit::wire::decode_orders(&frame).unwrap();
					open += orders
						.iter()
						.filter(|order| !matches!(order, guild_contract_kit::kit::Order::End { .. }))
						.count();
					peak = peak.max(open);
				}
				_ => {}
			}
		}
		assert_eq!((answers, peak, open), (ordered - 1, 3, 0));
	}
	guild.clean().await
}
