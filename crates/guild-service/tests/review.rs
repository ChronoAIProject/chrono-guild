//! Who checks a result, and who may not.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::*,
		error::ErrorCode,
		lifecycle::Status,
		org::{PutMember, Role},
		runtime::{AgentAccess, Delivery, NewAgentOwner, PutAgent},
		usage::{WorkStatsBy, WorkStatsQuery},
		work::*,
	},
};
use mongodb::bson::{Document, doc};
use serde_json::{json, to_value};
use support::*;

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 9).await
}

async fn with_revisions(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let ceilings = Limits { max_revisions: Some(10), ..Default::default() };
	let limits = WorkspaceLimits { ceilings, period_seconds: None };
	Office::limited(callers, Delivery::Stream, agents, 9, limits).await
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn agent(office: &Office, n: usize) -> Party {
	Party::Agent(office.agents[n].id.clone())
}

fn to(party: &Party) -> Assign {
	let assignee = match party.clone() {
		Party::Agent(id) => Assignee::Agent(id),
		Party::Member(id) => Assignee::Member(id),
	};
	Assign { assignee: Some(assignee), note: String::new() }
}

fn by(reviewer: &Party) -> ReviewPolicy {
	ReviewPolicy::Reviewer { reviewer: reviewer.clone() }
}

async fn create(office: &Office, caller: &Client, change: impl FnOnce(&mut CreateWorkItem)) -> Result<WorkItem, Error> {
	let mut task = office.task(0);
	change(&mut task);
	caller.create_work_item(&office.workspace.id, &task, &random()).await
}

async fn hold(office: &Office, agent: usize, item: &WorkItem) -> Outcome<(Briefing, Held)> {
	let run = office.worker(agent).claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?;
	let held = Held::from(&run);
	Ok((run, held))
}

async fn hand_in(office: &Office, agent: usize, held: &Held) -> Result<WorkItem, Error> {
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: Some("session 7".into()) };
	office.worker(agent).submit_run(held, &submit, &random()).await
}

async fn read(office: &Office, item: &WorkItem) -> Outcome<WorkItem> {
	Ok(office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?)
}

async fn check(office: &Office, item: &WorkItem, agent: usize) -> Outcome<WorkItem> {
	let task = CreateWorkItem { checks_id: Some(item.id.clone()), ..office.task(agent) };
	Ok(office.person.create_work_item(&office.workspace.id, &task, &random()).await?)
}

/// The one open ask about the work item.
async fn asked(office: &Office, item: &WorkItem) -> Outcome<Ask> {
	let query = AskQuery { work_item_id: Some(item.id.clone()), state: Some(AskState::Open), ..Default::default() };
	let mut open = office.person.list_asks(&office.workspace.id, &query).await?.items;
	if open.len() == 1 { Ok(open.remove(0)) } else { Err(format!("open asks: {open:?}").into()) }
}

fn verdict(verdict: Verdict, feedback: &str) -> AnswerAsk {
	AnswerAsk { answer: Answer::Review { verdict, feedback: feedback.into() }, usage: None }
}

fn review_of(ask: &Ask) -> Option<u32> {
	if let AskBody::Review { round, .. } = ask.body { Some(round) } else { None }
}

fn stopped_for(ask: &Ask) -> Option<StopReason> {
	if let AskBody::Decision { reason, .. } = ask.body { Some(reason) } else { None }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_and_its_parents_briefing_show_the_same_review() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let parent = office.assign(2).await?;
	let reviewer = agent(&office, 1);
	let child = create(&office, &office.person, |task| {
		task.parent_id = Some(parent.id.clone());
		task.review = by(&reviewer);
	})
	.await?;
	let note = &to_value(&child)?["notes"][0];
	assert_eq!(note["code"], "review_by_itself");
	let detail = note["detail"].as_str().unwrap();
	assert!(detail.contains(office.agents[1].id.as_str()) && detail.contains(&child.key));
	let before = to_value(read(&office, &child).await?)?;
	assert_eq!(before["reviews"], json!([]));
	assert!(before.get("notes").is_none());
	let (_, held) = hold(&office, 0, &child).await?;
	let submitted = hand_in(&office, 0, &held).await?;
	assert!(to_value(submitted)?.get("reviews").is_none());
	let ask = asked(&office, &child).await?;
	let reviews = json!([{"kind":"ask","ask_id":ask.id,"reviewer":reviewer,"since":ask.created_at,
		"run_id":held.run_id,"round":1,"open":true}]);
	assert_eq!(to_value(read(&office, &child).await?)?["reviews"], reviews);
	let (briefing, _) = hold(&office, 2, &parent).await?;
	assert_eq!(briefing.related[0].work_item_id, child.id);
	assert_eq!(to_value(&briefing.related[0])?["reviews"], reviews);
	assert!(to_value(briefing.work_item)?.get("reviews").is_none());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_read_of_the_item_reports_no_reviews() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let item = office.assign(0).await?;
	let created = to_value(&item)?;
	assert!(created.get("notes").is_none() && created.get("reviews").is_none());
	let listed = office.person.list_work_items(&office.workspace.id, &WorkItemQuery::default()).await?;
	assert!(to_value(&listed.items[0])?.get("reviews").is_none());
	assert_eq!(to_value(read(&office, &item).await?)?["reviews"], json!([]));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_separate_review_follows_the_check_to_completion() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let item = office.assign(0).await?;
	let review = check(&office, &item, 1).await?;
	let mut expected = json!({"kind":"work_item","work_item_id":review.id,"reviewer":review.assignee,
		"since":review.created_at,"status":review.status,"open":true});
	assert_eq!(to_value(read(&office, &item).await?.reviews)?, json!([expected]));

	let (_, held) = hold(&office, 1, &review).await?;
	let done = hand_in(&office, 1, &held).await?;
	assert_eq!(done.status, Status::Completed);
	expected["status"] = json!(done.status);
	expected["open"] = false.into();
	expected["ended_at"] = json!(done.closed_at.unwrap());
	assert_eq!(to_value(read(&office, &item).await?.reviews)?, json!([expected]));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_department_check_names_the_holder_then_the_submitting_agent_or_assignee() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let worker = agent(&office, 1);
	let member = Party::Member(person.get_me().await?.memberships[0].member_id.clone());
	let wanted = json!({"name": "Review", "leader": worker, "members": [member], "routing": "open"});
	let team = person.create_department(id, &serde_json::from_value(wanted)?, &random()).await?;
	for (who, caller, policy) in [
		(&worker, office.worker(1), None),
		(&member, person.clone(), None),
		(&worker, office.worker(1), Some(OnFailure::End)),
		(&member, person.clone(), Some(OnFailure::End)),
	] {
		let item = office.assign(0).await?;
		let check = create(&office, person, |task| {
			task.assignee = Some(team.id.clone().into());
			task.checks_id = Some(item.id.clone());
			task.on_failure = policy;
		})
		.await?;
		let entry = async || -> Outcome<ItemReview> { Ok(read(&office, &item).await?.reviews.unwrap().pop().unwrap()) };
		assert_eq!(entry().await?.reviewer, check.assignee);
		let run = caller.claim_work_item(id, &check.id, &claim(None), &random()).await?;
		let during = entry().await?;
		assert_eq!(during.reviewer, to(who).assignee);
		let again = async || {
			create(&office, person, |task| {
				task.assignee = to(who).assignee;
				task.blocked_by = vec![item.id.clone()];
			})
			.await
		};
		let notes = again().await?.notes;
		assert_eq!(notes.len(), 1);
		assert_eq!(notes[0].review.as_ref(), Some(&during));
		let result = Submission { summary: "Done".into(), output: None };
		let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
		let done = caller.submit_run(&Held::from(&run), &submit, &random()).await?;
		let after = entry().await?;
		assert_eq!(after.status, Some(Status::Completed));
		assert_eq!(after.reviewer, if who == &member { done.assignee } else { to(who).assignee });
		assert!(again().await?.notes.is_empty());
	}
	guild.clean().await
}

mod checking_work {
	use super::*;
	use guild_client::contract::{
		org::{Lifecycle, UpdateDepartment},
		runtime::{PutConnection, Scope},
	};

	async fn memory() -> Outcome<Guild> {
		Guild::with(1, vec![("GUILD_MONGODB_URL", String::new()), ("GUILD_VALKEY_URL", String::new())]).await
	}

	async fn before_checks(guild: &Guild, check: &WorkItem) -> Outcome {
		let items = guild.data().await?.collection::<Document>("work_items");
		let key = doc! { "_id": format!("{}/{}", check.workspace_id, check.id) };
		let old = doc! { "$set": { "i.v": 5_i64 }, "$unset": { "i.checks": "" } };
		assert_eq!(items.update_one(key, old).await?.modified_count, 1);
		Ok(())
	}

	async fn claim_check(guild: &Guild, old: bool) -> Outcome {
		let office = open(guild, 2).await?;
		let (id, person) = (&office.workspace.id, &office.person);
		let worker = agent(&office, 1);
		let wanted = json!({"name":"Review", "leader":worker, "routing":"open"});
		let team = person.create_department(id, &serde_json::from_value(wanted)?, &random()).await?;
		let item = create(&office, person, |task| {
			task.participants = vec![Participant::Agent(office.agents[1].id.clone())];
		})
		.await?;
		let (_, held) = hold(&office, 0, &item).await?;
		hand_in(&office, 0, &held).await?;
		let check = create(&office, person, |task| {
			task.assignee = Some(team.id.into());
			task.checks_id = Some(item.id.clone());
			task.blocked_by = vec![item.id.clone()];
		})
		.await?;
		if old {
			before_checks(guild, &check).await?;
		}
		let key = random();
		let claim_again = async || -> Outcome<_> {
			let run = office.worker(1).claim_work_item(id, &check.id, &claim(None), &key).await?;
			assert_eq!(run.work_item.status, Status::Working);
			assert_eq!(run.related[0].work_item_id, item.id);
			Ok(run.related[0].reviews.clone())
		};
		let first = claim_again().await?;
		let repeat = claim_again().await?;
		let after = read(&office, &item).await?.reviews.unwrap();
		assert_eq!(after.len(), 1);
		assert_eq!(after[0].work_item_id, Some(check.id));
		assert_eq!(after[0].status, Some(Status::Working));
		assert_eq!(after[0].reviewer, to(&worker).assignee);
		assert_eq!(first, repeat);
		assert_eq!(first, (!old).then_some(after));
		Ok(())
	}

	#[tokio::test(flavor = "multi_thread")]
	async fn claim_and_repeat_show_the_holder_in_memory() -> Outcome {
		claim_check(&memory().await?, false).await
	}

	#[tokio::test(flavor = "multi_thread")]
	async fn claim_and_repeat_show_the_holder() -> Outcome {
		let guild = Guild::start(2).await?;
		claim_check(&guild, false).await?;
		guild.clean().await
	}

	#[tokio::test(flavor = "multi_thread")]
	async fn claim_of_the_last_old_check_leaves_reviews_unknown() -> Outcome {
		let guild = Guild::start(1).await?;
		claim_check(&guild, true).await?;
		guild.clean().await
	}

	#[tokio::test(flavor = "multi_thread")]
	async fn first_child_sees_the_open_review_of_an_old_parent() -> Outcome {
		let guild = Guild::start(1).await?;
		let office = open(&guild, 2).await?;
		let item = office.assign(0).await?;
		let parent = check(&office, &item, 1).await?;
		before_checks(&guild, &parent).await?;
		let task = CreateWorkItem { parent_id: Some(parent.id.clone()), checks_id: Some(item.id), ..office.task(1) };
		let key = random();
		let create = async || office.person.create_work_item(&office.workspace.id, &task, &key).await;
		let first = create().await?.notes;
		assert_eq!(first, create().await?.notes);
		assert_eq!(first.len(), 1);
		assert_eq!(first[0].code, NoteCode::ReviewOpen);
		assert_eq!(first[0].review.as_ref().unwrap().work_item_id, Some(parent.id));
		guild.clean().await
	}

	#[tokio::test(flavor = "multi_thread")]
	async fn reassignment_after_changes_names_the_new_reviewer() -> Outcome {
		let guild = Guild::start(1).await?;
		let office = open(&guild, 4).await?;
		let (id, person) = (&office.workspace.id, &office.person);
		let item = office.assign(3).await?;
		let check = create(&office, person, |task| {
			task.checks_id = Some(item.id.clone());
			task.review = by(&agent(&office, 1));
		})
		.await?;
		let (_, held) = hold(&office, 0, &check).await?;
		hand_in(&office, 0, &held).await?;
		let ask = asked(&office, &check).await?;
		let change = verdict(Verdict::RequestChanges, "Check again");
		office.worker(1).answer_ask(id, &ask.id, &change, &random()).await?;
		let worker = agent(&office, 2);
		let next = to(&worker);
		person.assign_work_item(id, &check.id, &next, &random()).await?;
		let review = async || -> Outcome<_> { Ok(read(&office, &item).await?.reviews.unwrap().remove(0)) };
		let queued = review().await?;
		let task = CreateWorkItem { blocked_by: vec![item.id.clone()], ..office.task(2) };
		let note = person.create_work_item(id, &task, &random()).await?.notes.remove(0);
		assert_eq!(note.code, NoteCode::ReviewOpen);
		assert!(note.detail.contains(office.agents[2].id.as_str()));
		assert_eq!(note.review.as_ref(), Some(&queued));
		assert_eq!(queued.status, Some(Status::Queued));
		assert_eq!(queued.reviewer, next.assignee);
		let role = "Proofreader";
		let wanted = json!({"name":"Review", "leader":worker, "routing":"open",
			"roles":[{"name":role, "members":[worker]}]});
		let team = person.create_department(id, &serde_json::from_value(wanted)?, &random()).await?;
		let assignee = Some(Assignee::Department { id: team.id, role: Some(role.into()) });
		let next = Assign { assignee, note: String::new() };
		person.assign_work_item(id, &check.id, &next, &random()).await?;
		assert_eq!(review().await?.reviewer, next.assignee);
		guild.clean().await
	}

	async fn note_for_participant(guild: &Guild) -> Outcome {
		let office = open(guild, 5).await?;
		let item = office.assign(0).await?;
		let first = check(&office, &item, 1).await?;
		for n in 0..20 {
			let holder = 2 + n % 3;
			let task = CreateWorkItem {
				checks_id: Some(item.id.clone()),
				participants: vec![Participant::Agent(office.agents[1].id.clone())],
				..office.task(holder)
			};
			let active = office.person.create_work_item(&office.workspace.id, &task, &random()).await?;
			hold(&office, holder, &active).await?;
		}
		let made = check(&office, &item, 1).await?;
		assert_eq!(made.notes.len(), 1);
		assert_eq!(made.notes[0].code, NoteCode::ReviewOpen);
		assert_eq!(made.notes[0].review.as_ref().unwrap().work_item_id, Some(first.id));
		Ok(())
	}

	#[tokio::test(flavor = "multi_thread")]
	async fn other_holders_do_not_use_the_note_limit_in_memory() -> Outcome {
		note_for_participant(&memory().await?).await
	}

	#[tokio::test(flavor = "multi_thread")]
	async fn other_holders_do_not_use_the_note_limit() -> Outcome {
		let guild = Guild::start(1).await?;
		note_for_participant(&guild).await?;
		guild.clean().await
	}

	#[tokio::test(flavor = "multi_thread")]
	async fn reviews_and_the_work_tree_show_the_same_checks() -> Outcome {
		let guild = memory().await?;
		let office = open(&guild, 4).await?;
		let (id, person) = (&office.workspace.id, &office.person);
		person.put_member(id, "other", &PutMember::new("Other", Role::Member)).await?;
		let owner = client(&guild.url, "dev-person-other");
		let wanted = json!({"name":"Other", "delivery":{"type":"stream"}});
		let runtime = owner.create_runtime(&serde_json::from_value(wanted)?, &random()).await?.runtime.id;
		let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
		person.put_connection(id, &runtime, &scopes).await?;
		let wanted = json!({"name":"Worker", "owner":{"type":"person","id":"other"}, "access":"workspace"});
		let other = owner.put_agent(id, &runtime, "other", &serde_json::from_value(wanted)?).await?;
		let wanted = json!({"name":"Review", "leader":agent(&office, 1), "routing":"open"});
		let team = person.create_department(id, &serde_json::from_value(wanted)?, &random()).await?;
		let participants = vec![
			Participant::Agent(office.agents[1].id.clone()),
			Participant::Agent(office.agents[3].id.clone()),
			Participant::Agent(other.id.clone()),
		];
		let parent = CreateWorkItem { participants: participants.clone(), ..office.task(2) };
		let parent = person.create_work_item(id, &parent, &random()).await?;
		let item = create(&office, person, |task| {
			task.participants = participants;
			task.participants.push(Participant::Agent(office.agents[2].id.clone()));
		})
		.await?;
		for participants in [vec![], vec![Participant::Department(team.id.clone())]] {
			let task = CreateWorkItem {
				parent_id: Some(parent.id.clone()),
				checks_id: Some(item.id.clone()),
				participants,
				..office.task(3)
			};
			person.create_work_item(id, &task, &random()).await?;
		}
		hold(&office, 2, &parent).await?;
		for active in [true, false] {
			if !active {
				let archive = UpdateDepartment { state: Some(Lifecycle::Archived), ..Default::default() };
				person.update_department(id, &team.id, team.revision, &archive, &random()).await?;
			}
			for (caller, count) in [
				(person, 2),
				(&office.worker(1), usize::from(active)),
				(&office.worker(2), 2),
				(&office.worker(3), 2),
				(&office.runtime.as_runtime(&office.runtime_id), 2),
				(&owner.as_agent(&other.id), 0),
			] {
				let tree = caller.get_work_tree(id, &parent.key, &PageQuery::default()).await?;
				let checks = tree.items.into_iter().filter_map(|i| i.parent_id.map(|_| i.id)).collect::<Vec<_>>();
				assert_eq!(checks.len(), count);
				let reviews = caller.get_work_item(id, &item.key).await?.reviews.unwrap();
				assert_eq!(reviews.into_iter().filter_map(|r| r.work_item_id).collect::<Vec<_>>(), checks);
			}
		}
		Ok(())
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn the_new_check_does_not_replace_the_twentieth_earlier_one_in_the_note() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 3).await?;
	let parent = office.assign(2).await?;
	let item = create(&office, &office.person, |task| task.parent_id = Some(parent.id.clone())).await?;
	let task = CreateWorkItem { checks_id: Some(item.id.clone()), ..office.task(1) };
	let visible =
		CreateWorkItem { participants: vec![Participant::Agent(office.agents[2].id.clone())], ..task.clone() };
	let id = &office.workspace.id;
	let first = office.person.create_work_item(id, &visible, &random()).await?;
	few_at_a_time((0..19).map(|_| check(&office, &item, 1))).await?;
	let (_, held) = hold(&office, 2, &parent).await?;
	let worker = office.worker(2).during(&held);
	let new = CreateWorkItem { parent_id: Some(parent.id), ..task };
	let made = worker.create_work_item(id, &new, &random()).await?;
	assert_eq!(made.notes.len(), 1);
	assert_eq!(made.notes[0].review.as_ref().unwrap().work_item_id, Some(first.id));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn during_the_item_rebuild_only_asks_can_give_review_notes() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild, 3).await?;
	let parent = office.assign(2).await?;
	let child = create(&office, &office.person, |task| {
		task.parent_id = Some(parent.id.clone());
		task.review = by(&agent(&office, 1));
	})
	.await?;
	let (_, held) = hold(&office, 0, &child).await?;
	hand_in(&office, 0, &held).await?;
	let ask = asked(&office, &child).await?;
	let item = office.assign(0).await?;
	let indexed = office.assign(0).await?;
	check(&office, &indexed, 1).await?;
	let check = check(&office, &item, 1).await?;
	let id = &office.workspace.id;
	let task =
		CreateWorkItem { blocked_by: vec![child.id.clone(), item.id.clone(), indexed.id.clone()], ..office.task(1) };
	let notes = async || -> Outcome<_> { Ok(office.person.create_work_item(id, &task, &random()).await?.notes) };
	guild.replicas[0].kill().await;
	let items = guild.data().await?.collection::<Document>("work_items");
	let key = doc! { "_id": format!("{id}/{}", check.id) };
	let old = doc! { "$set": { "i.v": 5_i64 }, "$unset": { "i.checks": "" } };
	items.update_one(key.clone(), old).await?;
	let mut lock = items.client().start_session().await?;
	lock.start_transaction().await?;
	items.update_one(key, doc! { "$inc": { "held": 1 } }).session(&mut lock).await?;
	guild.add().await?;
	let (before, _) = hold(&office, 2, &parent).await?;
	let during = notes().await?;
	assert_eq!(during.len(), 1);
	assert_eq!(during[0].review.as_ref().unwrap().ask_id.as_ref(), Some(&ask.id));
	assert!(read(&office, &item).await?.reviews.is_none());
	assert!(read(&office, &child).await?.reviews.is_none());
	assert!(before.related[0].reviews.is_none());
	lock.abort_transaction().await?;
	guild.replicas[1].kill().await;
	guild.add().await?;
	let list = until("work item reviews are known", 30, async || Ok(read(&office, &item).await?.reviews)).await?;
	assert_eq!(list[0].work_item_id.as_ref(), Some(&check.id));
	assert_eq!(read(&office, &child).await?.reviews.unwrap()[0].ask_id, Some(ask.id));
	assert_eq!(notes().await?.len(), 3);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_checks_leaves_their_bodies_in_the_store() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let office = open(&guild, 2).await?;
	let item = office.assign(0).await?;
	let review = check(&office, &item, 1).await?;
	line.heard();
	assert_eq!(read(&office, &item).await?.reviews.unwrap()[0].work_item_id, Some(review.id));
	let read =
		line.heard().into_iter().find(|q| q.what == "find work_items" && q.command().to_string().contains("i.checks"));
	let command = read.ok_or("no read of checks")?.command();
	let fields = command.get_document("projection")?;
	assert!(!fields.contains_key("s") && !fields.contains_key("b"), "{fields}");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_of_checks_keeps_roles_sealed_and_stops_at_the_byte_limit() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 3).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let worker = agent(&office, 1);
	let role = "Proofreader";
	let wanted = json!({"name": "Review", "leader": worker, "routing": "open",
		"roles": [{"name": role, "members": [worker]}]});
	let team = person.create_department(id, &serde_json::from_value(wanted)?, &random()).await?;
	let parent = office.assign(2).await?;
	let child = async || create(&office, person, |task| task.parent_id = Some(parent.id.clone())).await;
	let earlier = child().await?;
	let item = child().await?;
	let task = CreateWorkItem {
		checks_id: Some(item.id.clone()),
		assignee: Some(Assignee::Department { id: team.id, role: Some(role.into()) }),
		acceptance_criteria: vec!["字".repeat(1000); 50],
		participants: vec![Participant::Agent(office.agents[2].id.clone())],
		..office.task(1)
	};
	let checks = few_at_a_time((0..16).map(|_| async { person.create_work_item(id, &task, &random()).await })).await?;
	let last = checks.iter().max_by_key(|c| &c.id).unwrap();
	let items = guild.data().await?.collection::<Document>("work_items");
	let stored = items.find_one(doc! { "_id": format!("{id}/{}", last.id) }).await?.unwrap();
	assert!(!stored.get_document("i")?.to_string().contains(role));
	let (briefing, _) = hold(&office, 2, &parent).await?;
	let related = |item: &WorkItem| briefing.related.iter().find(|r| r.work_item_id == item.id).unwrap();
	let list = related(&item).reviews.as_ref().unwrap();
	assert_eq!(list.last().unwrap().reviewer, task.assignee);
	assert_eq!(list.last().unwrap().work_item_id.as_ref(), Some(&last.id));
	assert!(list.len() < checks.len());
	assert!(related(&earlier).reviews.is_none());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_separate_review_and_an_ask_share_one_history_and_the_ask_takes_priority() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let item = create(&office, &office.person, |task| task.review = by(&agent(&office, 1))).await?;
	let before = check(&office, &item, 1).await?;
	let (_, held) = hold(&office, 0, &item).await?;
	hand_in(&office, 0, &held).await?;
	let ask = asked(&office, &item).await?;
	let after = check(&office, &item, 1).await?;
	let reviews = read(&office, &item).await?.reviews.unwrap();
	assert_eq!(reviews.len(), 3);
	assert_eq!(reviews[0].work_item_id, Some(before.id));
	assert_eq!(reviews[1].ask_id, Some(ask.id));
	assert_eq!(reviews[2].work_item_id, Some(after.id));
	assert!(reviews.windows(2).all(|pair| pair[0].since <= pair[1].since));
	let again = check(&office, &item, 1).await?;
	assert_eq!(again.notes.len(), 1);
	assert_eq!(again.notes[0].review.as_ref(), Some(&reviews[1]));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_separate_review_warns_only_for_another_open_check_by_the_same_worker() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let item = office.assign(0).await?;
	let first = check(&office, &item, 1).await?;
	assert!(first.notes.is_empty());
	assert!(check(&office, &item, 2).await?.notes.is_empty());
	let second = check(&office, &item, 1).await?;
	assert_eq!(second.notes.len(), 1);
	let note = &second.notes[0];
	assert_eq!(note.code, NoteCode::ReviewOpen);
	assert_eq!(note.work_item_id, Some(item.id.clone()));
	assert_eq!(note.review.as_ref().unwrap().work_item_id, Some(first.id.clone()));
	for review in [first, second] {
		let (_, held) = hold(&office, 1, &review).await?;
		hand_in(&office, 1, &held).await?;
	}
	assert!(check(&office, &item, 1).await?.notes.is_empty());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_separate_review_must_be_visible_in_both_the_item_and_the_briefing() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let parent = office.assign(2).await?;
	let child = create(&office, &office.person, |task| task.parent_id = Some(parent.id.clone())).await?;
	let hidden = check(&office, &child, 1).await?;
	let visible = check(&office, &child, 2).await?;
	let (briefing, _) = hold(&office, 2, &parent).await?;
	let worker = office.worker(2);
	let id = &office.workspace.id;
	assert_eq!(code(worker.get_work_item(id, &hidden.key).await), Some(ErrorCode::NotFound));
	let seen = worker.get_work_item(id, &child.key).await?;
	assert_eq!(briefing.related[0].reviews, seen.reviews);
	let reviews = seen.reviews.unwrap();
	assert_eq!(reviews.len(), 1);
	assert_eq!(reviews[0].work_item_id, Some(visible.id));
	assert_eq!(read(&office, &child).await?.reviews.unwrap().len(), 2);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_visible_checks_in_the_latest_window_count() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 3).await?;
	let parent = office.assign(2).await?;
	let child = create(&office, &office.person, |task| task.parent_id = Some(parent.id.clone())).await?;
	check(&office, &child, 2).await?;
	let hidden = few_at_a_time((0..20).map(|_| check(&office, &child, 1))).await?;
	let (briefing, _) = hold(&office, 2, &parent).await?;
	assert!(briefing.related[0].reviews.is_none());
	let worker = office.worker(2);
	let seen = worker.get_work_item(&office.workspace.id, &child.key).await?;
	assert!(seen.reviews.is_none());
	let all = read(&office, &child).await?.reviews.unwrap();
	assert_eq!(all.len(), 20);
	assert!(all.iter().all(|r| hidden.iter().any(|item| r.work_item_id.as_ref() == Some(&item.id))));
	let latest = check(&office, &child, 2).await?;
	let seen = worker.get_work_item(&office.workspace.id, &child.key).await?.reviews.unwrap();
	assert_eq!(seen.len(), 1);
	assert_eq!(seen[0].work_item_id, Some(latest.id));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_limit_on_open_checks_applies_across_blockers() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let earlier = office.assign(0).await?;
	let recent = office.assign(0).await?;
	check(&office, &earlier, 1).await?;
	few_at_a_time((0..41).map(|_| check(&office, &recent, 1))).await?;
	let task = CreateWorkItem { blocked_by: vec![earlier.id, recent.id.clone()], ..office.task(1) };
	let made = office.person.create_work_item(&office.workspace.id, &task, &random()).await?;
	assert_eq!(made.notes.len(), 1);
	assert_eq!(made.notes[0].work_item_id, Some(recent.id));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_create_warns_only_the_current_reviewer_and_repeats_the_warning() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let item = create(&office, person, |task| task.review = by(&agent(&office, 1))).await?;
	let (_, held) = hold(&office, 0, &item).await?;
	hand_in(&office, 0, &held).await?;
	let ask = asked(&office, &item).await?;
	let check = CreateWorkItem { checks_id: Some(item.id.clone()), ..office.task(1) };
	let after = CreateWorkItem { blocked_by: vec![item.id.clone()], ..office.task(1) };
	let both = CreateWorkItem { checks_id: check.checks_id.clone(), ..after.clone() };
	let different = CreateWorkItem { assignee: office.task(2).assignee, ..after.clone() };
	let other = person.create_work_item(id, &different, &random()).await?;
	assert!(to_value(other)?.get("notes").is_none());
	let key = random();
	let first = person.create_work_item(id, &check, &key).await?;
	let blocked = person.create_work_item(id, &after, &random()).await?;
	let twice = person.create_work_item(id, &both, &random()).await?;
	let review = to_value(read(&office, &item).await?)?["reviews"][0].clone();
	for made in [&first, &blocked, &twice] {
		assert_eq!(read(&office, made).await?.id, made.id);
		let notes = &to_value(made)?["notes"];
		assert_eq!(notes[0]["code"], "review_open");
		assert_eq!(notes.as_array().unwrap().len(), 1);
		assert_eq!(notes[0]["work_item_id"], json!(item.id));
		assert_eq!(notes[0]["review"], review);
		let detail = notes[0]["detail"].as_str().unwrap();
		assert!(detail.contains(&item.key) && detail.contains(office.agents[1].id.as_str()));
		assert!(detail.contains(&format!("The review began at {}", ask.created_at.0)));
	}
	office.worker(1).answer_ask(id, &ask.id, &verdict(Verdict::Approve, ""), &random()).await?;
	assert_eq!(person.create_work_item(id, &check, &key).await?, first);
	let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
	for review in [first, twice] {
		person.close_work_item(id, &review.id, &close, &random()).await?;
	}
	let later = person.create_work_item(id, &check, &random()).await?;
	assert!(to_value(later)?.get("notes").is_none());
	let (visible, _) = hold(&office, 1, &blocked).await?;
	let done = to_value(read(&office, &item).await?)?;
	assert_eq!(to_value(&visible.related[0])?["reviews"], done["reviews"]);
	let hidden = CreateWorkItem { assignee: office.task(2).assignee, ..after };
	let hidden = person.create_work_item(id, &hidden, &random()).await?;
	let (briefing, _) = hold(&office, 2, &hidden).await?;
	assert!(to_value(&briefing.related[0])?.get("reviews").is_none());
	let blocker = office.worker(2).get_work_item(id, &item.key).await?;
	assert!(to_value(blocker)?.get("reviews").is_none());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn reviews_are_unknown_until_the_workspace_has_rebuilt_its_asks() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = with_revisions(&guild, 3).await?;
	let parent = office.assign(2).await?;
	let child = async || {
		create(&office, &office.person, |task| {
			task.parent_id = Some(parent.id.clone());
			task.review = by(&agent(&office, 1));
		})
		.await
	};
	let first = child().await?;
	let later = child().await?;
	request_changes(&office, &first, 0, "Shorter").await?;
	request_changes(&office, &later, 20, "Shorter").await?;
	let open = [asked(&office, &first).await?, asked(&office, &later).await?];
	let id = &office.workspace.id;
	let asks = guild.data().await?.collection::<Document>("asks");
	let keys = open.each_ref().map(|ask| format!("{id}/{}", ask.id));
	let wanted = CreateWorkItem { blocked_by: vec![first.id.clone(), later.id.clone()], ..office.task(1) };
	let notes = async || -> Outcome<_> {
		let made = office.person.create_work_item(id, &wanted, &random()).await?;
		Ok(made.notes.into_iter().filter_map(|n| n.review?.ask_id).collect::<Vec<_>>())
	};

	guild.replicas[0].kill().await;
	let old = doc! { "$set": { "i.v": 2_i64 }, "$unset": { "i.review": "" } };
	assert_eq!(asks.update_many(doc! { "_id": { "$in": &keys[..] } }, old).await?.matched_count, 2);
	let mut lock = asks.client().start_session().await?;
	lock.start_transaction().await?;
	asks.update_one(doc! { "_id": &keys[0] }, doc! { "$inc": { "held": 1 } }).session(&mut lock).await?;
	guild.add().await?;
	let single = read(&office, &first).await?;
	let partial = read(&office, &later).await?;
	let other = read(&office, &parent).await?;
	let (before, held) = hold(&office, 2, &parent).await?;
	let during = notes().await?;
	assert_eq!(asks.count_documents(doc! { "i.v": 2_i64 }).await?, 2);
	assert_eq!(single.status, Status::InReview);
	assert!(single.reviews.is_none());
	assert!(partial.reviews.is_none());
	assert!(other.reviews.is_none());
	assert_eq!(before.related.len(), 2);
	assert!(before.related.iter().all(|r| r.reviews.is_none()));
	assert_eq!(during.len(), 2);
	let release = Release { reason: String::new(), counts: false, continuation: None, usage: None };
	office.worker(2).release_run(&held, &release, &random()).await?;
	lock.abort_transaction().await?;
	guild.replicas[1].kill().await;
	guild.add().await?;
	until("both reviews are indexed", 30, async || {
		Ok((asks.count_documents(doc! { "_id": { "$in": &keys[..] }, "i.review": { "$exists": true } }).await? == 2)
			.then_some(()))
	})
	.await?;
	until("the parent is on offer again", 20, async || {
		Ok(read(&office, &parent).await?.holds.is_empty().then_some(()))
	})
	.await?;
	let (after, _) = hold(&office, 2, &parent).await?;
	let rebuilt = notes().await?;
	assert_eq!(rebuilt, during);
	for ((item, ask), count) in [&first, &later].into_iter().zip(open).zip([1, 20]) {
		let list = read(&office, item).await?.reviews.unwrap();
		assert_eq!(list.len(), count);
		assert_eq!(list.last().unwrap().ask_id.as_ref(), Some(&ask.id));
		assert!(rebuilt.contains(&ask.id));
		let child = after.related.iter().find(|r| r.work_item_id == item.id).unwrap();
		assert_eq!(child.reviews.as_ref(), Some(&list));
	}
	assert_eq!(read(&office, &parent).await?.reviews, Some(vec![]));
	guild.clean().await
}

async fn request_changes(office: &Office, item: &WorkItem, rounds: u32, feedback: &str) -> Outcome {
	let changes = verdict(Verdict::RequestChanges, feedback);
	for round in 1..=rounds {
		let (_, held) = hold(office, 0, item).await?;
		hand_in(office, 0, &held).await?;
		let ask = asked(office, item).await?;
		office.worker(1).answer_ask(&office.workspace.id, &ask.id, &changes, &random()).await?;
		if round % 10 == 0 {
			let stop = asked(office, item).await?;
			let answer = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
			let more = AnswerAsk { answer, usage: None };
			office.person.answer_ask(&office.workspace.id, &stop.id, &more, &random()).await?;
		}
	}
	let (_, held) = hold(office, 0, item).await?;
	hand_in(office, 0, &held).await?;
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_briefing_does_not_rule_out_reviews_beyond_the_limit() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = with_revisions(&guild, 3).await?;
	let parent = office.assign(2).await?;
	let child = async || {
		create(&office, &office.person, |task| {
			task.parent_id = Some(parent.id.clone());
			task.review = by(&agent(&office, 1));
		})
		.await
	};
	let earlier = child().await?;
	let recent = child().await?;
	request_changes(&office, &earlier, 0, "Shorter").await?;
	request_changes(&office, &recent, 40, "Shorter").await?;
	let (briefing, _) = hold(&office, 2, &parent).await?;
	let related = |item: &WorkItem| briefing.related.iter().find(|r| r.work_item_id == item.id).unwrap();
	assert!(related(&earlier).reviews.is_none());
	let reviews = related(&recent).reviews.as_ref().unwrap();
	assert_eq!(reviews.len(), 20);
	assert_eq!(reviews[0].round, Some(22));
	assert_eq!(reviews[19].round, Some(41));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_briefing_omits_unknown_reviews_at_the_byte_limit() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = with_revisions(&guild, 3).await?;
	let parent = office.assign(2).await?;
	let earlier = create(&office, &office.person, |task| task.parent_id = Some(parent.id.clone())).await?;
	let recent = create(&office, &office.person, |task| {
		task.parent_id = Some(parent.id.clone());
		task.review = by(&agent(&office, 1));
	})
	.await?;
	request_changes(&office, &recent, 37, &"字".repeat(20_000)).await?;
	let (briefing, _) = hold(&office, 2, &parent).await?;
	let related = |item: &WorkItem| briefing.related.iter().find(|r| r.work_item_id == item.id).unwrap();
	assert_eq!(related(&recent).reviews.as_ref().unwrap().last().unwrap().round, Some(38));
	assert!(related(&earlier).reviews.is_none());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_note_examines_only_the_open_review() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let office = with_revisions(&guild, 2).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let item = create(&office, person, |task| task.review = by(&agent(&office, 1))).await?;
	request_changes(&office, &item, 20, "Shorter").await?;
	let ask = asked(&office, &item).await?;
	let question = CreateAsk {
		to: ask.to,
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	few_at_a_time((0..60).map(|_| async { person.create_ask(id, &item.id, &question, &random()).await })).await?;
	line.heard();
	let task = CreateWorkItem { checks_id: Some(item.id.clone()), ..office.task(1) };
	let made = person.create_work_item(id, &task, &random()).await?;
	assert_eq!(made.notes[0].review.as_ref().unwrap().ask_id, Some(ask.id));
	let read =
		line.heard().into_iter().find(|q| q.what == "find asks" && q.command().to_string().contains(item.id.as_str()));
	let command = read.ok_or("no review query")?.command();
	let mut find = Document::new();
	for field in ["find", "filter", "projection", "limit", "hint", "sort"] {
		if let Some(value) = command.get(field) {
			find.insert(field, value.clone());
		}
	}
	let plan = guild.data().await?.run_command(doc! { "explain": find, "verbosity": "executionStats" }).await?;
	let stats = plan.get_document("executionStats")?;
	let number = |field| stats.get_i64(field).or_else(|_| stats.get_i32(field).map(i64::from));
	assert_eq!(number("nReturned")?, 1);
	assert_eq!(number("totalDocsExamined")?, 1);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_last_twenty_reviews_stay_in_order() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = with_revisions(&guild, 2).await?;
	let item = create(&office, &office.person, |task| task.review = by(&agent(&office, 1))).await?;
	request_changes(&office, &item, 20, "Shorter").await?;
	let last = asked(&office, &item).await?;
	let key = format!("{}/{}", item.workspace_id, last.id);
	let earlier = item.created_at.0 - std::time::Duration::from_secs(5);
	guild.edit("asks", &key, |doc| doc["ask"]["created_at"] = earlier.to_string().into()).await?;
	let history = to_value(read(&office, &item).await?)?;
	assert_eq!(history["reviews"][0]["round"], 2);
	assert_eq!(history["reviews"].as_array().unwrap().len(), 20);
	assert_eq!(history["reviews"][19]["round"], 21);
	assert_eq!(history["reviews"][19]["open"], true);
	let separate = check(&office, &item, 1).await?;
	let reviews = read(&office, &item).await?.reviews.unwrap();
	assert_eq!(reviews.len(), 20);
	assert_eq!(reviews[0].round, Some(3));
	assert_eq!(reviews[19].work_item_id, Some(separate.id));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reviewer_sends_work_back_and_then_accepts_it() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let item = create(&office, &office.person, |task| task.review = by(&agent(&office, 1))).await?;
	let (first, held) = hold(&office, 0, &item).await?;
	assert_eq!(hand_in(&office, 0, &held).await?.status, Status::InReview);
	let ask = asked(&office, &item).await?;
	assert_eq!((review_of(&ask), &ask.to), (Some(1), &agent(&office, 1)));
	assert!(ask.escalates_at.is_some());

	let reviewer = office.worker(1);
	assert_eq!(reviewer.get_work_item(id, item.id.as_str()).await?.result.map(|r| r.summary), Some("Done".into()));
	let approve = verdict(Verdict::Approve, "");
	assert_eq!(code(office.worker(0).answer_ask(id, &ask.id, &approve, &random()).await), Some(ErrorCode::Forbidden));
	let wrong = AnswerAsk { answer: Answer::Question { text: "Good".into(), note: None }, usage: None };
	assert_eq!(code(reviewer.answer_ask(id, &ask.id, &wrong, &random()).await), Some(ErrorCode::InvalidRequest));
	let silent = verdict(Verdict::RequestChanges, " ");
	assert_eq!(code(reviewer.answer_ask(id, &ask.id, &silent, &random()).await), Some(ErrorCode::InvalidRequest));
	let mut changes = verdict(Verdict::RequestChanges, "Add a table");
	changes.usage = Some(Usage { spend_micros: 7, ..Default::default() });
	let changed = reviewer.answer_ask(id, &ask.id, &changes, &random()).await?;

	// It is on offer at once, to the same worker, who reads the feedback.
	let back = read(&office, &item).await?;
	assert_eq!((back.status, back.revisions_requested, back.usage.spend_micros), (Status::Queued, 1, Some(7)));
	let (briefing, held) = hold(&office, 0, &item).await?;
	assert_eq!(briefing.continuation.as_deref(), Some("session 7"));
	assert_eq!(briefing.asks[0].answer, Some(changes.answer));
	hand_in(&office, 0, &held).await?;
	let ask = asked(&office, &item).await?;
	assert_eq!(review_of(&ask), Some(2));
	let approved = reviewer.answer_ask(id, &ask.id, &approve, &random()).await?;
	let done = read(&office, &item).await?;
	assert_eq!(done.status, Status::Completed);
	assert_eq!(done.first_agent_started_at, Some(first.run.started_at));
	let reviews = &to_value(done)?["reviews"];
	assert_eq!(reviews[0]["round"], 1);
	assert_eq!(reviews.as_array().unwrap().len(), 2);
	assert_eq!(reviews[0]["verdict"], "request_changes");
	assert_eq!(reviews[0]["ended_at"], json!(changed.answered_at));
	assert_eq!(reviews[1]["round"], 2);
	assert_eq!(reviews[1]["open"], false);
	assert_eq!(reviews[1]["verdict"], "approve");
	assert_eq!(reviews[1]["ended_at"], json!(approved.answered_at));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_separate_review_from_version_five_keeps_its_timing_and_the_report() -> Outcome {
	let mut guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let item = office.assign(0).await?;
	let review = check(&office, &item, 1).await?;
	let (_, held) = hold(&office, 1, &review).await?;
	let done = hand_in(&office, 1, &held).await?;
	let start = done.first_agent_started_at.unwrap();
	let id = &office.workspace.id;
	let query = WorkStatsQuery {
		by: WorkStatsBy::Agent,
		from: None,
		to: None,
		all: Some(true),
		id: None,
		limit: None,
		cursor: None,
	};
	let report = office.person.get_work_stats(id, &query).await?;
	assert_eq!(report.items[0].timed, 1);

	for replica in &mut guild.replicas {
		replica.kill().await;
	}
	let items = guild.data().await?.collection::<Document>("work_items");
	let key = doc! { "_id": format!("{id}/{}", review.id) };
	let timing = async |guild: &Guild| {
		let stored = items.find_one(key.clone()).await?.unwrap();
		Outcome::Ok(opened(&guild.data_keys().await?, "work_items", &stored)?["timing"].clone())
	};
	guild
		.edit("work_items", &format!("{id}/{}", review.id), |doc| {
			doc["timing"]["last_holder"] = json!(office.agents[0].id);
		})
		.await?;
	let before = timing(&guild).await?;
	assert_eq!(before["last_holder"], json!(office.agents[0].id));
	let old = doc! { "$set": { "i.v": 5_i64 }, "$unset": { "i.checks": "" } };
	items.update_one(key.clone(), old).await?;
	let mut lock = items.client().start_session().await?;
	lock.start_transaction().await?;
	items.update_one(key.clone(), doc! { "$inc": { "held": 1 } }).session(&mut lock).await?;
	guild.add().await?;
	assert_eq!(office.person.get_work_stats(id, &query).await?, report);
	assert!(read(&office, &item).await?.reviews.is_none());
	lock.abort_transaction().await?;
	guild.add().await?;
	let reviews = until("the separate review is indexed", 30, async || {
		Ok(read(&office, &item).await?.reviews.filter(|list| !list.is_empty()))
	})
	.await?;
	assert_eq!(reviews[0].work_item_id, Some(review.id.clone()));
	assert_eq!(read(&office, &review).await?.first_agent_started_at, Some(start));
	assert_eq!(timing(&guild).await?, before);
	assert_eq!(office.person.get_work_stats(id, &query).await?, report);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handoff_and_a_restart_keep_the_first_agent_start() -> Outcome {
	let mut guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let item = office.assign(0).await?;
	assert!(!serde_json::to_value(&item)?.as_object().unwrap().contains_key("first_agent_started_at"));
	let (first, held) = hold(&office, 0, &item).await?;
	let start = first.run.started_at;
	assert_eq!(first.work_item.first_agent_started_at, Some(start));
	let give = HandOff { to: Assignee::Agent(office.agents[1].id.clone()), note: "Continue".into(), usage: None };
	office.worker(0).hand_off_run(&held, &give, &random()).await?;
	let (second, held) = hold(&office, 1, &item).await?;
	assert!(second.run.started_at > start);
	assert_eq!(hand_in(&office, 1, &held).await?.first_agent_started_at, Some(start));

	guild.replicas[0].kill().await;
	let key = format!("{}/{}", item.workspace_id, item.id);
	guild
		.edit("work_items", &key, |doc| {
			doc.as_object_mut().unwrap().remove("timing");
			doc["item"].as_object_mut().unwrap().remove("first_agent_started_at");
		})
		.await?;
	let old = doc! { "$set": { "i.v": 4_i64 }, "$unset": { "i.closed_ms": "", "i.started_ms": "", "i.credited": "" } };
	let items = guild.data().await?.collection::<Document>("work_items");
	items.update_one(doc! { "_id": &key }, old).await?;
	guild.add().await?;
	let rebuilt =
		until("the first agent start is back", 20, async || Ok(read(&office, &item).await?.first_agent_started_at))
			.await?;
	assert_eq!(rebuilt, start);
	let stored = items.find_one(doc! { "_id": key }).await?.unwrap();
	assert_eq!(stored.get_document("i")?.get_str("credited")?, office.agents[1].id.as_str());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_reviews_what_they_worked_on() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let (worker, reviewer, helper) = (agent(&office, 0), agent(&office, 1), agent(&office, 2));
	let own = create(&office, alice, |task| task.review = by(&worker)).await;
	assert_eq!(code(own), Some(ErrorCode::NotIndependent));

	// Nobody gives the work, or a part of it, to its reviewer.
	let item = create(&office, alice, |task| task.review = by(&reviewer)).await?;
	assert_eq!(
		code(alice.assign_work_item(id, &item.id, &to(&reviewer), &random()).await),
		Some(ErrorCode::NotIndependent)
	);
	let (_, held) = hold(&office, 0, &item).await?;
	let holding = office.worker(0).during(&held);
	let part = |to: &Party| {
		let (parent, assignee) = (item.id.clone(), self::to(to).assignee);
		move |task: &mut CreateWorkItem| (task.parent_id, task.assignee) = (Some(parent), assignee)
	};
	assert_eq!(code(create(&office, &holding, part(&reviewer)).await), Some(ErrorCode::NotIndependent));
	let child = create(&office, &holding, part(&helper)).await?;
	assert_eq!(
		code(holding.assign_work_item(id, &child.id, &to(&reviewer), &random()).await),
		Some(ErrorCode::NotIndependent)
	);
	let give = HandOff { to: to(&reviewer).assignee.ok_or("no assignee")?, note: "Yours".into(), usage: None };
	assert_eq!(code(office.worker(0).hand_off_run(&held, &give, &random()).await), Some(ErrorCode::NotIndependent));

	// Whoever has a part, or had one, does not become the reviewer.
	let change = |review| UpdateWorkItem { review: Some(review), ..Default::default() };
	let now = async || Outcome::Ok(read(&office, &item).await?.revision);
	let helped = change(by(&helper));
	let refused = alice.update_work_item(id, &item.id, now().await?, &helped, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::NotIndependent));
	let (_, below) = hold(&office, 2, &child).await?;
	hand_in(&office, 2, &below).await?;
	let refused = alice.update_work_item(id, &item.id, now().await?, &helped, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::NotIndependent));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_that_nobody_can_do_goes_to_a_person() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let alice_id = Party::Member(alice.get_me().await?.memberships[0].member_id.clone());
	let archive = async |n: usize| {
		let gone = PutAgent {
			name: "gone".into(),
			description: String::new(),
			model: None,
			owner: NewAgentOwner::Person("alice".into()),
			access: Some(AgentAccess::Owner),
			state: Some(guild_client::contract::runtime::AgentState::Archived),
			takes_work: None,
			scopes: None,
			max_concurrent_runs: None,
			capabilities: vec![],
			supports: vec![],
			skills: vec![],
			resources: vec![],
			extensions: Default::default(),
		};
		office.runtime.put_agent(id, &office.runtime_id, &format!("w{n}"), &gone).await
	};

	// The reviewer leaves during the review. The escalation contact did not work on it and takes over.
	let item = create(&office, alice, |task| task.review = by(&agent(&office, 1))).await?;
	let later = create(&office, alice, |task| task.review = by(&agent(&office, 1))).await?;
	let mine = create(&office, alice, |task| {
		(task.review, task.assignee) = (by(&agent(&office, 1)), to(&alice_id).assignee);
	})
	.await?;
	let (_, held) = hold(&office, 0, &item).await?;
	hand_in(&office, 0, &held).await?;
	let run = alice.claim_work_item(id, &mine.id, &claim(None), &random()).await?;
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	alice.submit_run(&Held::from(&run), &submit, &random()).await?;
	archive(1).await?;
	let ask = asked(&office, &item).await?;
	assert_eq!((review_of(&ask), &ask.to, &ask.escalated_from), (Some(1), &alice_id, &Some(agent(&office, 1))));
	assert_eq!(ask.pass_reason, Some(PassReason::Gone));
	alice.answer_ask(id, &ask.id, &verdict(Verdict::Approve, ""), &random()).await?;
	assert_eq!(read(&office, &item).await?.status, Status::Completed);

	// The contact did this one, so nobody is left. A person decides and the history shows it.
	let ask = asked(&office, &mine).await?;
	assert_eq!(stopped_for(&ask), Some(StopReason::NoReviewer));
	let accept = Answer::Decision { choice: Choice::Accept, assignee: None, note: String::new() };
	alice.answer_ask(id, &ask.id, &AnswerAsk { answer: accept, usage: None }, &random()).await?;
	assert_eq!(read(&office, &mine).await?.status, Status::Completed);

	// The reviewer was gone before the review began.
	let bob = Party::Member(alice.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?.id);
	let last = create(&office, alice, |task| task.review = by(&bob)).await?;
	alice.remove_member(id, "bob").await?;
	for (item, reviewer) in [(later, agent(&office, 1)), (last, bob)] {
		let (_, held) = hold(&office, 0, &item).await?;
		hand_in(&office, 0, &held).await?;
		let ask = asked(&office, &item).await?;
		assert_eq!((review_of(&ask), &ask.to, &ask.escalated_from), (Some(1), &alice_id, &Some(reviewer)));
		assert_eq!(ask.pass_reason, Some(PassReason::Gone));
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reviewer_that_passes_leaves_the_result_to_a_person() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let (id, alice, reviewer) = (&office.workspace.id, &office.person, office.worker(1));
	let alice_id = Party::Member(alice.get_me().await?.memberships[0].member_id.clone());
	let pass = PassAsk { reason: PassReason::NeedsPerson, note: None, usage: None };

	let item = create(&office, alice, |task| task.review = by(&agent(&office, 1))).await?;
	let (_, held) = hold(&office, 0, &item).await?;
	hand_in(&office, 0, &held).await?;
	let ask = asked(&office, &item).await?;
	let passed = reviewer.pass_ask(id, &ask.id, ask.revision, &pass, &random()).await?;
	assert_eq!((review_of(&passed), &passed.to, passed.pass_reason), (Some(1), &alice_id, Some(pass.reason)));
	alice.answer_ask(id, &ask.id, &verdict(Verdict::Approve, ""), &random()).await?;
	assert_eq!(read(&office, &item).await?.status, Status::Completed);

	// The contact did this one, so nobody independent is left.
	let mine = create(&office, alice, |task| {
		(task.review, task.assignee) = (by(&agent(&office, 1)), to(&alice_id).assignee);
	})
	.await?;
	let run = alice.claim_work_item(id, &mine.id, &claim(None), &random()).await?;
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	alice.submit_run(&Held::from(&run), &submit, &random()).await?;
	let ask = asked(&office, &mine).await?;
	let ended = reviewer.pass_ask(id, &ask.id, ask.revision, &pass, &random()).await?;
	assert_eq!((ended.state, ended.pass_reason), (AskState::Canceled, Some(pass.reason)));
	assert_eq!(stopped_for(&asked(&office, &mine).await?), Some(StopReason::NoReviewer));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_replaces_the_reviewer_and_ends_the_rounds() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let member = PutMember::new("Bob", Role::Member);
	let bob_id = Party::Member(alice.put_member(id, "bob", &member).await?.id);
	let bob = client(&guild.url, "dev-person-bob");
	let parent = office.assign(2).await?;
	let (_, above) = hold(&office, 2, &parent).await?;
	let planner = office.worker(2).during(&above);
	let item = create(&office, &planner, |task| {
		task.parent_id = Some(parent.id.clone());
		task.review = by(&agent(&office, 1));
		task.limits = Limits { max_revisions: Some(2), ..Default::default() };
	})
	.await?;
	let change = |review| UpdateWorkItem { review: Some(review), ..Default::default() };
	let now = async || Outcome::Ok(read(&office, &item).await?.revision);
	let refused = planner.update_work_item(id, &item.id, now().await?, &change(ReviewPolicy::None), &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::PersonRequired));

	let (_, held) = hold(&office, 0, &item).await?;
	hand_in(&office, 0, &held).await?;
	let first = asked(&office, &item).await?;
	let refused = alice.update_work_item(id, &item.id, now().await?, &change(ReviewPolicy::None), &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::InvalidState));
	alice.update_work_item(id, &item.id, now().await?, &change(by(&bob_id)), &random()).await?;
	assert_eq!(alice.get_ask(id, &first.id).await?.state, AskState::Canceled);
	let ask = asked(&office, &item).await?;
	assert_eq!((review_of(&ask), &ask.to, ask.escalates_at), (Some(1), &bob_id, None));
	let current = to_value(read(&office, &item).await?)?;
	assert_eq!(current["reviews"][0]["ask_id"], json!(ask.id));
	assert_eq!(current["reviews"].as_array().unwrap().len(), 1);
	let check = create(&office, alice, |task| {
		task.checks_id = Some(item.id.clone());
		task.assignee = to(&bob_id).assignee;
	})
	.await?;
	assert_eq!(to_value(check)?["notes"][0]["review"]["reviewer"], json!(bob_id));

	let more = verdict(Verdict::RequestChanges, "Shorter");
	bob.answer_ask(id, &ask.id, &more, &random()).await?;
	let (_, held) = hold(&office, 0, &item).await?;
	hand_in(&office, 0, &held).await?;
	let ask = asked(&office, &item).await?;
	assert_eq!(review_of(&ask), Some(2));
	bob.answer_ask(id, &ask.id, &more, &random()).await?;
	assert_eq!(alice.get_ask(id, &ask.id).await?.answer, Some(more.answer));
	assert_eq!(stopped_for(&asked(&office, &item).await?), Some(StopReason::Revisions));

	// Closing the work in review ends the ask.
	let last = create(&office, alice, |task| task.review = by(&bob_id)).await?;
	let (_, held) = hold(&office, 0, &last).await?;
	hand_in(&office, 0, &held).await?;
	let ask = asked(&office, &last).await?;
	let close = Close { outcome: CloseAs::Rejected, reason: String::new() };
	alice.close_work_item(id, &last.id, &close, &random()).await?;
	assert_eq!(alice.get_ask(id, &ask.id).await?.state, AskState::Canceled);
	guild.clean().await
}
