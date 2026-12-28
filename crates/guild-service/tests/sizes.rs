//! What a request may hold at most, in numbers and in bytes.

mod support;

use std::time::Duration;

use guild_client::{
	Error, Held,
	contract::{
		ask::{AskQuery, CreateAsk, StopReason},
		common::*,
		error::{ErrorCode, Problem},
		event::EventBody,
		ids::AskId,
		lifecycle::Status,
		operation::*,
		org::*,
		runtime::*,
		work::*,
	},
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
	let change = |bytes| UpdateWorkItem { extensions: Some(extensions(bytes).into()), ..Default::default() };
	assert_eq!(code(person.update_work_item(id, &item.id, item.revision, &change(16_385), &random()).await), TOO_LARGE);
	let settings = UpdateWorkspace { extensions: Some(extensions(16_385).into()), ..Default::default() };
	assert_eq!(
		code(person.update_workspace(id, person.get_workspace(id).await?.revision, &settings, &random()).await),
		TOO_LARGE
	);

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
		model: None,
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
	let bob = PutMember::new("Bob", Role::Member);
	assert_eq!(code(person.put_member(id, &"b".repeat(201), &bob).await), INVALID);

	for _ in 0..50 {
		let blocker = office.assign(0).await?;
		person.put_blocker(id, &item.id, &blocker.id).await?;
	}
	let blocker = office.assign(0).await?;
	full(person.put_blocker(id, &item.id, &blocker.id).await, StopReason::BlockersPerWorkItem);
	guild.clean().await
}

/// Whoever sent it has it already, and a log of refusals stays small.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_does_not_repeat_a_long_text() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let path = format!("{}/v1/workspaces/{}/work-items", guild.url, office.workspace.id);
	let refused = async |body: Value| -> Outcome<(usize, Problem)> {
		let sent =
			reqwest::Client::new().post(&path).bearer_auth("dev-person-alice").header("idempotency-key", random());
		let answer = sent.header("content-type", "application/json").body(body.to_string()).send().await?;
		assert_eq!(answer.status(), 400);
		let answer = answer.bytes().await?;
		Ok((answer.len(), serde_json::from_slice(&answer)?))
	};
	for (what, field, rule) in [
		(json!({ "title": "T", "goal": "x".repeat(20_001) }), "/goal", "is longer than 20000 characters"),
		(json!({ "title": "T", "goal": "G", "labels": ["y".repeat(5_000)] }), "/labels/0", "is longer than 50"),
		(json!({ "title": "T", "goal": { "x": "y".repeat(5_000) } }), "/goal", "is not of type \"string\""),
		(json!({ "title": "T", "goal": "G", "ü".repeat(5_000): 1 }), "/üü", "is not a field of this request"),
		(json!({ "title": "T", "goal": "G", "limits": { "z".repeat(5_000): 1 } }), "/limits/zz", "is not a field"),
	] {
		let (length, problem) = refused(what).await?;
		assert!(length < 1_500, "{field}: {length} bytes");
		let said = &problem.errors[0];
		assert!(said.field.starts_with(field) && said.message.contains(rule), "{said:?}");
		assert_eq!(problem.detail, format!("{}: {}", said.field, said.message));
	}
	let (_, problem) = refused(json!({ "title": "T", "goal": "G", "priority": "soon" })).await?;
	assert!(problem.detail.contains("\"soon\""), "a short value stays: {}", problem.detail);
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
	full(rotate(None).await, StopReason::SigningSecrets);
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
		open.push(office.person.stream_events(id, &StreamQuery::default()).await?);
	}
	let Err(Error::Refused(refusal)) = office.person.stream_events(id, &StreamQuery::default()).await else {
		return Err("a caller has more than 100 streams".into());
	};
	assert_eq!((refusal.problem.code, refusal.problem.limit), (ErrorCode::RateLimited, Some(StopReason::OpenStreams)));
	office.worker(0).stream_events(id, &StreamQuery::default()).await?;
	open.pop();
	until("there is room again", 20, async || Ok(office.person.stream_events(id, &StreamQuery::default()).await.ok()))
		.await?;
	guild.clean().await
}

/// The last places are for runtimes, so that open pages cannot keep an agent from its events.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_has_so_many_streams_open() -> Outcome {
	let mut guild = Guild::start(0).await?;
	guild.settings.push(("GUILD_MAX_STREAMS", "20".into()));
	guild.add().await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let mut open = vec![];
	for _ in 0..18 {
		open.push(person.stream_events(id, &StreamQuery::default()).await?);
	}
	let Err(error) = person.stream_events(id, &StreamQuery::default()).await else {
		return Err("a page has one of the last places".into());
	};
	assert_eq!(error.code(), Some(ErrorCode::Unavailable));
	assert_eq!(error.repeat(), Some(Duration::from_secs(5)));
	let path = format!("{}/v1/workspaces/{id}/events/stream", guild.replicas[0].url);
	let unknown = async || reqwest::Client::new().get(&path).bearer_auth("nobody").send().await;
	assert_eq!(unknown().await?.status(), 503, "it does not look who asks before it says so");
	let mut listening = vec![];
	for n in 0..3 {
		let (name, principal) = (format!("Runner {n}"), Some("svc".into()));
		let wanted = CreateRuntime { name, principal, visibility: None, delivery: Delivery::Stream, external_id: None };
		let runtime = person.create_runtime(&wanted, &random()).await?.runtime;
		let opened = office.runtime.stream_runtime_events(&runtime.id).await;
		assert_eq!(opened.as_ref().err().and_then(Error::code), (n == 2).then_some(ErrorCode::Unavailable));
		listening.extend(opened);
	}
	person.list_work_items(id, &WorkItemQuery::default()).await?;
	open.truncate(15);
	until("there is room again", 20, async || Ok(person.stream_events(id, &StreamQuery::default()).await.ok())).await?;
	// The server frees a place only after it has noticed that the caller is gone, also that of the stream just now.
	until("it looks who asks", 20, async || Ok((unknown().await?.status() == 401).then_some(()))).await?;
	guild.clean().await
}

/// A replica that keeps at most 8 MiB of what nobody has read yet, and the path of a page of about 2 MiB.
async fn little_room() -> Outcome<(Guild, Office, String)> {
	let mut guild = Guild::start(0).await?;
	guild.settings.push(("GUILD_MAX_UNREAD_MIB", "8".into()));
	guild.add().await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 9).await?;
	let large =
		CreateWorkItem { goal: "字".repeat(20_000), input: Some(of_size(65_536)), start: false, ..office.task(0) };
	for _ in 0..20 {
		office.person.create_work_item(&office.workspace.id, &large, &random()).await?;
	}
	let page = format!("/v1/workspaces/{}/work-items?limit=200", office.workspace.id);
	Ok((guild, office, page))
}

/// What nobody reads takes memory of the replica. One caller can use up only their own share of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_caller_leaves_only_so_much_unread() -> Outcome {
	let (guild, office, page) = little_room().await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let alice = person.get_me().await?.memberships[0].member_id.clone();
	let small = CreateWorkItem { assignee: Some(Assignee::Member(alice)), ..office.task(0) };
	let small = person.create_work_item(id, &small, &random()).await?;
	let held = Held::from(&person.claim_work_item(id, &small.id, &claim(None), &random()).await?);
	person.put_member(id, "bob", &PutMember::new("Bob", Role::Member)).await?;
	let only = StreamQuery { kind: Some("comment.created".into()), ..Default::default() };
	let mut stream = person.stream_events(id, &only).await?;

	// More than an eighth of the room, which is the share of one person. The first answer always fits.
	let (unread, status) = ask_only(&guild.replicas[0].url, "dev-person-alice", &page).await?;
	assert_eq!(status, "200");
	let refused = person.list_work_items(id, &WorkItemQuery::default()).await.expect_err("there is no room");
	assert_eq!((refused.code(), refused.repeat()), (Some(ErrorCode::Unavailable), Some(Duration::from_secs(1))));

	// Others notice nothing, and a run goes on.
	let bob = client(&guild.url, "dev-person-bob");
	bob.list_work_items(id, &WorkItemQuery::default()).await?;
	person.heartbeat_run(&held, &Heartbeat::default()).await?;

	// An open stream waits, and loses nothing.
	let remark: CreateComment = serde_json::from_value(json!({ "text": "Are you there?" }))?;
	let remark = bob.create_comment(id, &small.id, &remark, &random()).await?.id;
	assert!(next(&mut stream, 3).await.is_err(), "it came although there is no room");
	drop(unread);
	let event = next(&mut stream, 20).await?.ok_or("the stream ended")?;
	assert!(matches!(event.body, EventBody::CommentCreated(said) if said.id == remark));
	person.list_work_items(id, &WorkItemQuery::default()).await?;
	guild.clean().await
}

/// All callers together have a limit too. The replica stays in service then, and a worker can finish its run.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_keeps_only_so_much_unread() -> Outcome {
	let (guild, office, page) = little_room().await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let alice = person.get_me().await?.memberships[0].member_id.clone();
	let small = CreateWorkItem { assignee: Some(Assignee::Member(alice)), ..office.task(0) };
	let small = person.create_work_item(id, &small, &random()).await?;
	let held = Held::from(&person.claim_work_item(id, &small.id, &claim(None), &random()).await?);
	let mut unread = vec![];
	for name in ["bob", "cleo", "dan", "eve"] {
		person.put_member(id, name, &PutMember::new(name, Role::Viewer)).await?;
		let (page, status) = ask_only(&guild.replicas[0].url, &format!("dev-person-{name}"), &page).await?;
		assert_eq!(status, "200", "{name}");
		unread.push(page);
	}
	let refused = person.get_workspace(id).await.expect_err("there is no room for anyone");
	assert_eq!((refused.code(), refused.repeat()), (Some(ErrorCode::Unavailable), Some(Duration::from_secs(1))));
	// Without these, the platform would end the replica, or send its callers to the others.
	for (path, status) in [("healthz", 204), ("readyz", 200)] {
		assert_eq!(reqwest::get(format!("{}/{path}", guild.replicas[0].url)).await?.status(), status, "{path}");
	}
	person.heartbeat_run(&held, &Heartbeat::default()).await?;
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	assert_eq!(person.submit_run(&held, &submit, &random()).await?.status, Status::Completed);
	unread.pop();
	until("there is room again", 10, async || Ok(person.get_workspace(id).await.ok())).await?;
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

#[tokio::test(flavor = "multi_thread")]
async fn a_briefing_shows_every_summary_before_any_output() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 2, 50).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let whole = person.create_work_item(id, &CreateWorkItem { start: false, ..office.task(0) }, &random()).await?;
	let mut blockers = vec![];
	for n in 0..18 {
		// Someone else does it, so the worker of the whole can read it for one reason only.
		let item = office.assign(1).await?;
		let held = Held::from(&office.worker(1).claim_work_item(id, &item.id, &claim(None), &random()).await?);
		let result = Submission { summary: format!("Part {n}"), output: Some(of_size(65_536)) };
		let done = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
		office.worker(1).submit_run(&held, &done, &random()).await?;
		person.put_blocker(id, &whole.id, &item.id).await?;
		blockers.push(item.id);
	}
	let worker = office.worker(0);
	assert_eq!(code(worker.get_work_item(id, blockers[0].as_str()).await), Some(ErrorCode::NotFound));
	person.start_work_item(id, &whole.id, &random()).await?;
	let briefing = worker.claim_work_item(id, &whole.id, &claim(None), &random()).await?;
	let left_out = |n: usize| {
		let shown = briefing.related.iter().find(|related| related.work_item_id == blockers[n]).unwrap();
		let result = shown.result.as_ref().unwrap();
		assert_eq!((&result.summary, result.output.is_none()), (&format!("Part {n}"), shown.result_left_out));
		shown.result_left_out
	};
	let left_out: Vec<usize> = (0..18).filter(|&n| left_out(n)).collect();
	assert_eq!(left_out, [0, 1, 2], "15 of the outputs fit into 1 MiB with all the summaries");

	let remark = serde_json::from_value(json!({ "text": "Look at the second page" }))?;
	person.create_comment(id, &blockers[0], &remark, &random()).await?;
	assert_eq!(person.get_work_item(id, blockers[0].as_str()).await?.comment_count, Some(1));
	let read = worker.get_work_item(id, blockers[0].as_str()).await?;
	assert_eq!(read.comment_count, None, "it cannot read the comments");
	assert!(read.result.is_some_and(|result| result.output.is_some()));
	worker.list_artifacts(id, &blockers[0], &PageQuery::default()).await?;
	// Nothing else about it, nobody else, and not for longer than the run.
	let about = worker.list_comments(id, &blockers[0], &CommentQuery::default()).await;
	assert_eq!(code(about), Some(ErrorCode::NotFound));
	let held = Held::from(&briefing);
	let away = Release { reason: "Later".into(), continuation: None, usage: None, counts: false };
	worker.release_run(&held, &away, &random()).await?;
	assert_eq!(code(worker.get_work_item(id, blockers[0].as_str()).await), Some(ErrorCode::NotFound));
	guild.clean().await
}

/// As much as Guild reads for one page, and what comes on top of it in an answer.
const LARGEST_PAGE: usize = (2 << 20) + (1 << 18);

#[tokio::test(flavor = "multi_thread")]
async fn a_page_of_large_items_ends_earlier() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 5).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let large =
		CreateWorkItem { goal: "字".repeat(20_000), input: Some(of_size(65_536)), start: false, ..office.task(0) };
	let mut made = vec![];
	for _ in 0..40 {
		made.push(person.create_work_item(id, &large, &random()).await?.id);
	}
	let remark: CreateComment = serde_json::from_value(json!({ "text": "字".repeat(20_000) }))?;
	let mut said = vec![];
	for _ in 0..70 {
		said.push(person.create_comment(id, &made[0], &remark, &random()).await?.id);
	}
	let talk = made[0].clone();
	for order in [EventOrder::Oldest, EventOrder::Newest] {
		let (mut items, mut comments, mut pages) = (vec![], vec![], [0, 0]);
		let mut query = WorkItemQuery { order: Some(order), limit: Some(200), ..Default::default() };
		loop {
			let page = person.list_work_items(id, &query).await?;
			assert!(serde_json::to_vec(&page.items)?.len() <= LARGEST_PAGE, "it has {} items", page.items.len());
			items.extend(page.items.into_iter().map(|item| item.id));
			(query.cursor, pages[0]) = (page.next_cursor, pages[0] + 1);
			if query.cursor.is_none() {
				break;
			}
		}
		let mut query = CommentQuery { order: Some(order), limit: Some(200), ..Default::default() };
		loop {
			let page = person.list_comments(id, &talk, &query).await?;
			assert!(serde_json::to_vec(&page.items)?.len() <= LARGEST_PAGE, "it has {} comments", page.items.len());
			comments.extend(page.items.into_iter().map(|comment| comment.id));
			(query.cursor, pages[1]) = (page.next_cursor, pages[1] + 1);
			if query.cursor.is_none() {
				break;
			}
		}
		assert_eq!((&items, &comments), (&made, &said), "{order:?}");
		// 40 of 125 KB, and 70 of 60 KB.
		assert_eq!(pages, [3, 3], "{order:?}");
		made.reverse();
		said.reverse();
	}
	guild.clean().await
}

/// Every result here is as large as it may be, and the work item brings many of them.
#[tokio::test(flavor = "multi_thread")]
async fn work_with_very_much_behind_it_can_still_be_claimed() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 50).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let mut limits = office.workspace.limits.clone();
	limits.ceilings.max_children = Some(100);
	let settings = UpdateWorkspace { limits: Some(limits.into()), ..Default::default() };
	person.update_workspace(id, person.get_workspace(id).await?.revision, &settings, &random()).await?;
	let whole = CreateWorkItem { start: false, ..office.task(0) };
	let whole = person.create_work_item(id, &whole, &random()).await?;
	let result = Submit {
		result: Submission { summary: "\u{1f98a}".repeat(20_000), output: Some(of_size(65_536)) },
		artifacts: vec![],
		model: None,
		usage: None,
		continuation: None,
	};
	let mut items = vec![];
	for n in 0..100 {
		let parent_id = (n < 70).then(|| whole.id.clone());
		items.push(person.create_work_item(id, &CreateWorkItem { parent_id, ..office.task(0) }, &random()).await?);
		if n >= 70 {
			person.put_blocker(id, &whole.id, &items[n].id).await?;
		}
	}
	let finish = async |item: &WorkItem| -> Outcome {
		let (taken, done) = (random(), random());
		let run = patiently(async || worker.claim_work_item(id, &item.id, &claim(None), &taken).await).await?;
		patiently(async || worker.submit_run(&Held::from(&run), &result, &done).await).await?;
		Ok(())
	};
	for some in items.chunks(4) {
		futures_util::future::try_join_all(some.iter().map(&finish)).await?;
	}
	// Other pages show little of this work, and all of what they show is there.
	let (mut rows, mut outside, mut query) = (vec![], vec![], PageQuery { limit: Some(100), ..Default::default() });
	loop {
		let page = person.get_work_tree(id, whole.id.as_str(), &query).await?;
		assert!(!page.partial);
		rows.extend(page.items.into_iter().map(|row| (row.id, row.last_run.map(|run| run.state))));
		outside.extend(page.outside.into_iter().map(|row| (row.id, row.title)));
		query.cursor = page.next_cursor;
		if query.cursor.is_none() {
			break;
		}
	}
	let children = items[..70].iter().map(|item| (item.id.clone(), Some(RunState::Submitted)));
	assert_eq!(rows, [(whole.id.clone(), None)].into_iter().chain(children).collect::<Vec<_>>());
	let blockers = items[70..].iter().map(|item| (item.id.clone(), Some(item.title.clone())));
	assert_eq!(outside, blockers.collect::<Vec<_>>());
	let created = Some("work_item.created".to_owned());
	let query = EventQuery { kind: created, limit: Some(200), ..Default::default() };
	let named = person.list_events(id, &query).await?.work_items;
	let named: Vec<_> = named.into_iter().map(|named| (named.id, named.key)).collect();
	let created = [&whole].into_iter().chain(&items).map(|item| (item.id.clone(), item.key.clone()));
	assert_eq!(named, created.collect::<Vec<_>>());

	person.start_work_item(id, &whole.id, &random()).await?;
	let key = random();
	let briefing = worker.claim_work_item(id, &whole.id, &claim(None), &key).await?;
	assert_eq!(briefing.related.len(), 100);
	// A summary has 80,000 bytes here, so 13 of them fit and no output does. The newest ones stay.
	let (mut newest, mut query) = (vec![], WorkItemQuery { limit: Some(200), ..Default::default() });
	loop {
		let page = person.list_work_items(id, &query).await?;
		newest.extend(page.items);
		query.cursor = page.next_cursor;
		if query.cursor.is_none() {
			break;
		}
	}
	newest.retain(|item| item.status == Status::Completed);
	newest.sort_by_key(|item| std::cmp::Reverse(item.closed_at));
	assert_eq!(newest.len(), 100);
	for (n, item) in newest.iter().enumerate() {
		let shown = briefing.related.iter().find(|related| related.work_item_id == item.id).ok_or("it is missing")?;
		assert!(shown.result_left_out);
		let summary = shown.result.as_ref().map(|result| (result.summary.chars().count(), result.output.is_some()));
		assert_eq!(summary, (n < 13).then_some((20_000, false)), "result {n}");
	}
	// The worker can read what is left out, of a child and of what the work waits for.
	let whole_result = |item: WorkItem| item.result.is_some_and(|result| result.output.is_some());
	for item in [&items[0], &items[99]] {
		assert!(whole_result(worker.get_work_item(id, item.id.as_str()).await?));
	}
	let again = worker.claim_work_item(id, &whole.id, &claim(None), &key).await?;
	assert_eq!((&again.run.id, again.related.len()), (&briefing.run.id, 100), "a repeat gives the same run");
	guild.clean().await
}

/// What an agent may see can depend on the work above it. All of that is too large for one part here.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_sees_what_is_asked_below_each_of_its_large_items() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 3, 50).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let ask = CreateAsk {
		to: Party::Agent(office.agents[2].id.clone()),
		text: "Which one?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let below_a_large_one = async |agent: usize| -> Outcome<AskId> {
		let (goal, input) = ("\u{5b57}".repeat(20_000), Some(of_size(65_536)));
		let whole = CreateWorkItem { goal, input, ..office.task(agent) };
		let whole = person.create_work_item(id, &whole, &random()).await?.id;
		let key = random();
		patiently(async || office.worker(agent).claim_work_item(id, &whole, &claim(None), &key).await).await?;
		let part = CreateWorkItem { parent_id: Some(whole), assignee: None, start: false, ..office.task(agent) };
		let part = person.create_work_item(id, &part, &random()).await?.id;
		Ok(person.create_ask(id, &part, &ask, &random()).await?.id)
	};
	let mut asked = [vec![], vec![]];
	for _ in 0..30 {
		let (first, second) = tokio::try_join!(below_a_large_one(0), below_a_large_one(1))?;
		asked[0].push(first);
		asked[1].push(second);
	}
	for (agent, asked) in asked.into_iter().enumerate() {
		let query = AskQuery { limit: Some(200), ..Default::default() };
		let seen = office.worker(agent).list_asks(id, &query).await?.items;
		assert_eq!(seen.into_iter().map(|ask| ask.id).collect::<Vec<_>>(), asked, "agent {agent}");
	}
	guild.clean().await
}

/// Only a few calls need the results of other work. The others must not get slower with each of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_tree_of_large_results_does_not_make_each_call_larger() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 50).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let whole = CreateWorkItem { start: false, ..office.task(0) };
	let whole = person.create_work_item(id, &whole, &random()).await?;
	let part = CreateWorkItem { parent_id: Some(whole.id.clone()), ..office.task(0) };
	let result = |summary: &str, output| Submit {
		result: Submission { summary: summary.into(), output },
		artifacts: vec![],
		model: None,
		usage: None,
		continuation: None,
	};
	let large = result(&"x".repeat(20_000), Some(of_size(65_536)));
	for _ in 0..12 {
		let item = person.create_work_item(id, &part, &random()).await?;
		let held = Held::from(&worker.claim_work_item(id, &item.id, &claim(None), &random()).await?);
		worker.submit_run(&held, &large, &random()).await?;
	}
	let next = person.create_work_item(id, &part, &random()).await?;
	let after = CreateWorkItem { blocked_by: vec![next.id.clone()], ..part.clone() };
	let after = person.create_work_item(id, &after, &random()).await?;

	let data = guild.data().await?;
	let calls = data.collection::<Document>("system.profile");
	let look = async |level: i32| data.run_command(doc! { "profile": level }).await;
	// How many bytes of work items the database sent since the look began.
	let sent = async || -> Outcome<i32> {
		look(0).await?;
		let mut found = calls.find(doc! { "ns": format!("{}.work_items", data.name()) }).await?;
		let mut bytes = 0;
		while found.advance().await? {
			bytes += found.deserialize_current()?.get_i32("responseLength").unwrap_or(0);
		}
		calls.drop().await?;
		Ok(bytes)
	};
	look(2).await?;
	person.create_work_item(id, &part, &random()).await?;
	let create = sent().await?;
	look(2).await?;
	let held = Held::from(&worker.claim_work_item(id, &next.id, &claim(None), &random()).await?);
	let take = sent().await?;
	look(2).await?;
	let usage = Some(Usage { spend_micros: 1, ..Default::default() });
	worker.heartbeat_run(&held, &Heartbeat { usage, ..Default::default() }).await?;
	let report = sent().await?;
	look(2).await?;
	worker.submit_run(&held, &result("It is done.", None), &random()).await?;
	let submit = sent().await?;
	assert_eq!(person.get_work_item(id, after.id.as_str()).await?.holds, []);
	for (call, bytes) in [("create", create), ("claim", take), ("report", report), ("submit", submit)] {
		assert!((1..80_000).contains(&bytes), "{call} reads {bytes} bytes, and one result has 85,000");
	}
	guild.clean().await
}

/// A person can make a tree of many large work items, and one call may have to go through all of them. Whatever a
/// replica has in its memory for it, it has for each of the calls that come at the same moment.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_that_goes_through_much_large_work_holds_little_of_it() -> Outcome {
	const MANY: usize = 14;
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	let (id, person, worker) = (&office.workspace.id, &office.person, office.worker(0));
	let gate = office.assign(0).await?;
	let (small, open) = (office.task(0), CreateWorkItem { start: false, ..office.task(0) });
	let whole = person.create_work_item(id, &open, &random()).await?;
	let half = CreateWorkItem { parent_id: Some(whole.id.clone()), ..open.clone() };
	let halves =
		[person.create_work_item(id, &half, &random()).await?, person.create_work_item(id, &half, &random()).await?];
	// Each has 345 KB.
	let large = CreateWorkItem {
		goal: "😀".repeat(20_000),
		acceptance_criteria: vec!["😀".repeat(1000); 50],
		input: Some(of_size(65_536)),
		blocked_by: vec![gate.id.clone()],
		..open.clone()
	};
	let part = async |n: usize| {
		let part = CreateWorkItem { parent_id: Some(halves[n % 2].id.clone()), ..large.clone() };
		person.create_work_item(id, &part, &random()).await
	};
	let parts = few_at_a_time((0..MANY).map(part)).await?;
	let all = CreateWorkItem { blocked_by: parts.iter().map(|part| part.id.clone()).collect(), ..open.clone() };
	let all = person.create_work_item(id, &all, &random()).await?;
	let mine = CreateWorkItem { parent_id: Some(whole.id.clone()), ..small.clone() };
	let mine = person.create_work_item(id, &mine, &random()).await?;
	let held = Held::from(&worker.claim_work_item(id, &mine.id, &claim(None), &random()).await?);
	let last = person.create_work_item(id, &open, &random()).await?;

	let data = guild.data().await?;
	let calls = data.collection::<Document>("system.profile");
	let look = async |level: i32| data.run_command(doc! { "profile": level }).await;
	// All bytes of work items that the database sent since the look began, the most in one answer, and the most that
	// one command brought to it.
	let moved = async || -> Outcome<(i32, i32, usize)> {
		look(0).await?;
		let mut found = calls.find(doc! { "ns": format!("{}.work_items", data.name()) }).await?;
		let (mut bytes, mut most) = (0, 0);
		while found.advance().await? {
			let answer = found.deserialize_current()?.get_i32("responseLength").unwrap_or(0);
			(bytes, most) = (bytes + answer, most.max(answer));
		}
		calls.drop().await?;
		Ok((bytes, most, line.heard().iter().map(Asked::bytes).max().unwrap_or(0)))
	};
	let close = |outcome| Close { outcome, reason: "Not needed".into() };
	look(2).await?;
	person.put_blocker(id, &last.id, &all.id).await?;
	let wait = moved().await?;
	look(2).await?;
	let on = HandOff { to: Assignee::Agent(office.agents[0].id.clone()), note: "Go on.".into(), usage: None };
	worker.hand_off_run(&held, &on, &random()).await?;
	let hand_off = moved().await?;
	look(2).await?;
	person.close_work_item(id, &gate.id, &close(CloseAs::Canceled), &random()).await?;
	let waits = data.collection::<Document>("work_items");
	until("all of them heard", 60, async || {
		Ok((waits.count_documents(doc! { "i.telling": { "$exists": true } }).await? == 0).then_some(()))
	})
	.await?;
	let tell = moved().await?;
	look(2).await?;
	let (canceled, key) = (close(CloseAs::Canceled), random());
	patiently(async || person.close_work_item(id, &whole.id, &canceled, &key).await).await?;
	let end = moved().await?;

	assert!((1..80_000).contains(&wait.0), "it reads {} bytes to see who waits for whom", wait.0);
	for (call, (_, answer, command)) in [("hand-off", hand_off), ("close", tell), ("close of the tree", end)] {
		assert!((1..3_000_000).contains(&answer), "{call}: {answer} bytes in one answer");
		assert!((1..4_800_000).contains(&command), "{call}: {command} bytes in one command");
	}
	for part in &parts {
		assert_eq!(person.get_work_item(id, part.id.as_str()).await?.status, Status::Canceled);
	}
	check_records(&guild).await?;
	guild.clean().await
}
