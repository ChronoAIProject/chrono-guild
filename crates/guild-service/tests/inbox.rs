//! What reaches people, and the audit records.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::*,
		error::ErrorCode,
		event::EventBody,
		ids::MemberId,
		inbox::*,
		lifecycle::Status,
		operation::EventQuery,
		org::{PutMember, Role},
		runtime::{
			AgentAccess, Delivery, DeliveryState, NewAgentOwner, PutAgent, PutConnection, Scope, SeekConnection,
		},
		work::*,
	},
};
use support::*;

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 9).await
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

/// Everything in the inbox, oldest first.
async fn inbox(person: &Client) -> Outcome<Vec<InboxEntry>> {
	let mut query = InboxQuery { limit: Some(2), ..Default::default() };
	let mut entries = vec![];
	loop {
		let page = person.list_inbox(&query).await?;
		entries.extend(page.items);
		query.cursor = page.next_cursor;
		if query.cursor.is_none() {
			entries.reverse();
			return Ok(entries);
		}
	}
}

async fn reasons(person: &Client) -> Outcome<Vec<(InboxReason, InboxState)>> {
	Ok(inbox(person).await?.into_iter().map(|entry| (entry.reason, entry.state)).collect())
}

async fn hold(office: &Office, agent: usize, item: &WorkItem) -> Outcome<(Held, Client)> {
	let worker = office.worker(agent);
	let run = Held::from(&worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?);
	let held = worker.during(&run);
	Ok((run, held))
}

fn done() -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

#[tokio::test(flavor = "multi_thread")]
async fn people_find_what_waits_for_them() -> Outcome {
	use InboxReason::*;
	use InboxState::*;
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let wanted = PutMember::new("Bob", Role::Member);
	let bob_id = alice.put_member(id, "bob", &wanted).await?.id;
	let bob = client(&guild.url, "dev-person-bob");
	let alice_id = alice.get_me().await?.memberships[0].member_id.clone();
	assert!(inbox(alice).await?.is_empty());

	// Work for Bob, and a mention. Nobody hears of what they did themselves.
	let mut task = office.task(0);
	task.assignee = Some(Assignee::Member(bob_id.clone()));
	let his = alice.create_work_item(id, &task, &random()).await?;
	let note = CreateComment {
		text: "See".into(),
		reply_to: None,
		mentions: vec![alice_id.clone(), bob_id.clone()],
		mentioned_agents: vec![],
	};
	for _ in 0..2 {
		alice.create_comment(id, &his.id, &note, &random()).await?;
	}
	assert_eq!(reasons(&bob).await?, [(Assigned, Unread), (Mentioned, Unread), (Mentioned, Unread)]);
	// Each mention leads to its own comment, and nothing else names one.
	let named: Vec<_> = inbox(&bob).await?.into_iter().map(|entry| entry.comment_id).collect();
	let said = alice.list_comments(id, &his.id, &CommentQuery::default()).await?.items;
	assert_eq!(named, [None, Some(said[0].id.clone()), Some(said[1].id.clone())]);
	assert_eq!(bob.get_comment(id, &his.id, &said[1].id).await?, said[1]);
	assert!(inbox(alice).await?.is_empty());

	// A question stays until it is answered, also when it is read.
	let item = office.assign(0).await?;
	let (run, worker) = hold(&office, 0, &item).await?;
	let ask = |to: &MemberId| CreateAsk {
		to: Party::Member(to.clone()),
		text: "Which?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let first = worker.create_ask(id, &item.id, &ask(&alice_id), &random()).await?;
	let second = worker.create_ask(id, &item.id, &ask(&alice_id), &random()).await?;
	let entries = inbox(alice).await?;
	assert_eq!((entries[0].ask_id.as_ref(), entries[0].work_item_id.as_ref()), (Some(&first.id), Some(&item.id)));
	assert_eq!(alice.update_inbox_entry(&entries[1].id, Read).await?.state, Read);
	assert_eq!(code(bob.update_inbox_entry(&entries[0].id, Read).await), Some(ErrorCode::NotFound));
	assert_eq!(reasons(alice).await?, [(Ask, Unread), (Ask, Read)]);
	let answer = AnswerAsk { answer: Answer::Question { text: "Red".into(), note: None }, usage: None };
	alice.answer_ask(id, &first.id, &answer, &random()).await?;
	worker.cancel_ask(id, &second.id, &random()).await?;
	assert_eq!(reasons(alice).await?, [(Ask, Archived), (Ask, Archived)]);
	let unread = InboxQuery { state: Some(Unread), ..Default::default() };
	assert!(alice.list_inbox(&unread).await?.items.is_empty());
	assert_eq!(bob.list_inbox(&unread).await?.items.len(), 3);

	// Whoever watches hears of the end, once.
	bob.watch_work_item(id, &item.id).await?;
	bob.watch_work_item(id, &item.id).await?;
	alice.watch_work_item(id, &item.id).await?;
	alice.unwatch_work_item(id, &item.id).await?;
	assert_eq!(code(office.worker(0).watch_work_item(id, &item.id).await), Some(ErrorCode::Forbidden));
	office.worker(0).submit_run(&run, &done(), &random()).await?;
	assert_eq!(reasons(&bob).await?[3..], [(Finished, Unread)]);
	assert_eq!(inbox(alice).await?.len(), 2);

	// Whoever left sees nothing of the workspace any more.
	let last = inbox(&bob).await?.pop().ok_or("Bob has no entry")?;
	alice.remove_member(id, "bob").await?;
	assert!(inbox(&bob).await?.is_empty());
	assert_eq!(code(bob.update_inbox_entry(&last.id, Read).await), Some(ErrorCode::NotFound));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn late_work_and_used_up_limits_reach_the_originator_once() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let mut task = office.task(0);
	let soon = |ms: i64| Timestamp(jiff::Timestamp::now() + jiff::SignedDuration::from_millis(ms));
	task.due_at = Some(soon(500));
	task.limits = Limits { max_asks: Some(0), ..Default::default() };
	let item = alice.create_work_item(id, &task, &random()).await?;
	let overdue = async |times: usize| {
		until("the overdue entry", 15, async || {
			let entries = inbox(alice).await?;
			let late = entries.iter().filter(|entry| entry.reason == InboxReason::Overdue).count();
			Ok((late == times).then_some(()))
		})
		.await
	};
	overdue(1).await?;
	tokio::time::sleep(std::time::Duration::from_secs(3)).await;
	overdue(1).await?;
	// A new time is a new promise.
	let now = alice.get_work_item(id, item.id.as_str()).await?.revision;
	let later = UpdateWorkItem { due_at: Some(Some(soon(300))), ..Default::default() };
	alice.update_work_item(id, &item.id, now, &later, &random()).await?;
	overdue(2).await?;
	let query = EventQuery { limit: Some(200), ..Default::default() };
	let events = alice.list_events(id, &query).await?.items;
	assert_eq!(events.iter().filter(|e| matches!(e.body, EventBody::WorkItemOverdue(_))).count(), 2);

	let (_, worker) = hold(&office, 0, &item).await?;
	let wanted = CreateAsk {
		to: Party::Agent(office.agents[1].id.clone()),
		text: "Which?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	for _ in 0..2 {
		let refused = worker.create_ask(id, &item.id, &wanted, &random()).await;
		assert_eq!(code(refused), Some(ErrorCode::LimitReached));
	}
	let limits = inbox(alice).await?.into_iter().filter(|entry| entry.reason == InboxReason::LimitReached);
	assert_eq!(limits.map(|entry| entry.work_item_id).collect::<Vec<_>>(), [Some(item.id.clone())]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_that_nobody_is_asked_to_do_reaches_the_originator_once() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	alice.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let bob = client(&guild.url, "dev-person-bob");
	let limits = Limits { max_unclaimed_seconds: Some(60), ..Default::default() };
	let loose = CreateWorkItem { assignee: None, limits, ..office.task(0) };
	let started = std::time::Instant::now();
	let item = alice.create_work_item(id, &loose, &random()).await?;
	let his = bob.create_work_item(id, &loose, &random()).await?;
	let first = office.assign(0).await?;
	let blocked = CreateWorkItem { blocked_by: vec![first.id.clone()], ..loose.clone() };
	let blocked = alice.create_work_item(id, &blocked, &random()).await?;
	let told = async || {
		let entries = inbox(alice).await?.into_iter().filter(|entry| entry.reason == InboxReason::Unrouted);
		Outcome::Ok(entries.filter_map(|entry| entry.work_item_id).collect::<Vec<_>>())
	};

	// Whoever's request finds out that the time is over hears of it too.
	let own = CreateWorkItem { assignee: None, ..office.task(0) };
	let own = alice.create_work_item(id, &own, &random()).await?;
	let long_ago = async |item: &WorkItem| {
		let key = format!("{id}/{}", item.id);
		guild.edit("work_items", &key, |doc| doc["offered_since_ms"] = 1.into()).await?;
		let now = alice.get_work_item(id, item.id.as_str()).await?.revision;
		let urgent = UpdateWorkItem { priority: Some(Priority::Urgent), ..Default::default() };
		let normal = UpdateWorkItem { priority: Some(Priority::Normal), ..Default::default() };
		let raised = alice.update_work_item(id, &item.id, now, &urgent, &random()).await?;
		Outcome::Ok(alice.update_work_item(id, &item.id, raised.revision, &normal, &random()).await?)
	};
	// Just after a start, Guild does not trust the time yet.
	until("alice hears of her own", 20, async || {
		long_ago(&own).await?;
		Ok((told().await? == std::slice::from_ref(&own.id)).then_some(()))
	})
	.await?;

	bob.get_workspace(id).await?;
	alice.remove_member(id, "bob").await?;
	tokio::time::sleep(std::time::Duration::from_secs(50).saturating_sub(started.elapsed())).await;
	assert_eq!(told().await?.len(), 1, "it is told too early");
	until("the time is over", 40, async || Ok((told().await?.len() == 3).then_some(()))).await?;
	let entries = told().await?;
	assert!(entries.contains(&item.id) && entries.contains(&his.id), "{entries:?} without {}", blocked.id);

	let waits = alice.get_work_item(id, item.id.as_str()).await?;
	assert_eq!((waits.status, waits.holds), (Status::Queued, vec![Hold::Unrouted]));
	long_ago(&item).await?;
	assert_eq!(told().await?.len(), 3, "it is told twice");
	let query = EventQuery { limit: Some(200), ..Default::default() };
	let events = alice.list_events(id, &query).await?.items;
	assert_eq!(events.iter().filter(|e| matches!(e.body, EventBody::WorkItemUnrouted(_))).count(), 3);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn work_and_questions_that_move_reach_the_next_person() -> Outcome {
	use InboxReason::*;
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let wanted = PutMember::new("Bob", Role::Member);
	let bob_id = alice.put_member(id, "bob", &wanted).await?.id;
	let bob = client(&guild.url, "dev-person-bob");
	let alice_id = alice.get_me().await?.memberships[0].member_id.clone();

	// Bob gets late work from an agent. Alice started it.
	let item = office.assign(0).await?;
	let to = Assign { assignee: Some(Assignee::Member(bob_id.clone())), note: String::new() };
	let now = alice.assign_work_item(id, &item.id, &to, &random()).await?.revision;
	let soon = Timestamp(jiff::Timestamp::now() + jiff::SignedDuration::from_secs(1));
	let late = UpdateWorkItem { due_at: Some(Some(soon)), ..Default::default() };
	alice.update_work_item(id, &item.id, now, &late, &random()).await?;
	until("both entries", 15, async || Ok((inbox(&bob).await?.len() == 2).then_some(()))).await?;
	assert_eq!(inbox(&bob).await?.iter().map(|entry| entry.reason).collect::<Vec<_>>(), [Assigned, Overdue]);
	assert_eq!(inbox(alice).await?.iter().map(|entry| entry.reason).collect::<Vec<_>>(), [Overdue]);

	// Bob leaves with a question to him open, and with work that he asked for.
	for agent in &office.agents {
		let shared = PutAgent {
			name: agent.name.clone(),
			description: String::new(),
			model: None,
			owner: NewAgentOwner::Person("alice".into()),
			access: Some(AgentAccess::Workspace),
			state: None,
			takes_work: None,
			scopes: None,
			max_concurrent_runs: Some(9),
			capabilities: vec![],
			supports: vec![],
			skills: vec![],
			resources: vec![],
			extensions: Default::default(),
		};
		office.runtime.put_agent(id, &office.runtime_id, &agent.external_id, &shared).await?;
	}
	let mut task = office.task(0);
	task.limits = Limits { max_asks: Some(1), ..Default::default() };
	let his = bob.create_work_item(id, &task, &random()).await?;
	let (_, worker) = hold(&office, 0, &his).await?;
	let ask = |to: Party| CreateAsk {
		to,
		text: "Which?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let open = worker.create_ask(id, &his.id, &ask(Party::Member(bob_id)), &random()).await?;
	assert_eq!(inbox(&bob).await?[2].reason, Ask);
	alice.remove_member(id, "bob").await?;
	// Alice must also decide who does the work that Bob had.
	let asked: Vec<_> = inbox(alice).await?.into_iter().filter(|entry| entry.reason == Ask).collect();
	assert_eq!(asked.len(), 2);
	assert!(asked.iter().any(|entry| entry.ask_id == Some(open.id.clone())));
	assert!(asked.iter().any(|entry| entry.work_item_id == Some(item.id.clone())));
	assert_eq!(
		code(worker.create_ask(id, &his.id, &ask(Party::Member(alice_id.clone())), &random()).await),
		Some(ErrorCode::LimitReached)
	);
	let entry = inbox(alice).await?.pop().ok_or("no entry")?;
	assert_eq!((entry.reason, entry.work_item_id), (LimitReached, Some(his.id)));

	// Alice declines her own work. She did it herself, and still has to decide.
	let mut task = office.task(0);
	task.assignee = Some(Assignee::Member(alice_id));
	let own = alice.create_work_item(id, &task, &random()).await?;
	alice.decline_work_item(id, &own.id, &Decline { reason: "No time".into() }, &random()).await?;
	let entry = inbox(alice).await?.pop().ok_or("no entry")?;
	assert_eq!((entry.reason, entry.work_item_id), (Ask, Some(own.id)));

	alice.put_member(id, "bob", &wanted).await?;
	assert_eq!(reasons(&bob).await?[2..], [(Ask, InboxState::Archived)]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn admins_hear_of_a_receiver_that_is_gone() -> Outcome {
	let guild = Guild::start(1).await?;
	let receiver = Receiver::start().await?;
	let office = Office::open(&guild, &receiver, 1, 9).await?;
	receiver.accepts.store(false, std::sync::atomic::Ordering::Relaxed);
	office.assign(0).await?;
	let connection = async || {
		let connections = office.person.list_connections(&office.workspace.id, &PageQuery::default()).await?;
		Outcome::Ok(connections.items.into_iter().next().ok_or("no connection")?.delivery_state)
	};
	until("a failure", 15, async || Ok((connection().await? == DeliveryState::Retrying).then_some(()))).await?;
	assert!(inbox(&office.person).await?.is_empty());
	let key = format!("{}/{}", office.workspace.id, office.runtime_id);
	let told = |line: &String| line.contains("a push was not accepted") && line.contains(&key) && line.contains("500");
	assert!(guild.log().iter().any(told), "whoever runs Guild finds in the log which receiver fails");
	// As if it had failed for more than a day.
	guild.edit("connections", &key, |doc| doc["failing_since_ms"] = 1.into()).await?;
	until("the entry", 30, async || Ok((!inbox(&office.person).await?.is_empty()).then_some(()))).await?;
	assert_eq!(reasons(&office.person).await?, [(InboxReason::DeliverySuspended, InboxState::Unread)]);
	assert_eq!(connection().await?, DeliveryState::Suspended);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn admins_read_who_changed_access() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let wanted = |role| PutMember::new("Bob", role);
	alice.put_member(id, "bob", &wanted(Role::Member)).await?;
	let bob = client(&guild.url, "dev-person-bob");
	assert_eq!(code(bob.put_member(id, "carol", &wanted(Role::Owner)).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(bob.list_audit(id, &PageQuery::default()).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(office.worker(0).list_audit(id, &PageQuery::default()).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(office.runtime.list_operator_audit(&PageQuery::default()).await), Some(ErrorCode::Forbidden));

	// Of a change to work, only its limits are access.
	let item = office.assign(0).await?;
	let title = UpdateWorkItem { title: Some("New".into()), ..Default::default() };
	let item = alice.update_work_item(id, &item.id, item.revision, &title, &random()).await?;
	let limits = UpdateLimits { max_children: Some(Some(3)), ..Default::default() };
	let limits = UpdateWorkItem { limits: Some(limits), ..Default::default() };
	alice.update_work_item(id, &item.id, item.revision, &limits, &random()).await?;

	let first = alice.list_audit(id, &PageQuery { limit: Some(2), cursor: None }).await?;
	let brief = |record: &AuditRecord| (record.subject.clone(), record.operation.clone(), record.outcome);
	assert_eq!(brief(&first.items[0]), ("alice".into(), "updateWorkItem".into(), AuditOutcome::Allowed));
	assert_eq!(
		(&first.items[0].fields, first.items[0].target.as_str()),
		(&vec!["limits".to_owned()], item.id.as_str())
	);
	assert_eq!(brief(&first.items[1]), ("bob".into(), "putMember".into(), AuditOutcome::Denied));
	let next = alice.list_audit(id, &PageQuery { limit: Some(200), cursor: first.next_cursor }).await?;
	assert_eq!(brief(&next.items[0]), ("alice".into(), "putMember".into(), AuditOutcome::Allowed));
	assert!(next.items.iter().all(|record| record.operation != "updateWorkItem"));

	let outside = alice.list_operator_audit(&PageQuery::default()).await?.items;
	assert!(outside.iter().all(|record| record.operation != "putMember"), "{outside:?}");
	guild.clean().await
}

/// Requests that arrive close together can be stored in any order.
#[tokio::test(flavor = "multi_thread")]
async fn audit_records_are_in_the_order_of_their_times() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let member = PutMember::new("Someone", Role::Viewer);
	// They come at once, and the last ones can wait for longer than Guild lets them.
	let add = async |n: usize| loop {
		match alice.put_member(id, &format!("someone-{n}"), &member).await {
			Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
			done => return done,
		}
	};
	futures_util::future::try_join_all((0..60).map(add)).await?;
	let records = alice.list_audit(id, &PageQuery { limit: Some(200), cursor: None }).await?.items;
	assert!(records.len() > 60, "{}", records.len());
	let times: Vec<_> = records.iter().map(|record| record.at.0).collect();
	assert!(times.is_sorted_by(|newer, older| newer >= older), "{times:?}");
	guild.clean().await
}

/// The operation, the changed fields, the outcome and the target of a record.
type Said = (String, Vec<String>, AuditOutcome, String);

#[tokio::test(flavor = "multi_thread")]
async fn the_audit_names_what_changed_and_what_was_refused() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let (id, alice, runtime) = (&office.workspace.id, &office.person, &office.runtime);
	let newest = async |count: usize| -> Outcome<Vec<Said>> {
		let page = alice.list_audit(id, &PageQuery { limit: Some(count as u32), cursor: None }).await?;
		let brief = |r: AuditRecord| (r.operation, r.fields, r.outcome, r.target);
		Ok(page.items.into_iter().map(brief).rev().collect())
	};
	let said = |operation: &str, fields: &[&str], target: &str| {
		let fields = fields.iter().map(|field| (*field).to_owned()).collect::<Vec<_>>();
		(operation.to_owned(), fields, AuditOutcome::Allowed, target.to_owned())
	};
	let refused =
		|operation: &str, target: &str| (operation.to_owned(), vec![], AuditOutcome::Denied, target.to_owned());

	let bob = |role| PutMember::new("Bob", role);
	alice.put_member(id, "bob", &bob(Role::Member)).await?;
	alice.put_member(id, "bob", &bob(Role::Viewer)).await?;
	alice.put_member(id, "bob", &bob(Role::Viewer)).await?;
	alice.remove_member(id, "bob").await?;
	assert_eq!(
		newest(4).await?,
		[
			said("putMember", &["active", "display_name", "role"], "bob"),
			said("putMember", &["role"], "bob"),
			said("putMember", &[], "bob"),
			said("removeMember", &["active"], "bob"),
		]
	);

	let agent: PutAgent = serde_json::from_value(serde_json::json!({
		"name": "Anna's helper", "owner": { "type": "person", "id": "alice" }, "access": "owner",
	}))?;
	let made = runtime.put_agent(id, &office.runtime_id, "anna@example.com", &agent).await?;
	let other = PutAgent { access: Some(AgentAccess::Workspace), ..agent.clone() };
	runtime.put_agent(id, &office.runtime_id, "anna@example.com", &other).await?;
	let stranger = PutAgent { owner: NewAgentOwner::Person("nobody".into()), ..agent.clone() };
	runtime.put_agent(id, &office.runtime_id, "anna@example.com", &stranger).await.unwrap_err();
	assert_eq!(
		newest(3).await?,
		[
			said("putAgent", &["name", "owner", "access", "state"], made.id.as_str()),
			said("putAgent", &["access"], made.id.as_str()),
			refused("putAgent", office.runtime_id.as_str()),
		]
	);

	let fewer = PutConnection::new(vec![Scope::WorkspaceRead, Scope::AgentsManage]);
	alice.put_connection(id, &office.runtime_id, &fewer).await?;
	let everything = SeekConnection { acknowledged: Sequence::new(999_999).unwrap() };
	runtime.seek_connection(id, &office.runtime_id, &everything, &random()).await.unwrap_err();
	let item = office.assign(0).await?;
	let limits = UpdateLimits { max_children: Some(Some(3)), ..Default::default() };
	let limits = UpdateWorkItem { limits: Some(limits), ..Default::default() };
	alice.update_work_item(id, &item.id, Revision(99), &limits, &random()).await.unwrap_err();
	let title = UpdateWorkItem { title: Some("New".into()), ..Default::default() };
	alice.update_work_item(id, &item.id, Revision(99), &title, &random()).await.unwrap_err();
	assert_eq!(
		newest(3).await?,
		[
			said("putConnection", &["scopes"], office.runtime_id.as_str()),
			refused("seekConnection", office.runtime_id.as_str()),
			refused("updateWorkItem", item.id.as_str()),
		]
	);

	// Someone who has no place here writes nothing here.
	let before = newest(200).await?.len();
	let eve = client(&guild.url, "dev-person-eve");
	assert_eq!(code(eve.put_member(id, "eve", &bob(Role::Owner)).await), Some(ErrorCode::NotFound));
	client(&guild.url, "dev-service-eve").put_member(id, "eve", &bob(Role::Owner)).await.unwrap_err();
	// Also not with a request that is refused for its form, before or after Guild looks at who sends it.
	let (http, base) = (reqwest::Client::new(), format!("{}/v1/workspaces/{id}", guild.url));
	let member = (reqwest::Method::PUT, format!("{base}/members/eve"));
	let work = (reqwest::Method::PATCH, format!("{base}/work-items/{}", item.id));
	let large = format!(r#"{{"limits":{{}},"extensions":{{"a.b/c":"{}"}}}}"#, "x".repeat(20_000));
	let mut codes = vec![];
	for ((method, url), headers, body) in [
		(&member, vec![], "{}"),
		(&member, vec![("acting-as", "nobody")], "{}"),
		(&work, vec![("if-match", "\"1\"")], r#"{"limits":3}"#),
		(&work, vec![("if-match", "\"1\"")], large.as_str()),
		(&work, vec![("if-match", "wrong")], r#"{"limits":{}}"#),
		(&work, vec![], r#"{"limits":{}}"#),
	] {
		let request = http.request(method.clone(), url).bearer_auth("dev-person-eve").body(body.to_owned());
		let request = request.header("content-type", "application/json").header("idempotency-key", random());
		let request = headers.into_iter().fold(request, |request, (name, value)| request.header(name, value));
		let problem: serde_json::Value = serde_json::from_str(&request.send().await?.text().await?)?;
		codes.push(problem["code"].as_str().unwrap_or_default().to_owned());
	}
	assert_eq!(
		codes,
		["not_found", "invalid_request", "invalid_request", "payload_too_large", "not_found", "not_found"]
	);
	assert_eq!(newest(200).await?.len(), before);
	// The one who was removed has one, as far as the record goes.
	client(&guild.url, "dev-person-bob").put_member(id, "bob", &bob(Role::Owner)).await.unwrap_err();
	assert_eq!(newest(1).await?, [refused("putMember", "bob")]);
	guild.clean().await
}
