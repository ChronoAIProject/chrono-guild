#[path = "failure_policies.rs"]
mod failure_policies;
#[path = "independence.rs"]
mod independence;
#[path = "membership.rs"]
mod membership;

use super::*;
use guild_client::contract::{event::EventBody, operation::EventQuery};

fn part(o: &Office, parent: &WorkItem, assignee: Assignee) -> CreateWorkItem {
	CreateWorkItem { parent_id: Some(parent.id.clone()), assignee: Some(assignee), ..o.task(2) }
}

async fn offered(o: &Office, item: &WorkItem) -> Outcome<Vec<Party>> {
	let events = o.person.list_events(&o.workspace.id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
	events
		.items
		.into_iter()
		.rev()
		.find_map(|event| match event.body {
			EventBody::WorkItemOffered(offer) if offer.work_item.id == item.id => Some(offer.candidates),
			_ => None,
		})
		.ok_or_else(|| "No offer for this item".into())
}

async fn finish_part(o: &Office, parent: &WorkItem) -> Outcome<Held> {
	let item = o
		.person
		.create_work_item(&o.workspace.id, &part(o, parent, Assignee::Agent(o.agents[2].id.clone())), &random())
		.await?;
	let held = take(&o.worker(2), &item).await?;
	o.worker(2).submit_run(&held, &submit(json!({})), &random()).await?;
	Ok(held)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_part_counts_for_another_agent_of_the_same_owner() -> Outcome {
	let (guild, o) = setup(2).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["roles"][1]["apart"] = json!("owners");
	let (cid, mut a) = build(&guild, &o, spec).await?;
	let bob = p.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let carol = p.put_member(id, "carol", &PutMember::new("Carol", Role::Member)).await?;
	for i in 0..3 {
		register(&o, i, json!({})).await?;
	}
	let other = Party::Member(carol.id.clone());
	let group = team(&o, &[Party::Agent(o.agents[1].id.clone()), other.clone()], "open").await?;
	a.checks.insert("validate".into(), o.agents[0].id.clone());
	a.roles.insert("owner".into(), a.roles["writer"].clone());
	a.roles.insert("writer".into(), Assignee::Member(bob.id.clone()));
	a.roles.insert("reader".into(), Assignee::from(group.id));
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(1), &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	let writer = client(&guild.url, "dev-person-bob");
	let held = take(&writer, &first).await?;
	let outer = p.create_work_item(id, &part(&o, &first, Assignee::Member(bob.id)), &random()).await?;
	finish_part(&o, &outer).await?;
	writer.submit_run(&take(&writer, &outer).await?, &submit(json!({})), &random()).await?;
	// No run of this part, so Carol can still review.
	let unused = p.create_work_item(id, &part(&o, &first, Assignee::Member(carol.id)), &random()).await?;
	let cancel = Close { outcome: CloseAs::Canceled, reason: "No longer needed".into() };
	p.close_work_item(id, &unused.id, &cancel, &random()).await?;
	writer.submit_run(&held, &draft(), &random()).await?;
	let review = children(&o, &root.id).await?.remove(2);
	assert_eq!(offered(&o, &review).await?, [other]);
	let hidden = o.worker(1).get_work_item(id, review.id.as_str()).await.unwrap_err();
	assert_eq!(hidden.code(), Some(ErrorCode::NotFound));
	let err = o.worker(1).claim_work_item(id, &review.id, &claim(None), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	let task = part(&o, &review, Assignee::Agent(o.agents[1].id.clone()));
	let err = p.create_work_item(id, &task, &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	let reader = client(&guild.url, "dev-person-carol");
	let answer = submit(json!({"commit":"a".repeat(40),"approved":true}));
	reader.submit_run(&take(&reader, &review).await?, &answer, &random()).await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_did_a_part_cannot_decide() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["roles"][2]["never"] = json!(["writer"]);
	let (cid, mut a) = build(&guild, &o, spec).await?;
	let bob = p.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	for i in 0..2 {
		register(&o, i, json!({})).await?;
	}
	a.roles.insert("owner".into(), Assignee::Member(bob.id.clone()));
	a.roles.insert("reader".into(), Assignee::Agent(o.agents[1].id.clone()));
	a.checks.insert("validate".into(), o.agents[0].id.clone());
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(4), &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	let held = finish_part(&o, &first).await?;
	// A run from before assignments of parts were checked against the fixed decision maker.
	guild
		.edit("runs", &format!("{id}/{}", held.run_id), |doc| {
			doc["run"]["holder"] = json!(Party::Member(bob.id));
		})
		.await?;
	write(&o, &first).await?;
	ended(&o, &root.id, "order_refused", "owner").await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_drafts_part_counts_when_reviewing_a_revision() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = revisions();
	spec["roles"][1]["never"] = json!([]);
	spec["roles"][0]["never"] = json!(["reader"]);
	let cid = approve(&guild, &o, spec).await?;
	register(&o, 2, json!({})).await?;
	let group = team(&o, &[Party::Agent(o.agents[1].id.clone()), Party::Agent(o.agents[2].id.clone())], "open").await?;
	let mut a = approval(&o, &cid).await?;
	a.roles.insert("reader".into(), Assignee::from(group.id));
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(5), &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	finish_part(&o, &first).await?;
	write(&o, &first).await?;
	choose(&o, &children(&o, &root.id).await?[1], "Publish").await?;
	let second = children(&o, &root.id).await?.remove(2);
	let revised = submit(json!({"note":"New","revision":"b".repeat(40),"branch":"final"}));
	p.submit_run(&take(p, &second).await?, &revised, &random()).await?;
	let review = children(&o, &root.id).await?.remove(4);
	let err = o.worker(2).claim_work_item(id, &review.id, &claim(None), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	take(&o.worker(1), &review).await?;
	guild.clean().await
}

async fn reviewing() -> Outcome<(Guild, Office, WorkItem)> {
	let (guild, o) = setup(1).await?;
	let mut spec = steps();
	// What the review checks is enough, even without a role exclusion.
	spec["roles"][1]["never"] = json!([]);
	let cid = approve(&guild, &o, spec).await?;
	let root = o.person.start_contract(&o.workspace.id, &cid, &start(1), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let review = children(&o, &root.id).await?.remove(2);
	Ok((guild, o, review))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_reviewer_cannot_give_a_part_to_the_writer() -> Outcome {
	let (guild, o, review) = reviewing().await?;
	let reader = o.worker(1);
	let held = take(&reader, &review).await?;
	let assign = part(&o, &review, Assignee::Member(o.workspace.escalation_contact.clone()));
	let result = reader.during(&held).create_work_item(&o.workspace.id, &assign, &random()).await;
	let Err(guild_client::Error::Refused(err)) = result else { panic!("The writer got the review") };
	assert_eq!(err.problem.code, ErrorCode::NotIndependent);
	assert_eq!(err.problem.errors[0].field, "/assignee/id");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn assignment_checks_the_review_two_levels_up() -> Outcome {
	let (guild, o, review) = reviewing().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let helper = Assignee::Agent(o.agents[2].id.clone());
	let outer = p.create_work_item(id, &part(&o, &review, helper.clone()), &random()).await?;
	let inner = p.create_work_item(id, &part(&o, &outer, helper), &random()).await?;
	let give = Assign { assignee: Some(Assignee::Member(o.workspace.escalation_contact.clone())), note: String::new() };
	let err = p.assign_work_item_at(id, &inner.id, inner.revision, &give, &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	take(&o.worker(2), &inner).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leader_must_choose_someone_else_for_a_part_of_the_review() -> Outcome {
	let (guild, o, review) = reviewing().await?;
	let id = &o.workspace.id;
	let writer = o.workspace.escalation_contact.clone();
	let helper = o.agents[2].id.clone();
	let group = team(&o, &[Party::Member(writer.clone()), Party::Agent(helper.clone())], "leader").await?;
	let item = o.person.create_work_item(id, &part(&o, &review, Assignee::from(group.id)), &random()).await?;
	let ask = routing(&o, &item).await?;
	let route = |assignee| AnswerAsk { answer: Answer::Routing { assignee, note: String::new() }, usage: None };
	let leader = o.worker(0);
	let err = leader.answer_ask(id, &ask.id, &route(Assignee::Member(writer)), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	leader.answer_ask(id, &ask.id, &route(Assignee::Agent(helper)), &random()).await?;
	take(&o.worker(2), &item).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_writer_cannot_claim_a_part_on_offer() -> Outcome {
	let (guild, o, review) = reviewing().await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let helper = Party::Agent(o.agents[2].id.clone());
	let group = team(&o, &[Party::Member(o.workspace.escalation_contact.clone()), helper.clone()], "open").await?;
	let outer = p.create_work_item(id, &part(&o, &review, Assignee::Agent(o.agents[1].id.clone())), &random()).await?;
	let inner = p.create_work_item(id, &part(&o, &outer, Assignee::from(group.id)), &random()).await?;
	let err = p.claim_work_item(id, &inner.id, &claim(None), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	let offer = offered(&o, &inner).await?;
	assert!(offer.contains(&helper));
	assert!(!offer.contains(&Party::Member(o.workspace.escalation_contact.clone())));
	// A claim against an earlier offer must pass the same check.
	guild
		.edit("work_items", &format!("{id}/{}", inner.id), |doc| {
			doc.as_object_mut().unwrap().remove("contract_offer");
			doc["candidates"] = json!([helper, Party::Member(o.workspace.escalation_contact.clone())]);
		})
		.await?;
	let err = p.claim_work_item(id, &inner.id, &claim(None), &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	take(&o.worker(2), &inner).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_multiline_branch_is_quoted_in_the_goal() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, steps()).await?;
	let root = p.start_contract(id, &cid, &start(4), &random()).await?;
	let held = take(p, &children(&o, &root.id).await?[0]).await?;
	let branch = "one\u{85}two\u{2028}three\u{2029}four";
	let mut result = draft();
	result.result.output.as_mut().unwrap()["values"]["branch"] = json!(branch);
	p.submit_run(&held, &result, &random()).await?;
	let decision = children(&o, &root.id).await?.remove(1);
	assert!(decision.goal.contains("\n\nBranch:\n> one\n> two\n> three\n> four"));
	assert!(decision.goal.find("\nCommit ").unwrap() < decision.goal.find("\n\nBranch:").unwrap());
	assert_eq!(decision.input.unwrap()["branch"], branch);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_branch_stays_in_the_workers_result() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["needs"][1]["name"] = json!("branch");
	let cid = approve(&guild, &o, spec).await?;
	let initial = "b".repeat(30 * 1024);
	let request = serde_json::from_value(json!({"needs":{"part":4, "branch":initial}}))?;
	for length in [9_000, 40 * 1024] {
		let root = p.start_contract(id, &cid, &request, &random()).await?;
		let held = take(p, &children(&o, &root.id).await?[0]).await?;
		let branch = "c".repeat(length);
		let mut result = draft();
		result.result.output.as_mut().unwrap()["values"]["branch"] = json!(branch);
		p.submit_run(&held, &result, &random()).await?;
		let items = children(&o, &root.id).await?;
		assert_eq!(items.len(), 2);
		assert_eq!(items[0].result, Some(result.result));
		let input = items[1].input.as_ref().unwrap();
		assert_eq!(input["needs"]["branch"], initial);
		if length == 9_000 {
			assert_eq!(input["branch"], branch);
		} else {
			assert!(input.get("branch").is_none());
		}
		assert_eq!(input["commit"], "a".repeat(40));
		let question = &items[1].goal;
		assert!(question.contains("Branch \"cccc"));
		assert_eq!(question.contains(&branch), length == 9_000);
		assert_eq!(question.contains(&format!("… (see {})", items[0].key)), length > 16_000);
		assert!(question.contains(&"a".repeat(40)));
		assert_eq!(question.chars().count(), 16_000);
		choose(&o, &items[1], "Publish").await?;
		follows(&o, &root.id).await?;
	}
	guild.clean().await
}

async fn closed(outcome: CloseAs, sentence: &str) -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["steps"][3].as_object_mut().unwrap().remove("release");
	let cid = approve(&guild, &o, spec).await?;
	let root = p.start_contract(id, &cid, &start(6), &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	p.close_work_item(id, &first.id, &Close { outcome, reason: "Withdrawn".into() }, &random()).await?;
	let decision = children(&o, &root.id).await?.remove(1);
	assert!(decision.goal.contains(&format!("\n{sentence}\n\nWhat was found about it:")), "{}", decision.goal);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_decision_says_the_order_was_rejected() -> Outcome {
	closed(CloseAs::Rejected, "Draft was rejected.").await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_decision_says_the_order_was_canceled() -> Outcome {
	closed(CloseAs::Canceled, "Draft was canceled.").await
}

enum Reviewers {
	SameRole,
	ApartByOwner,
	FixedFirst,
}

async fn parallel_reviews(routing: &str, reviewers: Reviewers) -> Outcome<(Guild, Office, WorkItem, WorkItem)> {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut spec = steps();
	spec["commands"] = json!([]);
	let mode = if matches!(reviewers, Reviewers::SameRole) {
		spec["steps"][1] = spec["steps"][0].clone();
		spec["steps"][1]["number"] = json!(2);
		spec["steps"][1]["name"] = json!("Repair");
		spec["states"][0]["steps"] = json!([1, 2]);
		spec["states"][1]["steps"] = json!([3]);
		10
	} else {
		spec["roles"][1]["never"] = json!([]);
		if matches!(reviewers, Reviewers::ApartByOwner) {
			spec["roles"][1]["apart"] = json!("owners");
		}
		spec["roles"].as_array_mut().unwrap().push(json!({"name":"second","about":"Second opinion"}));
		spec["steps"][1] = json!({"number":2,"kind":"review","name":"Second opinion","role":"second"});
		11
	};
	let (cid, mut a) = build(&guild, &o, spec).await?;
	for i in 0..3 {
		register(&o, i, json!({})).await?;
	}
	let d = team(&o, &[Party::Agent(o.agents[1].id.clone()), Party::Agent(o.agents[2].id.clone())], routing).await?;
	if mode == 11 {
		a.roles.insert("second".into(), Assignee::from(d.id.clone()));
	}
	let first = match reviewers {
		Reviewers::FixedFirst => Assignee::Agent(o.agents[1].id.clone()),
		_ => Assignee::from(d.id),
	};
	a.roles.insert("reader".into(), first);
	a.roles.insert("owner".into(), a.roles["writer"].clone());
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(mode), &random()).await?;
	write(&o, &children(&o, &root.id).await?[0]).await?;
	let mut items = children(&o, &root.id).await?;
	Ok((guild, o, items.remove(1), items.remove(1)))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_part_changes_the_other_review_offer_until_canceled() -> Outcome {
	let (guild, o, ref first, ref second) = parallel_reviews("open", Reviewers::SameRole).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let helper = Party::Agent(o.agents[2].id.clone());
	take(&o.worker(1), first).await?;
	assert!(offered(&o, second).await?.contains(&helper));
	let task = part(&o, first, Assignee::Agent(o.agents[2].id.clone()));
	let open = p.create_work_item(id, &task, &random()).await?;
	// Withdrawing a candidate need not send another offer to those who remain.
	let query = WorkItemQuery { claimable: Some(true), ..Default::default() };
	let offers = o.worker(2).list_work_items(id, &query).await?.items;
	assert!(!offers.iter().any(|item| item.id == second.id));
	let close = Close { outcome: CloseAs::Canceled, reason: "No longer needed".into() };
	p.close_work_item(id, &open.id, &close, &random()).await?;
	assert!(offered(&o, second).await?.contains(&helper));
	take(&o.worker(2), second).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_later_work_step_and_its_parts_observe_the_earlier_role() -> Outcome {
	let (guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = approve(&guild, &o, two_workers()).await?;
	register(&o, 2, json!({})).await?;
	let helper = Party::Agent(o.agents[2].id.clone());
	let d = team(&o, &[helper.clone(), Party::Agent(o.agents[1].id.clone())], "open").await?;
	let mut a = approval(&o, &cid).await?;
	a.roles.insert("reader".into(), Assignee::from(d.id));
	p.approve_contract(id, &cid, 1, &a).await?;
	let root = p.start_contract(id, &cid, &start(9), &random()).await?;
	let first = children(&o, &root.id).await?.remove(0);
	finish_part(&o, &first).await?;
	write(&o, &first).await?;
	let edit = children(&o, &root.id).await?.remove(1);
	assert!(!offered(&o, &edit).await?.contains(&helper));
	let task = part(&o, &edit, Assignee::Agent(o.agents[2].id.clone()));
	let err = p.create_work_item(id, &task, &random()).await.unwrap_err();
	assert_eq!(err.code(), Some(ErrorCode::NotIndependent));
	let editor = o.worker(1);
	editor.submit_run(&take(&editor, &edit).await?, &submit(json!({})), &random()).await?;
	follows(&o, &root.id).await?;
	guild.clean().await
}
