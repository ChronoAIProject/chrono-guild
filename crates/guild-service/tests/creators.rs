//! What the agent that created work learns about it, and where a line of new roots ends.

mod support;

use std::collections::BTreeSet;

use futures_util::future::join_all;
use guild_client::{
	Client, Held,
	contract::{
		ask::StopReason,
		common::{Assignee, Limits},
		error::ErrorCode,
		event::{Event, EventBody},
		ids::RuntimeId,
		lifecycle::Status,
		operation::EventQuery,
		request::Received,
		runtime::*,
		work::{Assign, CreateWorkItem, Submission, Submit, WorkItem, WorkItemQuery},
	},
};
use mongodb::bson::doc;
use support::*;

const PLACE: &str = "chat-7f3a";

/// An office whose runtime may create roots.
async fn open(guild: &Guild, delivery: Delivery) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, delivery, 2, 5).await?;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	office.person.put_connection(&office.workspace.id, &office.runtime_id, &scopes).await?;
	Ok(office)
}

/// Another product with one agent. It may read everything in the workspace.
async fn hire_elsewhere(guild: &Guild, office: &Office) -> Outcome<(Client, RuntimeId, Agent)> {
	let runtime = client(&guild.url, "dev-service-other");
	let wanted = CreateRuntime {
		name: "Other".into(),
		principal: Some("other".into()),
		visibility: None,
		delivery: Delivery::Stream,
	};
	let made = office.person.create_runtime(&wanted, &random()).await?.runtime;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkspaceRead]);
	office.person.put_connection(&office.workspace.id, &made.id, &scopes).await?;
	let agent = PutAgent {
		name: "other".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person("alice".into()),
		access: None,
		state: None,
		max_concurrent_runs: None,
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	};
	let agent = runtime.put_agent(&office.workspace.id, &made.id, "o", &agent).await?;
	Ok((runtime, made.id, agent))
}

fn submission() -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

async fn list(reader: &Client, office: &Office) -> Outcome<Vec<WorkItem>> {
	Ok(reader.list_work_items(&office.workspace.id, &WorkItemQuery::default()).await?.items)
}

async fn events(reader: &Client, office: &Office) -> Outcome<Vec<Event>> {
	let query = EventQuery { limit: Some(200), ..Default::default() };
	Ok(reader.list_events(&office.workspace.id, &query).await?.items)
}

/// The place in each event about a status, with the new status.
fn moves(events: &[Event]) -> Vec<(Status, Option<&str>)> {
	let moved = events.iter().filter_map(|event| match &event.body {
		EventBody::WorkItemMoved(moved) => Some(&moved.work_item),
		_ => None,
	});
	moved.map(|state| (state.status, state.creator_ref.as_deref())).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_runtime_that_named_a_place_gets_it() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, Delivery::Stream).await?;
	let (other, other_id, stranger) = hire_elsewhere(&guild, &office).await?;
	let id = &office.workspace.id;
	let creator = office.worker(0);
	let (whole, neighbour) = (office.runtime.as_runtime(&office.runtime_id), other.as_runtime(&other_id));
	let mut stream = office.runtime.stream_runtime_events(&office.runtime_id).await?;
	let mut theirs = other.stream_runtime_events(&other_id).await?;

	let mut task = office.task(0);
	task.assignee = Some(Assignee::Agent(stranger.id.clone()));
	task.creator_ref = Some(PLACE.into());
	let key = random();
	let made = creator.create_work_item(id, &task, &key).await?;
	assert_eq!(made.creator_ref.as_deref(), Some(PLACE));
	assert_eq!(creator.create_work_item(id, &task, &key).await?, made, "a repeated request gets the same answer");

	let worker = other.as_agent(&stranger.id);
	let briefing = worker.claim_work_item(id, &made.id, &claim(None), &random()).await?;
	assert_eq!(briefing.work_item.creator_ref, None);
	let done = worker.submit_run(&Held::from(&briefing), &submission(), &random()).await?;
	assert_eq!((done.status, done.creator_ref), (Status::Completed, None));

	// The creator holds no run and has no `workspace_read`. It reads its work and hears how it went.
	for reader in [&creator, &whole] {
		assert_eq!(reader.get_work_item(id, made.id.as_str()).await?.creator_ref.as_deref(), Some(PLACE));
		let listed = list(reader, &office).await?;
		assert_eq!(listed.iter().map(|i| i.creator_ref.as_deref()).collect::<Vec<_>>(), [Some(PLACE)]);
		let heard = events(reader, &office).await?;
		assert_eq!(moves(&heard), [(Status::Working, Some(PLACE)), (Status::Completed, Some(PLACE))]);
	}
	let mut heard = vec![];
	while !matches!(moves(&heard).last(), Some((Status::Completed, _))) {
		heard.push(next(&mut stream, 5).await?.ok_or("the stream closed")?);
	}
	assert_eq!(moves(&heard), [(Status::Working, Some(PLACE)), (Status::Completed, Some(PLACE))]);

	// Nobody else does, whatever they may read. An agent next to the creator does not even see the work.
	assert_eq!(
		office.worker(1).get_work_item(id, made.id.as_str()).await.unwrap_err().code(),
		Some(ErrorCode::NotFound)
	);
	for reader in [&office.person, &neighbour, &worker] {
		assert_eq!(reader.get_work_item(id, made.id.as_str()).await?.creator_ref, None);
		let listed = list(reader, &office).await?;
		assert_eq!(listed.iter().map(|i| i.creator_ref.as_deref()).collect::<Vec<_>>(), [None]);
		let heard = events(reader, &office).await?;
		assert!(!serde_json::to_string(&heard)?.contains(PLACE));
		assert_eq!(moves(&heard), [(Status::Working, None), (Status::Completed, None)]);
	}
	let mut heard = vec![];
	while !matches!(moves(&heard).last(), Some((Status::Completed, _))) {
		heard.push(next(&mut theirs, 5).await?.ok_or("the stream closed")?);
	}
	assert!(!serde_json::to_string(&heard)?.contains(PLACE));

	// The agent moves to the other runtime. From then on nobody gets it.
	let key = format!("{id}/{}", office.agents[0].id);
	guild.edit("agents", &key, |agent| agent["agent"]["runtime_id"] = other_id.as_str().into()).await?;
	let field = doc! { "$set": { "i.runtime": [format!("{id}/{other_id}")] } };
	guild.data().await?.collection::<mongodb::bson::Document>("agents").update_one(doc! { "_id": key }, field).await?;
	let moved = other.as_agent(&office.agents[0].id);
	for reader in [&moved, &neighbour] {
		assert_eq!(reader.get_work_item(id, made.id.as_str()).await?.creator_ref, None);
		assert!(
			!serde_json::to_string(&(list(reader, &office).await?, events(reader, &office).await?))?.contains(PLACE)
		);
	}
	assert!(list(&whole, &office).await?.is_empty());
	let scopes = PutConnection::new(vec![Scope::WorkspaceRead]);
	office.person.put_connection(id, &office.runtime_id, &scopes).await?;
	assert_eq!(list(&whole, &office).await?[0].creator_ref, None);
	assert!(!serde_json::to_string(&events(&whole, &office).await?)?.contains(PLACE));
	guild.clean().await
}

/// Without a place the creator hears the same, also when someone else gets the work.
#[tokio::test(flavor = "multi_thread")]
async fn a_creator_hears_of_each_new_assignee_by_push() -> Outcome {
	let guild = Guild::start(2).await?;
	let receiver = Receiver::start().await?;
	let delivery = Delivery::Push { url: receiver.url.clone(), max_batch: None };
	let office = open(&guild, delivery).await?;
	let (_, _, stranger) = hire_elsewhere(&guild, &office).await?;
	let id = &office.workspace.id;
	let mut made = vec![];
	for creator_ref in [None, Some(PLACE.to_owned())] {
		let mut task = office.task(0);
		task.assignee = None;
		task.start = false;
		task.creator_ref = creator_ref.clone();
		let item = office.worker(0).create_work_item(id, &task, &random()).await?;
		let to = Assign { assignee: Some(Assignee::Agent(stranger.id.clone())), note: String::new() };
		office.person.assign_work_item(id, &item.id, &to, &random()).await?;
		made.push((item.id, creator_ref));
	}
	for (item, creator_ref) in made {
		until("the push arrives", 10, async || {
			let attempts = receiver.attempts(&office.secret)?;
			let pushed = attempts.iter().flat_map(|(push, _, _)| &push.events).any(|event| match event {
				Received::Known(event) if let EventBody::WorkItemUpdated(changed) = &event.body => {
					changed.work_item.id == item
						&& changed.work_item.assignee == Some(Assignee::Agent(stranger.id.clone()))
						&& changed.work_item.creator_ref == creator_ref
				}
				_ => false,
			});
			Ok(pushed.then_some(()))
		})
		.await?;
	}
	guild.clean().await
}

fn refused(error: &guild_client::Error) -> (Option<ErrorCode>, Option<StopReason>, String) {
	match error {
		guild_client::Error::Refused(refusal) => {
			let problem = &refusal.problem;
			(Some(problem.code), problem.limit, format!("{}{:?}", problem.detail, problem.errors))
		}
		other => (None, None, other.to_string()),
	}
}

async fn create(caller: &Client, office: &Office, task: &CreateWorkItem) -> Result<WorkItem, guild_client::Error> {
	let key = random();
	loop {
		match caller.create_work_item(&office.workspace.id, task, &key).await {
			Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
			done => return done,
		}
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_that_wake_each_other_through_new_roots_stop() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, Delivery::Stream).await?;
	let creator = office.worker(0);
	let first = create(&creator, &office, &office.task(1)).await?;
	let follow = |followed: &WorkItem| {
		let mut task = office.task(1);
		task.follows_id = Some(followed.id.clone());
		task
	};

	// Some follow the first root and some follow each other. All at once, through both replicas.
	let second = create(&creator, &office, &follow(&first)).await?;
	assert_eq!(second.follows_id.as_ref(), Some(&first.id));
	let tasks = [follow(&first), follow(&second)];
	let tries = (0..40).map(|n| create(&creator, &office, &tasks[n % 2]));
	let (made, refusals): (Vec<_>, Vec<_>) = join_all(tries).await.into_iter().partition(Result::is_ok);
	assert_eq!(made.len(), 24, "25 roots may follow the first one");
	for refusal in refusals {
		let (code, limit, _) = refused(&refusal.unwrap_err());
		assert_eq!((code, limit), (Some(ErrorCode::LimitReached), Some(StopReason::FollowUps)));
	}
	let told = |events: Vec<Event>| {
		let told = events.into_iter().filter_map(|event| match event.body {
			EventBody::LimitReached(limit) => Some((limit.reason, limit.root_id)),
			_ => None,
		});
		told.collect::<Vec<_>>()
	};
	assert_eq!(told(all_events(&office).await?), [(StopReason::FollowUps, Some(first.id.clone()))]);

	// The work goes on, and a new line begins at zero. A lower limit on its first root holds for the line.
	assert!(list(&creator, &office).await?.iter().all(|item| item.status == Status::Queued));
	let mut task = office.task(1);
	task.limits = Limits { max_follow_ups: Some(1), ..Default::default() };
	let small = create(&creator, &office, &task).await?;
	let next = create(&creator, &office, &follow(&small)).await?;
	let refusal = create(&creator, &office, &follow(&next)).await.unwrap_err();
	assert_eq!(refused(&refusal).1, Some(StopReason::FollowUps));

	// People raise the limit, and hear it again when that is used up too.
	let key = format!("{}/{}", office.workspace.id, small.id);
	guild.edit("work_items", &key, |doc| doc["item"]["limits"]["max_follow_ups"] = 2.into()).await?;
	create(&creator, &office, &follow(&next)).await?;
	for most in [None, Some(1), Some(0)] {
		let mut task = follow(&next);
		task.limits.max_follow_ups = most;
		create(&creator, &office, &task).await.unwrap_err();
	}
	let told: Vec<_> = told(all_events(&office).await?).into_iter().filter_map(|(_, root)| root).collect();
	assert_eq!(told, [first.id, small.id.clone(), small.id]);
	guild.clean().await
}

/// More than one slice, as a person.
async fn all_events(office: &Office) -> Outcome<Vec<Event>> {
	let mut query = EventQuery { limit: Some(200), ..Default::default() };
	let mut all = vec![];
	loop {
		let slice = office.person.list_events(&office.workspace.id, &query).await?;
		all.extend(slice.items);
		query.after = Some(slice.through);
		if !slice.more {
			return Ok(all);
		}
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_false_line_tells_nothing() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, Delivery::Stream).await?;
	let creator = office.worker(0);
	let own = create(&creator, &office, &office.task(0)).await?;
	let others = [
		create(&office.worker(1), &office, &office.task(0)).await?.id,
		create(&office.person, &office, &office.task(0)).await?.id,
		guild_client::contract::ids::WorkItemId::try_from("wrk_01jzzzzzzzzzzzzzzzzzzzzzzz".to_owned())?,
	];
	let mut answers = BTreeSet::new();
	for other in others {
		let mut task = office.task(1);
		task.follows_id = Some(other);
		let (code, _, text) = refused(&create(&creator, &office, &task).await.unwrap_err());
		assert_eq!(code, Some(ErrorCode::InvalidRequest));
		answers.insert(text);
	}
	assert_eq!(answers.len(), 1, "{answers:?}");

	// Both fields are for agents, and a child has its line from its parent.
	let mut task = office.task(1);
	task.follows_id = Some(own.id.clone());
	refused_field(&office.person, &office, &task, "/follows_id").await;
	let run = creator.claim_work_item(&office.workspace.id, &own.id, &claim(None), &random()).await?;
	task.parent_id = Some(own.id.clone());
	refused_field(&creator.during(&Held::from(&run)), &office, &task, "/follows_id").await;
	let mut task = office.task(1);
	task.creator_ref = Some(PLACE.into());
	refused_field(&office.person, &office, &task, "/creator_ref").await;
	guild.clean().await
}

async fn refused_field(caller: &Client, office: &Office, task: &CreateWorkItem, field: &str) {
	let (code, _, text) = refused(&create(caller, office, task).await.unwrap_err());
	assert_eq!(code, Some(ErrorCode::InvalidRequest));
	assert!(text.contains(field), "{text}");
}
