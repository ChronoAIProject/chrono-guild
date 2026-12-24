//! What a request may hold at most, in numbers and in bytes.

mod support;

use std::time::Duration;

use guild_client::{
	Error, Held,
	contract::{ask::StopReason, common::*, error::ErrorCode, operation::*, org::*, runtime::*, work::*},
};
use mongodb::bson::{Document, doc};
use serde_json::{Value, json};
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

/// JSON of exactly this many bytes.
fn of_size(bytes: usize) -> Value {
	let empty = json!({ "example.com/data": "" }).to_string().len();
	json!({ "example.com/data": "x".repeat(bytes - empty) })
}

#[tokio::test(flavor = "multi_thread")]
async fn json_from_a_product_has_a_size() -> Outcome {
	const TOO_LARGE: Option<ErrorCode> = Some(ErrorCode::PayloadTooLarge);
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let extensions = |bytes| serde_json::from_value::<Extensions>(of_size(bytes)).unwrap();

	let task = |bytes| CreateWorkItem { extensions: extensions(bytes), ..office.task(0) };
	assert_eq!(code(person.create_work_item(id, &task(16_385), &random()).await), TOO_LARGE);
	let item = person.create_work_item(id, &task(16_384), &random()).await?;
	let change = |bytes| UpdateWorkItem { extensions: Some(extensions(bytes)), ..Default::default() };
	assert_eq!(code(person.update_work_item(id, &item.id, item.revision, &change(16_385), &random()).await), TOO_LARGE);
	let settings = UpdateWorkspace { extensions: Some(extensions(16_385)), ..Default::default() };
	assert_eq!(code(person.update_workspace(id, office.workspace.revision, &settings, &random()).await), TOO_LARGE);

	let task = |bytes| CreateWorkItem { input: Some(of_size(bytes)), ..office.task(0) };
	assert_eq!(code(person.create_work_item(id, &task(65_537), &random()).await), TOO_LARGE);
	let item = person.create_work_item(id, &task(65_536), &random()).await?;
	let held = Held::from(&worker.claim_work_item(id, &item.id, &claim(None), &random()).await?);
	let submit = |output, extensions: Extensions| Submit {
		result: Submission { summary: "Done".into(), output: Some(of_size(output)) },
		artifacts: vec![NewArtifact {
			name: "Report".into(),
			uri: "https://example.com/report".into(),
			media_type: None,
			size_bytes: None,
			sha256: None,
			extensions,
		}],
		usage: None,
		continuation: None,
	};
	assert_eq!(code(worker.submit_run(&held, &submit(65_537, Default::default()), &random()).await), TOO_LARGE);
	assert_eq!(code(worker.submit_run(&held, &submit(99, extensions(16_385)), &random()).await), TOO_LARGE);
	worker.submit_run(&held, &submit(65_536, extensions(16_384)), &random()).await?;

	let body = "x".repeat((1 << 20) + 1);
	let path = format!("{}/v1/workspaces/{id}/work-items", guild.url);
	let sent = reqwest::Client::new().post(path).bearer_auth("dev-person-alice").body(body).send().await?;
	assert_eq!(sent.status(), 413);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_has_the_limits_of_a_new_one() -> Outcome {
	const INVALID: Option<ErrorCode> = Some(ErrorCode::InvalidRequest);
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let item = person.create_work_item(id, &CreateWorkItem { start: false, ..office.task(0) }, &random()).await?;
	let update = async |change| person.update_work_item(id, &item.id, item.revision, &change, &random()).await;
	let criteria = |length| UpdateWorkItem {
		acceptance_criteria: Some(vec!["x".repeat(length)]),
		labels: Some(vec!["y".repeat(50)]),
		..Default::default()
	};
	assert_eq!(code(update(criteria(1001)).await), INVALID);
	assert_eq!(code(update(criteria(0)).await), INVALID);
	let label = UpdateWorkItem { labels: Some(vec!["y".repeat(51)]), ..Default::default() };
	assert_eq!(code(update(label).await), INVALID);
	update(criteria(1000)).await?;

	let agent: PutAgent = serde_json::from_value(json!({ "name": "A", "owner": { "type": "person", "id": "alice" } }))?;
	let put = async |name: String| office.runtime.put_agent(id, &office.runtime_id, &name, &agent).await;
	assert_eq!(code(put("é".repeat(201)).await), INVALID);
	assert_eq!(put("é".repeat(200)).await?.external_id, "é".repeat(200));
	let bob = PutMember { display_name: "Bob".into(), role: Role::Member };
	assert_eq!(code(person.put_member(id, &"b".repeat(201), &bob).await), INVALID);

	for _ in 0..50 {
		let blocker = office.assign(0).await?;
		person.put_blocker(id, &item.id, &blocker.id).await?;
	}
	let blocker = office.assign(0).await?;
	let refused = code(person.put_blocker(id, &item.id, &blocker.id).await);
	assert!(refused.is_some(), "a work item has more than 50 blockers");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_so_many_secrets_count_at_once() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let rotate = async |overlap_seconds| {
		office.person.rotate_runtime_secret(&office.runtime_id, &RotateSecret { overlap_seconds }, &random()).await
	};
	for _ in 0..4 {
		rotate(None).await?;
	}
	assert_eq!(code(rotate(None).await), Some(ErrorCode::InvalidState));
	rotate(Some(0)).await?;
	rotate(None).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tree_has_so_many_items_below_its_root() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let limits = Limits { max_descendants: Some(3), max_depth: Some(2), ..Default::default() };
	let root = person.create_work_item(id, &CreateWorkItem { limits, ..office.task(0) }, &random()).await?;
	let below = async |parent: &WorkItem| {
		let child = CreateWorkItem { parent_id: Some(parent.id.clone()), ..office.task(0) };
		person.create_work_item(id, &child, &random()).await
	};
	let reason = |refused: Result<WorkItem, Error>| match refused {
		Err(Error::Refused(refusal)) => refusal.problem.limit,
		other => panic!("{other:?}"),
	};
	let child = below(&root).await?;
	let grandchild = below(&child).await?;
	assert_eq!(reason(below(&grandchild).await), Some(StopReason::Depth));
	below(&child).await?;
	// They count wherever in the tree they are.
	assert_eq!(reason(below(&root).await), Some(StopReason::Descendants));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_repeats_for_seven_days() -> Outcome {
	const DAY_MS: i64 = 86_400_000;
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let (id, person, key) = (&office.workspace.id, &office.person, random());
	let first = person.create_work_item(id, &office.task(0), &key).await?;
	let answers = guild.data().await?.collection::<Document>("replays");
	let stored: Vec<Document> = {
		let mut found = answers.find(doc! {}).await?;
		let mut all = vec![];
		while found.advance().await? {
			all.push(found.deserialize_current()?);
		}
		all
	};
	let old = async |age: i64| -> Outcome {
		for one in &stored {
			let created = jiff::Timestamp::now().as_millisecond() - age;
			guild.edit("replays", one.get_str("_id")?, |doc| doc["created_ms"] = created.into()).await?;
		}
		Ok(())
	};
	old(7 * DAY_MS - 600_000).await?;
	assert_eq!(person.create_work_item(id, &office.task(0), &key).await?.id, first.id);
	old(7 * DAY_MS).await?;
	assert_ne!(person.create_work_item(id, &office.task(0), &key).await?.id, first.id);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lease_and_a_page_have_a_range() -> Outcome {
	const INVALID: Option<ErrorCode> = Some(ErrorCode::InvalidRequest);
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let item = office.assign(0).await?;
	for seconds in [29, 901] {
		assert_eq!(code(worker.claim_work_item(id, &item.id, &claim(Some(seconds)), &random()).await), INVALID);
	}
	let held = Held::from(&worker.claim_work_item(id, &item.id, &claim(Some(900)), &random()).await?);
	for seconds in [29, 901] {
		let beat = Heartbeat { lease_seconds: Some(seconds), ..Default::default() };
		assert_eq!(code(worker.heartbeat_run(&held, &beat).await), INVALID);
	}
	for limit in [0, 201] {
		let events = EventQuery { limit: Some(limit), ..Default::default() };
		assert_eq!(code(person.list_events(id, &events).await), INVALID);
		let items = WorkItemQuery { limit: Some(limit), ..Default::default() };
		assert_eq!(code(person.list_work_items(id, &items).await), INVALID);
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caller_has_so_many_streams_open() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let id = &office.workspace.id;
	let mut open = vec![];
	for _ in 0..100 {
		open.push(office.person.stream_events(id, &EventQuery::default()).await?);
	}
	let Err(Error::Refused(refusal)) = office.person.stream_events(id, &EventQuery::default()).await else {
		return Err("a caller has more than 100 streams".into());
	};
	assert_eq!((refusal.problem.code, refusal.problem.limit), (ErrorCode::RateLimited, Some(StopReason::OpenStreams)));
	office.worker(0).stream_events(id, &EventQuery::default()).await?;
	open.pop();
	until("there is room again", 20, async || Ok(office.person.stream_events(id, &EventQuery::default()).await.ok()))
		.await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_body_has_to_arrive_in_time() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let host = guild.replicas[0].url.trim_start_matches("http://");
	let mut caller = tokio::net::TcpStream::connect(host).await?;
	let path = format!("/v1/workspaces/{}/work-items", office.workspace.id);
	let head = format!("POST {path} HTTP/1.1\r\nhost: {host}\r\ncontent-length: 100\r\n\r\n{{");
	caller.write_all(head.as_bytes()).await?;
	let mut answer = vec![0; 4096];
	let read = tokio::time::timeout(Duration::from_secs(50), caller.read(&mut answer)).await??;
	let answer = String::from_utf8_lossy(&answer[..read]);
	assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
	guild.clean().await
}
