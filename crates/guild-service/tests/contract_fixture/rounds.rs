use super::*;

async fn cancel_submission(o: &Office, worker: &Client, step: &WorkItem, mut result: Submit) -> Outcome {
	let (id, p) = (&o.workspace.id, &o.person);
	result.usage = Some(Usage { spend_micros: 120, ..Default::default() });
	result.result.summary = "Undelivered summary".into();
	let pending = worker.submit_run(&take(worker, step).await?, &result, &random()).await?;
	let Some(WaitFor::Decision { ask_id }) = pending.waiting_for else { panic!("expected a spend decision") };
	let answer = Answer::Decision { choice: Choice::Cancel, assignee: None, note: String::new() };
	p.answer_ask(id, &ask_id, &AnswerAsk { answer, usage: None }, &random()).await?;
	let canceled = p.get_work_item(id, step.id.as_str()).await?;
	assert_eq!(canceled.status, Status::Canceled);
	assert_eq!(canceled.result, Some(result.result));
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canceled_submission_never_enters_the_question_or_survives_erasure() -> Outcome {
	let (guild, o) = with_budget().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["steps"][3].as_object_mut().unwrap().remove("release");
	let cid = approve(&guild, &o, spec).await?;
	let bob = another_writer(&guild, &o, &cid).await?;
	let root = p.start_contract(id, &cid, &start(6), &random()).await?;
	let work = children(&o, &root.id).await?.remove(0);
	let mut result = draft();
	result.result.output.as_mut().unwrap()["values"]["link"] = json!("https://example.org/undelivered");
	cancel_submission(&o, &bob, &work, result).await?;
	let vote = children(&o, &root.id).await?.remove(1);
	assert!(vote.goal.contains("Draft was canceled."));
	for text in ["Bob", "Undelivered summary", "Short note", "draft/one", "undelivered", &"a".repeat(40)] {
		assert!(!vote.goal.contains(text));
	}
	choose(&o, &vote, "Stop").await?;
	follows(&o, &root.id).await?;
	erase_bob(&guild, &o).await?;
	for kind in ["work_items", "asks"] {
		let stored = serde_json::to_string(&guild.all(kind).await?)?;
		assert!(!stored.contains("Undelivered summary") && !stored.contains("undelivered"), "{kind}");
	}
	assert_eq!(p.get_work_item(id, vote.id.as_str()).await?.goal, vote.goal);
	guild.clean().await
}

async fn planned(o: &Office, cid: &ContractId, vote: bool, goal: &str) -> Outcome<WorkItemId> {
	let input = serde_json::from_value(json!({"needs":{"goal":goal,"ask_before_merge":vote}}))?;
	let p = &o.person;
	let root = p.start_contract(&o.workspace.id, cid, &input, &random()).await?;
	let plan = children(o, &root.id).await?.remove(0);
	p.submit_run(&take(p, &plan).await?, &submit(json!({})), &random()).await?;
	Ok(root.id)
}

fn checked(command: &str, commit: &str, exit: u32) -> Submit {
	let mut result = report();
	let values = &mut result.result.output.as_mut().unwrap()["values"];
	values["command"] = json!(command);
	values["commit"] = json!(commit);
	values["exit_code"] = json!(exit);
	result
}

async fn latest(o: &Office, root: &WorkItemId) -> Outcome<WorkItem> {
	Ok(children(o, root).await?.pop().unwrap())
}

async fn inspected(
	o: &Office,
	root: &WorkItemId,
	mut values: Value,
	commit: &str,
	approved: bool,
	cancel: bool,
) -> Outcome<WorkItem> {
	let work = latest(o, root).await?;
	values["commit"] = json!(commit);
	values["link"] = json!("https://example.org/change");
	let p = &o.person;
	p.submit_run(&take(p, &work).await?, &submit(values), &random()).await?;
	let items = children(o, root).await?;
	for (n, item) in items.iter().rev().take(3).rev().enumerate() {
		let worker = o.worker(n);
		let result = if n == 0 {
			checked("test", commit, 0)
		} else {
			submit(json!({"approved":approved || n == 2, "commit":commit,
				"findings":if cancel && n == 2 { "Undelivered review" } else { "Read it" }}))
		};
		if cancel && n == 2 {
			cancel_submission(o, &worker, item, result).await?;
		} else {
			worker.submit_run(&take(&worker, item).await?, &result, &random()).await?;
		}
	}
	Ok(work)
}

#[tokio::test(flavor = "multi_thread")]
async fn why_a_merge_question_follows_passing_reviews_without_a_vote_input() -> Outcome {
	let (guild, o, original, mut version) = engineering().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	version.outline.needs.retain(|n| n.name != "ask_before_merge");
	let (cid, request) = build_module(
		&guild,
		&o,
		json!(version.outline),
		&version.source.unwrap().rust,
		include_bytes!("../../../../contracts/built-in/chrono-harness-engineering/contract.wasm"),
	)
	.await?;
	let bindings = ApproveContract { hash: request.hash, ..approval(&o, &original).await? };
	p.approve_contract(id, &cid, 1, &bindings).await?;
	let input = serde_json::from_value(json!({"needs":{"goal":"Test the change"}}))?;
	let root = p.start_contract(id, &cid, &input, &random()).await?;
	let plan = latest(&o, &root.id).await?;
	p.submit_run(&take(p, &plan).await?, &submit(json!({})), &random()).await?;
	inspected(&o, &root.id, json!({}), &"a".repeat(40), true, false).await?;
	let question = latest(&o, &root.id).await?;
	why(&question, "Every check and review of this result passed. This workflow asks a person here.");
	choose(&o, &question, "Yes").await?;
	assert_eq!(latest(&o, &root.id).await?.step.unwrap().step, Some(8));
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canceled_safety_check_supplies_no_exit_code_or_text_to_either_reader() -> Outcome {
	let (guild, o) = with_budget().await?;
	let (cid, _) = approve_engineering(&o).await?;
	let root = planned(&o, &cid, false, "Test it").await?;
	let commit = "a".repeat(40);
	inspected(&o, &root, json!({}), &commit, true, false).await?;
	let safe = latest(&o, &root).await?;
	cancel_submission(&o, &o.worker(0), &safe, checked("safe", &commit, 0)).await?;
	let vote = latest(&o, &root).await?;
	// Canceling the check still counts its spend. Allow the merger to claim.
	let (id, p) = (&o.workspace.id, &o.person);
	let ceilings = Limits { max_spend_micros_per_period: Some(200), ..Default::default() };
	let limits = WorkspaceLimits { ceilings, period_seconds: None };
	let change = guild_client::contract::org::UpdateWorkspace { limits: Some(limits.into()), ..Default::default() };
	p.update_workspace(id, p.get_workspace(id).await?.revision, &change, &random()).await?;
	choose(&o, &vote, "Yes").await?;
	let merge = latest(&o, &root).await?;
	for item in [&vote, &merge] {
		assert!(!item.goal.contains("Undelivered summary"));
		let line = item.goal.lines().find(|l| l.contains(&safe.key)).unwrap();
		assert!(!line.contains("Exit code") && line.contains("canceled"));
	}
	let briefing = p.claim_work_item(id, &merge.id, &claim(None), &random()).await?;
	assert!(!serde_json::to_string(&briefing)?.contains("Undelivered summary"));
	follows(&o, &root).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canceled_review_supplies_no_findings_to_the_final_question() -> Outcome {
	let (guild, o) = with_budget().await?;
	let (cid, _) = approve_engineering(&o).await?;
	let root = planned(&o, &cid, true, "Test it").await?;
	for i in 0..4 {
		inspected(&o, &root, json!({}), &i.to_string().repeat(40), i == 3, i == 3).await?;
	}
	let vote = latest(&o, &root).await?;
	assert!(!vote.goal.contains("Undelivered"));
	assert!(vote.goal.contains("canceled"));
	choose(&o, &vote, "Nobody").await?;
	follows(&o, &root).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn keep_the_verdicts_and_the_commit_in_a_long_question() -> Outcome {
	let (guild, o, cid, _) = engineering().await?;
	let root = planned(&o, &cid, false, &"z".repeat(30_000)).await?;
	let commit = "b".repeat(40);
	let mut values = json!({"branch":"x".repeat(7500)});
	for i in 0..500 {
		values[format!("extra_{i}")] = json!("hidden".repeat(7));
	}
	let build = inspected(&o, &root, values, &commit, true, false).await?;
	let safe = latest(&o, &root).await?;
	let mut result = checked("safe", &commit, 9);
	result.result.summary = "Needs a person. ".repeat(950);
	let worker = o.worker(0);
	worker.submit_run(&take(&worker, &safe).await?, &result, &random()).await?;
	let vote = latest(&o, &root).await?;
	assert_eq!(vote.goal.chars().count(), 16_000);
	assert!(vote.goal.starts_with(&format!(
		"{}\n\nWhy you are asked:\n- Check whether a person must approve ({}) did not pass. Exit code 9.\n\nYour role:",
		vote.title, safe.key
	)));
	assert!(vote.goal.contains(&commit));
	assert!(vote.goal.contains(&format!("500 more values are in {}.", build.key)));
	assert!(!vote.goal.contains("hidden"));
	assert!(vote.goal.contains("https://example.org/change"));
	assert!(vote.goal.contains(&format!("… (see {})", safe.key)));
	choose(&o, &vote, "Yes").await?;
	let merge = latest(&o, &root).await?;
	for item in [&vote, &merge] {
		let goal = &item.goal;
		assert!(goal.chars().count() <= 16_000);
		assert!(goal.find(&commit).unwrap() < goal.find("Branch").unwrap());
		assert_eq!(goal.matches(": approved.").count(), 2);
		assert!(goal.contains("Run tests") && goal.contains("passed. Exit code 0."));
		let line = goal.lines().find(|l| l.contains(&format!("({}), by ", safe.key))).unwrap();
		assert!(line.contains("worker 0") && line.contains("did not pass. Exit code 9."));
	}
	assert!(merge.goal.contains("Decided in this run:"));
	follows(&o, &root).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn extra_names_objects_and_lists_are_counted_without_displacing_the_result() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(4), &random()).await?;
	let step = latest(&o, &root.id).await?;
	let mut result = draft();
	let values = &mut result.result.output.as_mut().unwrap()["values"];
	values["extra".repeat(8000)] = json!("hidden");
	values["object"] = json!({"k":"hidden"});
	values["list"] = json!(["hidden"]);
	p.submit_run(&take(p, &step).await?, &result, &random()).await?;
	let vote = latest(&o, &root.id).await?;
	assert!(vote.goal.contains(&format!("3 more values are in {}.", step.key)));
	assert!(!vote.goal.contains("extra") && !vote.goal.contains("hidden"));
	assert!(vote.goal.contains("Short note") && vote.goal.contains(&"a".repeat(40)));
	choose(&o, &vote, "Publish").await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}

async fn across_merge(repairs: usize) -> Outcome {
	let (guild, o, cid, _) = engineering().await?;
	let root = planned(&o, &cid, true, "Test it").await?;
	for i in 0..=repairs {
		inspected(&o, &root, json!({}), &i.to_string().repeat(40), i == repairs, false).await?;
	}
	let mut items = children(&o, &root).await?;
	let vote = items.pop().unwrap();
	// After the plan, each repair uses the work, check and both reviews.
	// The merge takes just the approved work as its dependency.
	let (batches, rest) = items[1..].as_chunks::<4>();
	assert!(rest.is_empty());
	let (approved, prior) = batches.split_last().unwrap();
	assert_eq!(prior.len(), repairs);
	let mut earlier = vec![];
	for [work, check, first, second] in prior {
		earlier.push(format!("{}, {}, {}, {}", work.key, check.key, first.key, second.key));
	}
	earlier.push(approved[0].key.clone());
	choose(&o, &vote, "Yes").await?;
	let merge = latest(&o, &root).await?;
	let commit = "e".repeat(40);
	o.person.submit_run(&take(&o.person, &merge).await?, &submit(json!({"commit":commit})), &random()).await?;
	let deployed = latest(&o, &root).await?;
	let worker = o.worker(0);
	worker.submit_run(&take(&worker, &deployed).await?, &checked("deployed", &commit, 1), &random()).await?;
	if repairs < 3 {
		earlier.push(format!("{}, {}", merge.key, deployed.key));
		inspected(&o, &root, json!({}), &"f".repeat(40), false, false).await?;
	}
	let stop = latest(&o, &root).await?;
	let lines: Vec<_> = stop.goal.lines().filter(|l| l.starts_with("Earlier round:")).collect();
	let expected: Vec<_> = earlier.iter().rev().map(|keys| format!("Earlier round: see {keys}.")).collect();
	assert_eq!(lines, expected);
	assert!(stop.goal.contains("All 3 repairs have been used"));
	choose(&o, &stop, "Nobody").await?;
	follows(&o, &root).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_deployment_keeps_the_rounds_before_the_merge() -> Outcome {
	across_merge(3).await
}

#[tokio::test(flavor = "multi_thread")]
async fn another_repair_keeps_the_rounds_before_the_merge() -> Outcome {
	across_merge(2).await
}

#[tokio::test(flavor = "multi_thread")]
async fn version_one_reviews_follow_the_reviewer_across_repairs() -> Outcome {
	let (guild, o, cid, _) = engineering().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let input = serde_json::from_value(json!({"needs":{"goal":"Update the note","ask_before_merge":true}}))?;
	let root = p.start_contract(id, &cid, &input, &random()).await?.id;
	let plan = latest(&o, &root).await?;
	let mut proposed = submit(json!({}));
	proposed.result.summary = "Keep the headings".into();
	p.submit_run(&take(p, &plan).await?, &proposed, &random()).await?;
	let first = "1".repeat(40);
	let second = "2".repeat(40);
	for (commit, reviewers) in [(&first, [1, 2]), (&second, [2, 1])] {
		let work = latest(&o, &root).await?;
		let built = submit(json!({"commit":commit,"link":"https://example.org/change"}));
		p.submit_run(&take(p, &work).await?, &built, &random()).await?;
		let items = children(&o, &root).await?;
		let [check, reviews @ ..] = &items[items.len() - 3..] else { panic!() };
		let worker = o.worker(0);
		let mut report = checked("test", commit, 0);
		let marker = if commit == &first { "First check" } else { "Second check" };
		report.result.output.as_mut().unwrap()["values"]["report"] = json!(marker);
		worker.submit_run(&take(&worker, check).await?, &report, &random()).await?;
		for (review, n) in reviews.iter().zip(reviewers) {
			let reviewer = o.worker(n);
			let briefing = reviewer.claim_work_item(id, &review.id, &claim(None), &random()).await?;
			let goal = &briefing.work_item.goal;
			assert!(goal.contains(marker));
			if commit == &second {
				assert!(!goal.contains("First check"));
				assert!(goal.contains(if n == 1 { "not approved." } else { ": approved." }));
				assert!(goal.contains(&first) && goal.contains(&second), "{goal}");
				assert!(goal.contains(&format!("Finding {n}")) && !goal.contains(&format!("Finding {}", 3 - n)));
				assert!(goal.contains("Keep the headings") && goal.contains("Confirm the difference"));
			}
			let result =
				submit(json!({"approved":n==2 || commit == &second,"commit":commit,"findings":format!("Finding {n}")}));
			reviewer.submit_run(&Held::from(&briefing), &result, &random()).await?;
		}
	}
	follows(&o, &root).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_one_history_recorded_before_reports_still_verifies() -> Outcome {
	let (guild, o, cid, _) = engineering().await?;
	let id = &o.workspace.id;
	let root = planned(&o, &cid, true, "Update the note").await?;
	let work = latest(&o, &root).await?;
	let commit = "1".repeat(40);
	let built = submit(json!({"commit":commit,"link":"https://example.org/change"}));
	o.person.submit_run(&take(&o.person, &work).await?, &built, &random()).await?;
	let check = children(&o, &root).await?.remove(2);
	let worker = o.worker(0);
	worker.submit_run(&take(&worker, &check).await?, &checked("test", &commit, 0), &random()).await?;

	// Restore the original entries and their approval together. The test workspace has fresh member ids.
	let entries: Vec<ChainEntry> = serde_json::from_str(include_str!("version-one.json"))?;
	for entry in &entries {
		let key = format!("{id}/{root}/{:020}", entry.number);
		guild.edit("contract_history", &key, |doc| doc["entry"] = json!(entry)).await?;
	}
	// A workspace keeps the build that it stored, also after an upgrade brings a newer one of the same source.
	let started = entries[0].body.as_ref().unwrap();
	guild
		.edit("contract_versions", &format!("{id}/{cid}/0000000001"), |doc| {
			for field in ["logic_sha256", "module_sha256"] {
				doc["version"]["build"][field] = started[field].clone();
			}
		})
		.await?;
	let last = entries.last().unwrap();
	guild
		.edit("contract_runs", &format!("{id}/{root}"), |doc| {
			doc["approval"] = started["approval"].clone();
			doc["run"]["head"]["hash"] = json!(last.hash);
		})
		.await?;
	follows(&o, &root).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn version_one_holders_can_open_only_the_results_in_their_briefing() -> Outcome {
	let guild = Guild::with(2, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let o = Office::open_as(callers, Delivery::Stream, 5, 2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let (cid, _) = approve_engineering(&o).await?;
	let mut a = approval(&o, &cid).await?;
	for (role, n) in [("builder", 3), ("merger", 4)] {
		register(&o, n, json!({})).await?;
		a.roles.insert(role.into(), Assignee::Agent(o.agents[n].id.clone()));
	}
	p.approve_contract(id, &cid, 1, &a).await?;
	let input = serde_json::from_value(json!({"needs":{"goal":"Change the note","ask_before_merge":true}}))?;
	let root = p.start_contract(id, &cid, &input, &random()).await?.id;
	let plan = latest(&o, &root).await?;
	let mut proposed = submit(json!({}));
	proposed.result.summary = "Plan the change. ".repeat(1050);
	p.submit_run(&take(p, &plan).await?, &proposed, &random()).await?;
	let hidden = Some(ErrorCode::NotFound);
	let check_sources = async |worker: &Client, goal: &str, work: &WorkItem| -> Outcome {
		assert!(goal.chars().count() <= 16_000);
		for source in [&plan, work] {
			assert!(goal.contains(&source.key), "missing key {}", source.key);
			let read = worker.get_work_item(id, &source.key).await?;
			assert_eq!(read.result, p.get_work_item(id, &source.key).await?.result);
			assert!(read.result.unwrap().summary.len() >= 17_000);
		}
		Ok(())
	};
	let builder = o.worker(3);
	let mut prior: Option<(WorkItem, String)> = None;
	for round in 1..=2 {
		let work = latest(&o, &root).await?;
		let briefing = builder.claim_work_item(id, &work.id, &claim(None), &random()).await?;
		if let Some((last, _)) = &prior {
			check_sources(&builder, &briefing.work_item.goal, last).await?;
		}
		let commit = round.to_string().repeat(40);
		let mut built = submit(json!({"commit":commit,"link":"https://example.org/change"}));
		built.result.summary = format!("Round {round}. ").repeat(2000);
		builder.submit_run(&Held::from(&briefing), &built, &random()).await?;
		assert_eq!(builder.get_work_item(id, &plan.key).await.unwrap_err().code(), hidden);
		let items = children(&o, &root).await?;
		let [check, reviews @ ..] = &items[items.len() - 3..] else { panic!() };
		let worker = o.worker(0);
		let held = take(&worker, check).await?;
		assert_eq!(worker.get_work_item(id, &plan.key).await.unwrap_err().code(), hidden);
		for (review, n) in reviews.iter().zip(1..=2) {
			let reader = o.worker(n);
			let request = random();
			let briefing = reader.claim_work_item(id, &review.id, &claim(None), &request).await?;
			check_sources(&reader, &briefing.work_item.goal, &work).await?;
			if n == 1 {
				assert!(!briefing.work_item.goal.contains(&check.key));
				worker.submit_run(&held, &checked("test", &commit, 0), &random()).await?;
				let replay = reader.claim_work_item(id, &review.id, &claim(None), &request).await?;
				assert_eq!(replay.work_item.goal, briefing.work_item.goal);
				assert_eq!(reader.get_work_item(id, &check.key).await.unwrap_err().code(), hidden);
			} else {
				assert!(briefing.work_item.goal.contains(&check.key));
				assert_eq!(
					reader.get_work_item(id, &check.key).await?.result,
					p.get_work_item(id, &check.key).await?.result
				);
			}
			if let Some((_, old_check)) = &prior {
				assert_eq!(reader.get_work_item(id, old_check).await.unwrap_err().code(), hidden);
			}
			assert_eq!(o.worker(3 - n).get_work_item(id, &plan.key).await.unwrap_err().code(), hidden);
			assert_eq!(reader.list_artifacts(id, &plan.id, &PageQuery::default()).await.unwrap_err().code(), hidden);
			assert_eq!(reader.list_comments(id, &plan.id, &CommentQuery::default()).await.unwrap_err().code(), hidden);
			assert_eq!(reader.list_guidance(id, &plan.id, &Default::default()).await.unwrap_err().code(), hidden);
			assert_eq!(
				reader.list_contract_history(id, &root, &PageQuery::default()).await.unwrap_err().code(),
				hidden
			);
			let listed = reader.list_work_items(id, &WorkItemQuery::default()).await?.items;
			assert!(!listed.iter().any(|item| item.id == plan.id));
			let result = submit(json!({"approved":round == 2,"commit":commit,"findings":"Read it"}));
			reader.submit_run(&Held::from(&briefing), &result, &random()).await?;
			assert_eq!(reader.get_work_item(id, &plan.key).await.unwrap_err().code(), hidden);
		}
		prior = Some((work, check.key.clone()));
	}
	choose(&o, &latest(&o, &root).await?, "Yes").await?;
	let merge = latest(&o, &root).await?;
	let merger = o.worker(4);
	let briefing = merger.claim_work_item(id, &merge.id, &claim(None), &random()).await?;
	let (work, check) = prior.unwrap();
	check_sources(&merger, &briefing.work_item.goal, &work).await?;
	assert!(briefing.work_item.goal.contains(&check));
	assert!(merger.get_work_item(id, &check).await?.result.is_some());
	guild.edit("contract_runs", &format!("{id}/{root}"), |doc| doc["erased"] = true.into()).await?;
	assert_eq!(merger.get_work_item(id, &plan.key).await.unwrap_err().code(), hidden);
	guild.clean().await
}
