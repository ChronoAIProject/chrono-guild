//! A worker's last calls reach Guild once, whatever happens on the way.

mod support;

use std::path::PathBuf;

use axum::{Router, body::to_bytes, extract::Request, http::StatusCode};
use guild_client::{
	Client, Credential, Held,
	contract::{error::ErrorCode, lifecycle::Status, work::*},
	outbox::{Call, Folder, Outbox, Sent, State},
};
use support::*;

fn result(text: &str) -> Call {
	let result = Submission { summary: text.into(), output: None };
	Call::Submit(Submit { result, artifacts: vec![], model: None, usage: None, continuation: None })
}

fn folder() -> PathBuf {
	std::env::temp_dir().join(format!("guild-outbox-{}", random()))
}

async fn open(path: &PathBuf) -> Outcome<Outbox<Folder>> {
	Ok(Outbox::open(Folder::open(path)?).await?)
}

async fn start(office: &Office, agent: usize) -> Outcome<(WorkItem, Held)> {
	let item = office.assign(agent).await?;
	let run = office.worker(agent).claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?;
	Ok((item, Held::from(&run)))
}

/// Sends until nothing waits.
async fn deliver(outbox: &Outbox<Folder>, client: &Client) -> Outcome<Sent> {
	let mut all = Sent::default();
	until("the outbox is empty", 40, async || {
		let sent = outbox.send(client).await?;
		all.done.extend(sent.done);
		(all.failed, all.held) = (sent.failed, sent.held);
		Ok(sent.again.is_none().then_some(()))
	})
	.await?;
	Ok(all)
}

#[tokio::test(flavor = "multi_thread")]
async fn results_from_an_outage_arrive_once_and_in_order() -> Outcome {
	let line = Line::to(mongodb_port()).await?;
	let mut guild = Guild::start(0).await?;
	guild.settings = vec![("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port))];
	guild.add().await?;
	guild.settings.clear();
	let office = Office::open(&guild, &Receiver::start().await?, 2, 1).await?;
	let ((first, one), (second, two)) = (start(&office, 0).await?, start(&office, 1).await?);
	line.hold(Stall::Everything);
	let path = folder();
	let outbox = open(&path).await?;
	outbox.keep(&office.agents[0].id, &one, result("done"), "one").await?;
	let mut child = office.task(1);
	child.parent_id = Some(second.id.clone());
	outbox.keep(&office.agents[1].id, &two, Call::CreateWorkItem(Box::new(child)), "child").await?;
	let release = Release { reason: "stop".into(), counts: false, continuation: None, usage: None };
	outbox.keep(&office.agents[1].id, &two, Call::Release(release), "two").await?;
	let sent = outbox.send(&office.runtime).await?;
	assert!(sent.done.is_empty() && sent.failed.is_empty() && sent.again.is_some(), "{sent:?}");
	// The worker dies and another process takes over its folder.
	drop(outbox);
	let outbox = open(&path).await?;
	line.hold(Stall::Nothing);
	let all = deliver(&outbox, &office.runtime).await?;
	assert!(all.failed.is_empty(), "{:?}", all.failed);
	let of =
		|run: &Held| all.done.iter().filter(|(e, _)| e.run == *run).map(|(e, _)| e.key.clone()).collect::<Vec<_>>();
	assert_eq!((of(&one), of(&two)), (vec!["one".into()], vec!["child".into(), "two".into()]));
	let status = office.person.get_work_item(&office.workspace.id, first.id.as_str()).await?.status;
	assert_eq!(status, Status::Completed);
	assert_eq!(guild.all("work_items").await?.len(), 3);
	std::fs::remove_dir_all(path)?;
	guild.clean().await
}

/// Guild stores the result, and the answer never arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_result_whose_answer_was_lost_is_stored_once() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 1, 1).await?;
	let (item, run) = start(&office, 0).await?;
	let to = guild.url.clone();
	let lossy = Router::new().fallback(move |request: Request| {
		let to = to.clone();
		async move {
			let (parts, body) = request.into_parts();
			let sent = reqwest::Client::new().request(parts.method, format!("{to}{}", parts.uri));
			let body = to_bytes(body, usize::MAX).await.unwrap();
			let answer = sent.headers(parts.headers).body(body).send().await.unwrap();
			assert!(answer.status().is_success(), "{}", answer.status());
			StatusCode::GATEWAY_TIMEOUT
		}
	});
	let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
	let url = format!("http://{}", listener.local_addr()?);
	tokio::spawn(async move { axum::serve(listener, lossy).await });
	let path = folder();
	let outbox = open(&path).await?;
	outbox.keep(&office.agents[0].id, &run, result("done"), "one").await?;
	let sent = outbox.send(&client(&url, "dev-service-svc")).await?;
	assert!(sent.done.is_empty() && sent.again.is_some(), "{sent:?}");
	drop(outbox);
	let outbox = open(&path).await?;
	let all = deliver(&outbox, &office.runtime).await?;
	let answer = all.done[0].1.as_ref().ok_or("no answer")?;
	assert_eq!((all.done.len(), answer.status), (1, Status::Completed));
	let now = office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?;
	assert_eq!(now.revision, answer.revision, "the second call changed something");
	std::fs::remove_dir_all(path)?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_result_stays_until_the_worker_knows() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 2, 1).await?;
	let ((lost, stale), (_, fine)) = (start(&office, 0).await?, start(&office, 1).await?);
	let away = Close { outcome: CloseAs::Canceled, reason: String::new() };
	office.person.close_work_item(&office.workspace.id, &lost.id, &away, &random()).await?;
	let path = folder();
	let outbox = open(&path).await?;
	outbox.keep(&office.agents[0].id, &stale, result("too late"), "stale").await?;
	outbox.keep(&office.agents[1].id, &fine, result("done"), "fine").await?;
	// A sign-in that ran out is no refusal of the call.
	let signed_out = Client::new(reqwest::Client::new(), &guild.url, Some(Credential::Bearer("old".into())));
	let sent = outbox.send(&signed_out).await?;
	assert!(sent.failed.is_empty() && sent.again.is_some(), "{sent:?}");
	let sent = deliver(&outbox, &office.runtime).await?;
	assert_eq!((sent.done.len(), sent.done[0].0.key.as_str()), (1, "fine"));
	drop(outbox);
	let outbox = open(&path).await?;
	let sent = outbox.send(&office.runtime).await?;
	let [failed] = &sent.failed[..] else { return Err(format!("{sent:?}").into()) };
	assert!(
		matches!(&failed.state, State::Refused { code: Some(ErrorCode::StaleFence), ends_run: true, .. }),
		"{failed:?}"
	);
	assert_eq!(failed.call, result("too late"));
	outbox.forget("stale").await?;
	assert!(outbox.send(&office.runtime).await?.failed.is_empty());
	std::fs::remove_dir_all(path)?;
	guild.clean().await
}

/// A result that speaks of a child must not arrive when the child was refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_call_holds_back_the_later_ones_of_its_run() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = Office::open(&guild, &Receiver::start().await?, 2, 1).await?;
	let parent = office.person.create_work_item(&office.workspace.id, &office.task(0), &random()).await?;
	let (worker, key) = (office.worker(0), random());
	let run = Held::from(&worker.claim_work_item(&office.workspace.id, &parent.id, &claim(None), &key).await?);
	let (_, other) = start(&office, 1).await?;
	let status = async || {
		let item = office.person.get_work_item(&office.workspace.id, parent.id.as_str()).await?;
		Outcome::Ok(item.status)
	};
	let path = folder();
	let outbox = open(&path).await?;
	// Guild refuses a child that waits for its parent, and the run goes on.
	let blocked_by = vec![parent.id.clone()];
	let child = CreateWorkItem { parent_id: Some(parent.id.clone()), blocked_by, ..office.task(1) };
	let agent = &office.agents[0].id;
	outbox.keep(agent, &run, Call::CreateWorkItem(Box::new(child)), "child").await?;
	outbox.keep(agent, &run, result("I gave it to a child"), "claims a child").await?;
	outbox.keep(&office.agents[1].id, &other, result("done"), "other").await?;
	// The worker crashes before it sent anything.
	drop(outbox);
	let outbox = open(&path).await?;
	for done in [1, 0] {
		let sent = deliver(&outbox, &office.runtime).await?;
		assert_eq!(sent.done.len(), done, "the other run did not go on alone: {sent:?}");
		let [failed] = &sent.failed[..] else { return Err(format!("{sent:?}").into()) };
		assert!(
			matches!(&failed.state, State::Refused { code: Some(ErrorCode::DependencyCycle), ends_run: false, .. }),
			"{failed:?}"
		);
		let held = sent.held.iter().map(|held| (&*held.entry.key, &*held.by)).collect::<Vec<_>>();
		assert_eq!(held, [("claims a child", "child")]);
		assert_eq!(status().await?, Status::Working);
	}
	assert!(outbox.forget("claims a child").await? && outbox.forget("child").await?);

	// The usual case. A result is refused, and a corrected one follows with a new key.
	outbox.keep(agent, &run, result(""), "empty").await?;
	assert_eq!(deliver(&outbox, &office.runtime).await?.failed.len(), 1);
	outbox.keep(agent, &run, result("I did it myself"), "corrected").await?;
	assert_eq!(deliver(&outbox, &office.runtime).await?.held[0].by, "empty");
	assert!(outbox.forget("empty").await?);
	let sent = deliver(&outbox, &office.runtime).await?;
	assert_eq!((sent.done.len(), sent.failed.len(), sent.held.len()), (1, 0, 0));
	assert_eq!(status().await?, Status::Completed);
	std::fs::remove_dir_all(path)?;
	guild.clean().await
}
