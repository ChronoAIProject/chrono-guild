//! Agents that take part in the conversation on a work item without holding it.

mod support;

use guild_client::{
	Client, Error, Events,
	contract::{
		ask::*,
		common::*,
		error::{Conflict, ErrorCode},
		event::{CommentAdded, EventBody},
		ids::{AgentId, DepartmentId, MemberId},
		lifecycle::Status,
		operation::{EventQuery, StreamQuery},
		org::*,
		runtime::*,
		work::*,
	},
};
use serde_json::json;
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
	let body = CreateComment { text: text.into(), reply_to: None, mentions: vec![], mentioned_agents: vec![] };
	who.create_comment(&item.workspace_id, &item.id, &body, &random()).await
}

fn naming(agents: Vec<AgentId>, members: Vec<MemberId>) -> CreateComment {
	CreateComment { text: "Look at this".into(), reply_to: None, mentions: members, mentioned_agents: agents }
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
			roles: vec![],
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

/// Issue #286.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_that_names_an_agent_is_found_by_it_and_starts_nobody() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 3).await?;
	let id = &office.workspace.id;
	let task = CreateWorkItem { participants: vec![office.named(1), office.named(2)], ..office.task(0) };
	let item = office.person.create_work_item(id, &task, &random()).await?;
	let [first, second] = [1, 2].map(|n| office.agents[n].id.clone());
	let [ann, ben] = [office.worker(1), office.worker(2)];
	let comments = Some("comment.created".to_owned());
	let mine = StreamQuery { agent_id: Some(first.clone()), kind: comments.clone(), ..Default::default() };
	let mut stream = ann.stream_events(id, &mine).await?;
	let since = office.person.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.through;

	// The agent learns from Guild who its owner is.
	let AgentOwner::Member(owner) = ann.get_agent(id, &first, &Default::default()).await?.owner else { panic!() };
	let post = async |who: &Client, body: CreateComment| who.create_comment(id, &item.id, &body, &random()).await;
	let plain = say(&office.person, &item, "For everyone").await?;
	assert_eq!(serde_json::to_value(&plain)?.get("mentioned_agents"), None);
	let for_first = post(&office.person, naming(vec![first.clone(); 2], vec![])).await?;
	assert_eq!(for_first.mentioned_agents, std::slice::from_ref(&first));
	let for_owner = post(&ben, naming(vec![], vec![owner.clone()])).await?;
	let for_all = post(&ben, naming(vec![first.clone(), second.clone()], vec![owner.clone()])).await?;

	for expected in [&for_first, &for_all] {
		let heard = hears(&mut stream).await?;
		assert_eq!((&heard.id, &heard.mentioned_agents), (&expected.id, &expected.mentioned_agents));
	}
	// Both replicas find the same. What an agent wrote itself is there too, as always with this filter.
	let find = async |who: &Client, agent: Option<&AgentId>| {
		let query =
			EventQuery { after: Some(since), agent_id: agent.cloned(), kind: comments.clone(), ..Default::default() };
		let found = who.list_events(id, &query).await?.items.into_iter().map(|event| match event.body {
			EventBody::CommentCreated(comment) => comment,
			other => panic!("{other:?}"),
		});
		Outcome::Ok(found.collect::<Vec<_>>())
	};
	let ids = |found: &[CommentAdded]| found.iter().map(|comment| comment.id.clone()).collect::<Vec<_>>();
	for _ in 0..2 {
		assert_eq!(ids(&find(&ann, Some(&first)).await?), [for_first.id.clone(), for_all.id.clone()]);
		assert_eq!(ids(&find(&ben, Some(&second)).await?), [for_owner.id.clone(), for_all.id.clone()]);
		// What names its owner, it finds among all comments, without the text of one.
		let mut all = find(&ann, None).await?;
		assert_eq!(all.len(), 4);
		all.retain(|comment| comment.mentions.contains(&owner));
		assert_eq!(ids(&all), [for_owner.id.clone(), for_all.id.clone()]);
	}
	assert_eq!(ann.get_comment(id, &item.id, &for_first.id).await?, for_first);

	// Only the person has an inbox, and nobody has something to do because of it.
	let entries = office.person.list_inbox(&Default::default()).await?.items;
	assert_eq!(
		entries.into_iter().rev().map(|entry| entry.comment_id).collect::<Vec<_>>(),
		[Some(for_owner.id), Some(for_all.id)]
	);
	let after = sees(&office.person, &item).await?;
	assert_eq!((after.revision, after.status, after.run_id), (item.revision, Status::Queued, None));
	assert!(office.person.list_asks(id, &AskQuery::default()).await?.items.is_empty());
	for talker in [&ann, &ben] {
		let offered = WorkItemQuery { claimable: Some(true), ..Default::default() };
		assert!(talker.list_work_items(id, &offered).await?.items.is_empty());
	}
	check_records(&guild).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_agent_that_can_read_the_work_is_named() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 4).await?;
	let id = &office.workspace.id;
	let item = office.assign(0).await?;
	let post = async |body: CreateComment| office.person.create_comment(id, &item.id, &body, &random()).await;
	let name = async |agent: &AgentId| post(naming(vec![agent.clone()], vec![])).await.map(drop);
	let of = |n: usize| &office.agents[n].id;
	let no = async |agent: &AgentId| {
		let refused = name(agent).await.expect_err("it must be refused");
		assert_eq!(refused.code(), Some(ErrorCode::InvalidRequest));
		let Error::Refused(refusal) = refused else { panic!() };
		assert_eq!(refusal.problem.errors[0].field, "/mentioned_agents/0");
		refusal.problem.errors[0].message.clone()
	};

	// The answer is the same for one that has no part in it, for one of another workspace and for one that is not there.
	let other = open(&guild, 1).await?;
	let outside = no(of(1)).await;
	for stranger in [&other.agents[0].id, &"agt_01hzzzzzzzzzzzzzzzzzzzzzzz".to_owned().try_into()?] {
		assert_eq!(no(stranger).await, outside);
	}
	name(of(0)).await?;
	office.name(&item, 1).await?;
	name(of(1)).await?;
	// One that is off can still read, and one that is archived cannot.
	office.gives_only(1, AgentState::Paused, AgentAccess::Owner).await?;
	name(of(1)).await?;
	office.gives_only(1, AgentState::Archived, AgentAccess::Owner).await?;
	assert_eq!(no(of(1)).await, outside);

	// The coordinator reads everything while it is that, and so do the agents of a runtime with `workspace_read`.
	let appoint = async |agent: Option<&AgentId>| {
		let now = office.person.get_workspace(id).await?.revision;
		let coordinator = Some(agent.cloned());
		let wanted = UpdateWorkspace { coordinator, coordinator_reads_all: agent.is_some(), ..Default::default() };
		office.person.update_workspace(id, now, &wanted, &random()).await
	};
	appoint(Some(of(2))).await?;
	name(of(2)).await?;
	appoint(None).await?;
	assert_eq!(no(of(2)).await, outside);
	let connect = async |scopes: &[Scope]| {
		office.person.put_connection(id, &office.runtime_id, &PutConnection::new(scopes.to_vec())).await
	};
	connect(&[Scope::AgentsManage, Scope::WorkPerform, Scope::WorkspaceRead]).await?;
	name(of(2)).await?;
	connect(&[Scope::AgentsManage]).await?;
	assert_eq!(no(of(0)).await, outside);
	connect(&[Scope::AgentsManage, Scope::WorkPerform]).await?;

	// The agent of somebody who may not work here any more can do nothing.
	let put_bob = async |role| office.person.put_member(id, "bob", &PutMember::new("Bob", role)).await;
	put_bob(Role::Member).await?;
	let session = json!({ "name": "Session", "owner": NewAgentOwner::Person("bob".into()), "access": "workspace" });
	let bobs = CreateAgent { agent: serde_json::from_value(session)?, key_id: random() };
	let bobs = client(&guild.url, "dev-person-bob").create_agent(id, &bobs, &random()).await?.id;
	office.person.put_participant(id, &item.id, bobs.as_str()).await?;
	name(&bobs).await?;
	put_bob(Role::Viewer).await?;
	assert_eq!(no(&bobs).await, outside);

	// People and agents share the room for names.
	let alice = office.person.get_me().await?.memberships[0].member_id.clone();
	post(naming(vec![of(0).clone(); 10], vec![alice.clone(); 10])).await?;
	post(naming(vec![], vec![alice.clone(); 20])).await?;
	for (agents, members) in [(11, 10), (1, 20), (21, 0)] {
		let many = naming(vec![of(0).clone(); agents], vec![alice.clone(); members]);
		assert_eq!(code(post(many).await), Some(ErrorCode::InvalidRequest));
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
	let answer = AnswerAsk { answer: Answer::Question { text: "443".into(), note: None }, usage: None };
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
