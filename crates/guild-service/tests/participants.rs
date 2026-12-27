//! Agents that take part in the conversation on a work item without holding it.

mod support;

use guild_client::{
	Client, Error, Events,
	contract::{
		ask::*,
		common::*,
		error::{Conflict, ErrorCode},
		event::{CommentAdded, EventBody},
		ids::DepartmentId,
		lifecycle::Status,
		operation::{EventQuery, StreamQuery},
		org::*,
		runtime::*,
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

fn why(refused: &Error) -> Option<&Conflict> {
	match refused {
		Error::Refused(refusal) => refusal.problem.conflict.as_ref(),
		_ => None,
	}
}

async fn say(who: &Client, item: &WorkItem, text: &str) -> Result<Comment, Error> {
	let body = CreateComment { text: text.into(), reply_to: None, mentions: vec![] };
	who.create_comment(&item.workspace_id, &item.id, &body, &random()).await
}

async fn sees(who: &Client, item: &WorkItem) -> Result<WorkItem, Error> {
	who.get_work_item(&item.workspace_id, item.id.as_str()).await
}

/// What it finds in the list of all work.
async fn lists(who: &Client, item: &WorkItem) -> Outcome<bool> {
	let found = who.list_work_items(&item.workspace_id, &WorkItemQuery::default()).await?.items;
	Ok(found.iter().any(|one| one.id == item.id))
}

impl Office {
	fn named(&self, agent: usize) -> Participant {
		Participant::Agent(self.agents[agent].id.clone())
	}

	async fn name(&self, item: &WorkItem, agent: usize) -> Result<WorkItem, Error> {
		self.person.put_participant(&self.workspace.id, &item.id, self.agents[agent].id.as_str()).await
	}

	/// Registers the agent again, as one that only gives work.
	async fn gives_only(&self, agent: usize, state: AgentState, access: AgentAccess) -> Result<Agent, Error> {
		let wanted = PutAgent {
			name: format!("worker {agent}"),
			description: String::new(),
			model: None,
			owner: NewAgentOwner::Person("alice".into()),
			access: Some(access),
			state: Some(state),
			takes_work: Some(false),
			scopes: None,
			max_concurrent_runs: None,
			capabilities: vec![],
			supports: vec![],
			skills: vec![],
			resources: vec![],
			extensions: Default::default(),
		};
		let external_id = &self.agents[agent].external_id;
		self.runtime.put_agent(&self.workspace.id, &self.runtime_id, external_id, &wanted).await
	}

	async fn department(&self, leader: Leader, agents: &[usize]) -> Outcome<Department> {
		let wanted = CreateDepartment {
			name: "Research".into(),
			description: String::new(),
			instructions: String::new(),
			leader,
			members: agents.iter().map(|n| Party::Agent(self.agents[*n].id.clone())).collect(),
			routing: Routing::Open,
			max_concurrent_runs: None,
			limits: Limits::default(),
			external_id: None,
			extensions: Default::default(),
		};
		Ok(self.person.create_department(&self.workspace.id, &wanted, &random()).await?)
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_named_agent_reads_and_comments_without_a_run() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let guest = office.worker(1);
	assert_eq!(code(sees(&guest, &item).await), Some(ErrorCode::NotFound));
	assert_eq!(code(say(&guest, &item, "Hi").await), Some(ErrorCode::NotFound));
	assert!(!lists(&guest, &item).await?);

	let named = office.name(&item, 1).await?;
	assert_eq!(named.participants, [office.named(1)]);
	assert_eq!(sees(&guest, &item).await?.participants, named.participants);
	assert!(lists(&guest, &item).await?);
	let said = say(&guest, &item, "I know that file").await?;
	assert_eq!(said.author, Actor::Agent(office.agents[1].id.clone()));
	// The holder finds it in the briefing.
	let briefing = office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await?;
	assert_eq!(briefing.comments, std::slice::from_ref(&said));

	// The same call again changes nothing, and the others stay outside.
	let before = sees(&guest, &item).await?;
	assert_eq!(office.name(&item, 1).await?.revision, before.revision);
	assert_eq!(code(sees(&office.worker(2), &item).await), Some(ErrorCode::NotFound));
	let by_name = WorkItemQuery { involves_id: Some(office.agents[1].id.to_string()), ..Default::default() };
	assert_eq!(office.person.list_work_items(id, &by_name).await?.items.len(), 1);

	let out = office.person.remove_participant(id, &item.id, office.agents[1].id.as_str()).await?;
	assert!(out.participants.is_empty());
	let again = office.person.remove_participant(id, &item.id, office.agents[1].id.as_str()).await?;
	assert_eq!(again.revision, out.revision);
	assert_eq!(code(sees(&guest, &item).await), Some(ErrorCode::NotFound));
	assert_eq!(code(say(&guest, &item, "Hi").await), Some(ErrorCode::NotFound));
	let comments = office.person.list_comments(id, &item.id, &CommentQuery::default()).await?.items;
	assert_eq!(comments, [said]);
	let events = office.person.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	let changes = events.iter().filter(
		|event| matches!(&event.body, EventBody::WorkItemUpdated(changed) if changed.fields == ["participants"]),
	);
	assert_eq!(changes.count(), 2);
	check_records(&guild).await?;
	guild.clean().await
}

/// What the next comment on the stream is. Other events come between.
async fn hears(stream: &mut Events) -> Outcome<CommentAdded> {
	loop {
		match next(stream, 20).await?.ok_or("the stream ended")?.body {
			EventBody::CommentCreated(comment) => return Ok(comment),
			_ => continue,
		}
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn two_open_sessions_talk_and_start_nobody() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let id = &office.workspace.id;
	let task = CreateWorkItem { participants: vec![office.named(1), office.named(2)], ..office.task(0) };
	let item = office.person.create_work_item(id, &task, &random()).await?;
	let talkers = [office.worker(1), office.worker(2)];
	let mut streams = vec![];
	for talker in &talkers {
		streams.push(talker.stream_events(id, &StreamQuery::default()).await?);
	}
	for turn in 0..6 {
		let said = say(&talkers[turn % 2], &item, &format!("Turn {turn}")).await?;
		for stream in &mut streams {
			assert_eq!(hears(stream).await?.id, said.id);
		}
	}
	// It was a talk. Nobody has something to do because of it.
	let item = sees(&office.person, &item).await?;
	assert_eq!((item.status, item.run_id, item.attempts), (Status::Queued, None, 0));
	assert!(office.person.list_asks(id, &AskQuery::default()).await?.items.is_empty());
	for talker in &talkers {
		let offered = WorkItemQuery { claimable: Some(true), ..Default::default() };
		assert!(talker.list_work_items(id, &offered).await?.items.is_empty());
	}
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_originator_an_admin_or_the_leader_says_who_takes_part() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 4).await?;
	let id = &office.workspace.id;
	for (who, role) in [("bob", Role::Admin), ("carol", Role::Member)] {
		office.person.put_member(id, who, &PutMember::new(who, role)).await?;
	}
	let leader = Party::Agent(office.agents[1].id.clone());
	let research = office.department(leads(&leader), &[1, 2]).await?;
	let task = CreateWorkItem { department_id: Some(research.id.clone()), ..office.task(0) };
	let item = office.person.create_work_item(id, &task, &random()).await?;
	let guest = office.agents[3].id.as_str();
	let put = async |who: &Client, whom: &str| who.put_participant(id, &item.id, whom).await;
	let [bob, carol] = ["bob", "carol"].map(|who| client(&guild.url, &format!("dev-person-{who}")));

	assert_eq!(code(put(&carol, guest).await), Some(ErrorCode::Forbidden));
	// An admin too names only an agent that they may use.
	assert_eq!(code(put(&bob, guest).await), Some(ErrorCode::Forbidden));
	office.gives_only(3, AgentState::Active, AgentAccess::Workspace).await?;
	assert_eq!(put(&bob, guest).await?.participants, [office.named(3)]);
	bob.remove_participant(id, &item.id, guest).await?;
	assert_eq!(put(&office.worker(1), guest).await?.participants, [office.named(3)]);
	assert_eq!(code(put(&office.worker(1), office.agents[1].id.as_str()).await), Some(ErrorCode::Forbidden));
	// One that takes part names nobody, and neither does the holder.
	assert_eq!(code(put(&office.worker(3), office.agents[2].id.as_str()).await), Some(ErrorCode::PreconditionRequired));
	let held = office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await?;
	let holder = office.worker(0).during(&guild_client::Held::from(&held));
	assert_eq!(code(put(&holder, office.agents[2].id.as_str()).await), Some(ErrorCode::Forbidden));
	// The holder of the parent plans the part. It still does not open the talk on it to others.
	let part = CreateWorkItem { parent_id: Some(item.id.clone()), ..office.task(2) };
	let part = holder.create_work_item(id, &part, &random()).await?;
	let refused = holder.put_participant(id, &part.id, guest).await;
	assert_eq!(code(refused), Some(ErrorCode::Forbidden));
	let refused = office.runtime.as_runtime(&office.runtime_id).put_participant(id, &item.id, guest).await;
	assert_eq!(code(refused), Some(ErrorCode::Forbidden));

	for unknown in ["agt_01hzzzzzzzzzzzzzzzzzzzzzzz", "nobody"] {
		assert_eq!(code(put(&office.person, unknown).await), Some(ErrorCode::InvalidRequest));
	}
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn new_work_can_name_who_takes_part() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 4).await?;
	let id = &office.workspace.id;
	let leader = Party::Agent(office.agents[1].id.clone());
	let research = office.department(leads(&leader), &[1, 2]).await?;
	let root = office.assign(1).await?;
	let held = office.worker(1).claim_work_item(id, &root.id, &claim(None), &random()).await?;
	let holder = office.worker(1).during(&guild_client::Held::from(&held));
	let part = |department: Option<&DepartmentId>, agent: usize| CreateWorkItem {
		parent_id: Some(root.id.clone()),
		department_id: department.cloned(),
		participants: vec![office.named(agent)],
		..office.task(2)
	};
	let made = holder.create_work_item(id, &part(Some(&research.id), 3), &random()).await?;
	assert_eq!(made.participants, [office.named(3)]);
	say(&office.worker(3), &made, "Hi").await?;
	for refused in [part(None, 3), part(Some(&research.id), 1)] {
		assert_eq!(code(holder.create_work_item(id, &refused, &random()).await), Some(ErrorCode::Forbidden));
	}
	let twice = CreateWorkItem { participants: vec![office.named(3); 2], ..office.task(0) };
	let many = CreateWorkItem { participants: vec![office.named(3); 21], ..office.task(0) };
	// A kind that only a later version has.
	let new = CreateWorkItem { participants: vec![Participant::Unknown], ..office.task(0) };
	for wrong in [twice, many, new] {
		let refused = office.person.create_work_item(id, &wrong, &random()).await;
		assert_eq!(code(refused), Some(ErrorCode::InvalidRequest));
	}
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_department_stands_for_the_agents_it_has_now() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 4).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let leader = Party::Agent(office.agents[2].id.clone());
	let research = office.department(leads(&leader), &[1, 2]).await?;
	let named = office.person.put_participant(id, &item.id, research.id.as_str()).await?;
	assert_eq!(named.participants, [Participant::Department(research.id.clone())]);
	let mut stream = office.worker(2).stream_events(id, &StreamQuery::default()).await?;
	let said = say(&office.worker(1), &item, "Hi").await?;
	assert_eq!(hears(&mut stream).await?.id, said.id);
	assert!(lists(&office.worker(2), &item).await?);
	assert_eq!(code(say(&office.worker(3), &item, "Hi").await), Some(ErrorCode::NotFound));

	let members = |agents: &[usize]| UpdateDepartment {
		members: Some(agents.iter().map(|n| Party::Agent(office.agents[*n].id.clone())).collect()),
		..Default::default()
	};
	let changed =
		office.person.update_department(id, &research.id, research.revision, &members(&[2, 3]), &random()).await?;
	assert_eq!(code(say(&office.worker(1), &item, "Hi").await), Some(ErrorCode::NotFound));
	assert!(!lists(&office.worker(1), &item).await?);
	say(&office.worker(3), &item, "I am new here").await?;

	let archive = UpdateDepartment { state: Some(Lifecycle::Archived), ..Default::default() };
	office.person.update_department(id, &research.id, changed.revision, &archive, &random()).await?;
	assert_eq!(code(say(&office.worker(3), &item, "Hi").await), Some(ErrorCode::NotFound));
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_talks_who_is_off_or_on_closed_work() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 3).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let guest = office.worker(1);
	office.name(&item, 1).await?;
	let status = |refused: Result<Comment, Error>| {
		let refused = refused.expect_err("it must be refused");
		(refused.code(), why(&refused).and_then(|conflict| conflict.status.clone()))
	};
	let paused = (Some(ErrorCode::InvalidState), Some("paused".to_owned()));
	let turn = async |enabled| {
		let now = office.person.get_agent(id, &office.agents[1].id, &Default::default()).await?.revision;
		office.person.update_agent(id, &office.agents[1].id, now, &UpdateAgent { enabled }, &random()).await
	};
	turn(false).await?;
	assert_eq!(status(say(&guest, &item, "Hi").await), paused);
	// It can still read, as before.
	sees(&guest, &item).await?;
	turn(true).await?;
	say(&guest, &item, "Hi").await?;

	// One that only gives work can talk like any other.
	let registered = async |state, access| office.gives_only(1, state, access).await;
	registered(AgentState::Paused, AgentAccess::Owner).await?;
	assert_eq!(status(say(&guest, &item, "Hi").await), paused);
	registered(AgentState::Active, AgentAccess::Owner).await?;
	say(&guest, &item, "Hi").await?;

	// `access` counts as for a question: Bob's work is not for an agent that is only for Alice.
	office.person.put_member(id, "bob", &PutMember::new("bob", Role::Admin)).await?;
	let bob = client(&guild.url, "dev-person-bob");
	let his = CreateWorkItem { assignee: None, ..office.task(0) };
	let his = bob.create_work_item(id, &his, &random()).await?;
	let named = async || bob.put_participant(id, &his.id, office.agents[1].id.as_str()).await;
	assert_eq!(code(named().await), Some(ErrorCode::Forbidden));
	registered(AgentState::Active, AgentAccess::Workspace).await?;
	named().await?;
	say(&guest, &his, "Hi").await?;
	registered(AgentState::Active, AgentAccess::Owner).await?;
	assert_eq!(code(say(&guest, &his, "Hi").await), Some(ErrorCode::Forbidden));

	let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
	office.person.close_work_item(id, &item.id, &close, &random()).await?;
	let closed = (Some(ErrorCode::InvalidState), Some("canceled".to_owned()));
	assert_eq!(status(say(&guest, &item, "Hi").await), closed);
	assert_eq!(code(office.name(&item, 2).await), Some(ErrorCode::InvalidState));
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_goes_on_after_its_answer_only_if_it_takes_part() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let expert = office.worker(1);
	let to = Party::Agent(office.agents[1].id.clone());
	let question = CreateAsk {
		to,
		text: "Which port?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = office.person.create_ask(id, &item.id, &question, &random()).await?;
	say(&expert, &item, "I look").await?;
	let answer = AnswerAsk { answer: Answer::Question { text: "443".into() }, usage: None };
	expert.answer_ask(id, &ask.id, &answer, &random()).await?;
	assert_eq!(code(say(&expert, &item, "And 80").await), Some(ErrorCode::PreconditionRequired));
	office.name(&item, 1).await?;
	say(&expert, &item, "And 80").await?;
	check_records(&guild).await?;
	guild.clean().await
}

/// The moment from which it has room again, and whose limit it is.
fn full_hour(refused: &Error) -> Outcome<(Timestamp, UsedUpLimit)> {
	assert_eq!(refused.code(), Some(ErrorCode::LimitReached));
	let Error::Refused(refusal) = refused else { return Err(refused.to_string().into()) };
	assert_eq!(refusal.problem.limit, Some(StopReason::CommentsPerHour));
	let conflict = why(refused).ok_or("no conflict")?;
	let used_up = conflict.used_up_limit.clone().ok_or("no limit")?;
	assert_eq!(used_up.resets_at, conflict.resets_at);
	Ok((conflict.resets_at.ok_or("no moment")?, used_up))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_talk_has_so_much_room_in_an_hour() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 5).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	for agent in 1..5 {
		office.name(&item, agent).await?;
	}
	let begin = jiff::Timestamp::now();
	// Both replicas count together, however many come at once.
	let flood = async |agent: usize, count: usize| {
		let all = few_at_a_time((0..count).map(async |n| {
			Ok::<_, Error>(match patiently(async || say(&office.worker(agent), &item, &n.to_string()).await).await {
				Ok(_) => None,
				Err(refused) => Some(refused.to_string()),
			})
		}));
		all.await.map(|all| all.into_iter().filter(Option::is_none).count())
	};
	assert_eq!(flood(1, 66).await?, 60);
	let refused = say(&office.worker(1), &item, "One more").await.expect_err("its hour is full");
	let (resets_at, limit) = full_hour(&refused)?;
	let hour = jiff::SignedDuration::from_hours(1);
	assert!(resets_at.0 >= begin + hour && resets_at.0 <= jiff::Timestamp::now() + hour, "{resets_at:?}");
	assert_eq!((limit.limit, limit.used), (60, Some(60)));
	assert_eq!((limit.agent_id, limit.work_item_id), (Some(office.agents[1].id.clone()), Some(item.id.clone())));

	// The others have room of their own, until there is none for all of them.
	assert_eq!(flood(2, 60).await?, 60);
	assert_eq!(flood(3, 60).await?, 60);
	assert_eq!(flood(4, 24).await?, 20);
	let refused = say(&office.worker(4), &item, "One more").await.expect_err("the hour of all is full");
	let (_, limit) = full_hour(&refused)?;
	assert_eq!((limit.limit, limit.used, limit.agent_id), (200, Some(200), None));
	// Neither the holder nor a person is held up, nor another work item.
	let held = office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await?;
	let holder = office.worker(0).during(&guild_client::Held::from(&held));
	say(&holder, &item, "I read all of it").await?;
	say(&office.person, &item, "So do I").await?;
	let other = office.assign(0).await?;
	office.name(&other, 1).await?;
	say(&office.worker(1), &other, "Hi").await?;

	let an_hour_ago = |doc: &mut serde_json::Value| {
		let said = &mut doc["said"];
		let shift = |hour: &mut serde_json::Value| {
			hour["since_ms"] = (hour["since_ms"].as_i64().expect("a moment") - 3_600_000).into();
		};
		shift(&mut said["together"]);
		said["each"].as_object_mut().expect("an object").values_mut().for_each(shift);
	};
	guild.edit("work_items", &format!("{id}/{}", item.id), an_hour_ago).await?;
	say(&office.worker(1), &item, "There is room again").await?;
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_work_item_has_at_most_twenty() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 22).await?;
	let id = &office.workspace.id;
	let first = (1..21).map(|n| office.named(n)).collect();
	let task = CreateWorkItem { participants: first, ..office.task(0) };
	let item = office.person.create_work_item(id, &task, &random()).await?;
	let refused = office.name(&item, 21).await;
	full(refused, StopReason::ParticipantsPerWorkItem);
	office.name(&item, 20).await?;
	office.person.remove_participant(id, &item.id, office.agents[1].id.as_str()).await?;
	office.name(&item, 21).await?;
	guild.clean().await
}
