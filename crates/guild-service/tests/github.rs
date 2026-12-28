//! Work that the issues of a repository at GitHub create.

mod support;

use std::sync::Arc;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::StopReason,
		common::*,
		error::{ErrorCode, Problem},
		ids::*,
		inbox::InboxQuery,
		lifecycle::Status,
		org::*,
		runtime::*,
		signing::{GITHUB_HEADER, sign_for_github},
		trigger::*,
		work::*,
	},
};
use jiff::{SignedDuration, Timestamp as Moment};
use mongodb::bson::{Document, doc};
use serde_json::{Value, json};
use support::*;

const ANN: u64 = 1;
const BEN: u64 = 2;
const DELIVERY: &str = "72d3162e-cc78-11e3-81ab-4c9367dc0958";

/// A repository with a trigger.
struct Repository {
	guild: Arc<Guild>,
	office: Office,
	trigger: TriggerId,
	secret: String,
}

type Answer = Result<Firing, (u16, Option<Problem>)>;

fn source() -> GithubIssues {
	GithubIssues {
		repository: "acme/website".into(),
		events: vec![GithubEvent::IssueOpened, GithubEvent::IssueReopened, GithubEvent::IssueLabeled],
		label: Some("agent".into()),
		authors: GithubAuthor::trusted(),
		others: GithubOthers::List,
	}
}

fn trigger(office: &Office, source: GithubIssues) -> CreateTrigger {
	let template = json!({
		"title": "Fix an issue", "goal": "Fix what the issue in `input` describes",
		"assignee": { "type": "agent", "id": office.agents[0].id },
	});
	let template = serde_json::from_value(template).unwrap();
	CreateTrigger { name: "Issues".into(), source: TriggerSource::Github(source), template }
}

/// Ann wrote the issue. It has the label.
fn issue(number: u64, action: &str, association: &str, sender: u64) -> Value {
	json!({
		"action": action,
		"issue": {
			"number": number, "title": "It is slow", "body": "Since today", "author_association": association,
			"state": if action == "closed" { "closed" } else { "open" },
			"user": { "id": ANN, "login": "ann", "type": "User" },
			"labels": [{ "name": "agent" }],
			"updated_at": Moment::now(),
			"html_url": format!("https://github.com/acme/website/issues/{number}"),
		},
		"label": { "name": "agent" },
		"sender": { "id": sender, "login": "someone", "type": "User" },
		"repository": { "id": 5, "full_name": "acme/website", "private": true },
	})
}

fn changed(mut message: Value, change: impl FnOnce(&mut Value)) -> Value {
	change(&mut message);
	message
}

fn days_ago(days: i64) -> Value {
	json!(Moment::now() - SignedDuration::from_hours(24 * days))
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn reason(answer: Answer) -> Option<LeftOut> {
	let firing = answer.expect("it is answered with 200");
	assert_eq!((firing.outcome, firing.work_item_id), (FiringOutcome::LeftOut, None));
	firing.reason
}

/// What came of a message, and its work item.
fn made(answer: Answer) -> (FiringOutcome, WorkItemId) {
	let firing = answer.expect("it is answered with 200");
	(firing.outcome, firing.work_item_id.expect("it names no work item"))
}

impl Repository {
	async fn new(replicas: usize, source: GithubIssues) -> Outcome<Self> {
		Self::with(replicas, source, vec![("GUILD_LOG", "info".into())]).await
	}

	async fn with(replicas: usize, source: GithubIssues, settings: Vec<(&'static str, String)>) -> Outcome<Self> {
		let guild = Guild::with(replicas, settings).await?;
		let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
		let office = Office::open_as(callers, Delivery::Stream, 1, 5).await?;
		let wanted = trigger(&office, source);
		let made = office.person.create_trigger(&office.workspace.id, &wanted, &random()).await?;
		let secret = made.signing_secret.ok_or("no secret")?.secret;
		Ok(Self { guild: Arc::new(guild), office, trigger: made.trigger.id, secret })
	}

	async fn post(&self, replica: usize, event: &str, signature: Option<String>, body: String) -> Outcome<Answer> {
		let url = format!("{}/v1/hooks/{}", self.guild.replicas[replica].url, self.trigger);
		let call = reqwest::Client::new().post(url).header("content-type", "application/json");
		let mut call = call.header("x-github-event", event).header("x-github-delivery", DELIVERY);
		if let Some(signature) = signature {
			call = call.header(GITHUB_HEADER, signature);
		}
		let answer = call.body(body).send().await?;
		let (status, body) = (answer.status().as_u16(), answer.bytes().await?);
		Ok(if status == 200 {
			Ok(serde_json::from_slice(&body)?)
		} else {
			Err((status, serde_json::from_slice(&body).ok()))
		})
	}

	async fn send(&self, message: &Value) -> Outcome<Answer> {
		let body = message.to_string();
		self.post(0, "issues", Some(sign_for_github(&self.secret, body.as_bytes())), body).await
	}

	/// All that waits or is done, the newest last.
	async fn work(&self) -> Outcome<Vec<WorkItem>> {
		let all = WorkItemQuery { involves_id: Some(self.trigger.to_string()), ..Default::default() };
		Ok(self.person().list_work_items(self.id(), &all).await?.items)
	}

	async fn item(&self, id: &WorkItemId) -> Outcome<WorkItem> {
		Ok(self.person().get_work_item(self.id(), id.as_str()).await?)
	}

	fn id(&self) -> &WorkspaceId {
		&self.office.workspace.id
	}

	fn person(&self) -> &Client {
		&self.office.person
	}

	async fn fires(&self) -> Outcome<usize> {
		let events = self.guild.all("events").await?;
		Ok(events
			.iter()
			.filter(|event| event["event"]["type"].as_str().is_some_and(|t| t.ends_with("trigger.fired")))
			.count())
	}

	async fn clean(self) -> Outcome {
		check_records(&self.guild).await?;
		Arc::into_inner(self.guild).ok_or("still in use")?.clean().await
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn an_issue_has_one_work_item() -> Outcome {
	let at = Repository::new(2, source()).await?;
	// GitHub tells of the issue and of its label at the same moment, and tells it twice.
	let (opened, labeled) = (issue(7, "opened", "MEMBER", ANN), issue(7, "labeled", "MEMBER", ANN));
	let answers = {
		let at = &at;
		let sent = (0..8).map(async |n| {
			let body = [&opened, &labeled][n / 2 % 2].to_string();
			at.post(n % 2, "issues", Some(sign_for_github(&at.secret, body.as_bytes())), body).await
		});
		futures_util::future::try_join_all(sent).await?
	};
	let answers: Vec<_> = answers.into_iter().map(made).collect();
	let work = at.work().await?;
	assert_eq!(work.len(), 1, "{work:?}");
	assert!(answers.iter().all(|(_, id)| *id == work[0].id), "{answers:?}");
	for outcome in [FiringOutcome::Created, FiringOutcome::AlreadyOpen] {
		// Whichever came first, and each of its repeats has the same answer.
		assert_eq!(answers.iter().filter(|(said, _)| *said == outcome).count(), 4, "{answers:?}");
	}
	assert_eq!(at.fires().await?, 1);

	let item = at.item(&work[0].id).await?;
	assert_eq!((item.title.as_str(), item.status), ("Fix an issue #7", Status::Queued));
	assert_eq!((item.created_by, item.assignee.is_some()), (Actor::Trigger(at.trigger.clone()), true));
	let address = "https://github.com/acme/website/issues/7";
	assert_eq!((item.resources[0].kind.as_str(), item.resources[0].uri.as_str()), ("github_issue", address));
	let input: GithubIssue = serde_json::from_value(item.input.ok_or("no input")?)?;
	assert_eq!((input.title.as_str(), input.body.as_str(), input.number), ("It is slow", "Since today", 7));
	assert_eq!((input.author.as_deref(), input.association.as_str()), (Some("ann"), "member"));
	let of = async |number: u64| -> Outcome<usize> {
		let query = WorkItemQuery { involves_id: Some(format!("{}/{number}", at.trigger)), ..Default::default() };
		Ok(at.person().list_work_items(at.id(), &query).await?.items.len())
	};
	assert_eq!((of(7).await?, of(8).await?), (1, 0));

	// Another issue is other work, and the same one is new work once the first is over.
	assert_eq!(made(at.send(&issue(8, "opened", "OWNER", ANN)).await?).0, FiringOutcome::Created);
	let close = Close { outcome: CloseAs::Rejected, reason: "Not now".into() };
	at.person().close_work_item(at.id(), &item.id, &close, &random()).await?;
	assert_eq!(made(at.send(&opened).await?).1, item.id, "a repeat has the first answer");
	let (outcome, again) = made(at.send(&issue(7, "reopened", "MEMBER", BEN)).await?);
	assert_eq!((outcome, again != item.id, of(7).await?), (FiringOutcome::Created, true, 2));

	// Nothing that GitHub sent stands outside the sealed text, and no log has it.
	assert!(
		!at.guild.log().iter().any(|line| line.contains("slow") || line.contains("acme") || line.contains("ann\""))
	);
	assert_eq!(at.guild.logged(DELIVERY), 11);
	at.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_issue_of_a_stranger_waits_until_a_person_wants_it() -> Outcome {
	let at = Repository::new(1, source()).await?;
	let inbox = async || Outcome::Ok(at.person().list_inbox(&InboxQuery::default()).await?.items.len());
	let (outcome, listed) = made(at.send(&issue(7, "opened", "NONE", ANN)).await?);
	let item = at.item(&listed).await?;
	assert_eq!((outcome, item.status, inbox().await?), (FiringOutcome::Created, Status::Backlog, 0));
	// An issue form put the label on it, or a program did. Someone reopened it.
	let bot = changed(issue(7, "labeled", "NONE", 3), |message| message["sender"]["type"] = "Bot".into());
	for message in [issue(7, "labeled", "NONE", ANN), bot, issue(7, "reopened", "NONE", BEN)] {
		assert_eq!(made(at.send(&message).await?), (FiringOutcome::AlreadyOpen, listed.clone()), "{message}");
	}
	assert_eq!((at.item(&listed).await?.revision, at.guild.all("asks").await?.len()), (item.revision, 0));

	// The person has read it as it is now.
	let edited = |message: &mut Value| message["issue"]["body"] = "Since yesterday".into();
	let wanted = changed(issue(7, "labeled", "NONE", BEN), edited);
	assert_eq!(made(at.send(&wanted).await?), (FiringOutcome::Started, listed.clone()));
	let item = at.item(&listed).await?;
	assert_eq!((item.status, item.input.unwrap()["body"].clone()), (Status::Queued, json!("Since yesterday")));
	let run = at.office.worker(0).claim_work_item(at.id(), &listed, &claim(None), &random()).await?;
	assert_eq!(made(at.send(&issue(7, "labeled", "NONE", BEN)).await?), (FiringOutcome::AlreadyOpen, listed));
	assert_eq!(at.fires().await?, 2);
	drop(run);

	// The other way is in Guild.
	let (_, second) = made(at.send(&issue(8, "opened", "CONTRIBUTOR", ANN)).await?);
	let started = at.person().start_work_item(at.id(), &second, &random()).await?;
	assert_eq!((started.status, started.attempts), (Status::Queued, 0));

	// A person who asks for a new one gets it at once. Nobody else does with `ignore`.
	let now = at.person().get_trigger(at.id(), &at.trigger).await?;
	let strict = TriggerSource::Github(GithubIssues { others: GithubOthers::Ignore, authors: vec![], ..source() });
	let strict = UpdateTrigger { source: Some(strict), ..Default::default() };
	at.person().update_trigger(at.id(), &at.trigger, now.revision, &strict, &random()).await?;
	assert_eq!(reason(at.send(&issue(9, "opened", "OWNER", ANN)).await?), Some(LeftOut::Author));
	let (outcome, third) = made(at.send(&issue(9, "labeled", "NONE", BEN)).await?);
	assert_eq!((outcome, at.item(&third).await?.status), (FiringOutcome::Created, Status::Queued));
	at.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_issue_takes_back_only_what_nobody_had() -> Outcome {
	let at = Repository::new(1, source()).await?;
	let closed = |number| issue(number, "closed", "NONE", ANN);
	let (_, listed) = made(at.send(&issue(7, "opened", "NONE", ANN)).await?);
	assert_eq!(made(at.send(&closed(7)).await?), (FiringOutcome::Withdrawn, listed.clone()));
	assert_eq!(at.item(&listed).await?.status, Status::Canceled);
	assert_eq!(reason(at.send(&closed(8)).await?), Some(LeftOut::Event), "it has no work");
	// Someone tidies up and puts the label on issues that are closed.
	let tidied =
		|association| changed(issue(7, "labeled", association, BEN), |m| m["issue"]["state"] = "closed".into());
	for association in ["OWNER", "NONE"] {
		assert_eq!(reason(at.send(&tidied(association)).await?), Some(LeftOut::Event));
	}
	assert_eq!(at.work().await?.len(), 1);
	// Reopened, it waits again.
	let (outcome, again) = made(at.send(&issue(7, "reopened", "NONE", ANN)).await?);
	assert_eq!((outcome, at.item(&again).await?.status), (FiringOutcome::Created, Status::Backlog));

	// Work that someone has begun with goes on, and so does what is on its way to an agent.
	let (_, begun) = made(at.send(&issue(9, "opened", "OWNER", ANN)).await?);
	assert_eq!(reason(at.send(&closed(9)).await?), Some(LeftOut::Event));
	let worker = at.office.worker(0);
	let claimed = worker.claim_work_item(at.id(), &begun, &claim(None), &random()).await?;
	let late = changed(closed(9), |message| message["sender"]["id"] = BEN.into());
	assert_eq!(reason(at.send(&late).await?), Some(LeftOut::Event));
	assert_eq!(at.item(&begun).await?.status, Status::Working);
	let release = Release { reason: "Later".into(), counts: false, continuation: None, usage: None };
	worker.release_run(&Held::from(&claimed), &release, &random()).await?;
	at.person().shelve_work_item(at.id(), &begun, &random()).await?;
	assert_eq!(reason(at.send(&changed(late, |m| m["sender"]["id"] = 3.into())).await?), Some(LeftOut::Event));
	assert_eq!(at.item(&begun).await?.status, Status::Backlog);
	at.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_is_no_work_leaves_nothing() -> Outcome {
	let at = Repository::new(1, source()).await?;
	let kinds = ["work_items", "events", "firings", "triggers", "audit", "workspaces"];
	let before = at.guild.snapshot(kinds).await?;
	let ping =
		json!({ "zen": "Keep it simple", "hook_id": 1, "repository": { "full_name": "acme/website" } }).to_string();
	let ping = at.post(0, "ping", Some(sign_for_github(&at.secret, ping.as_bytes())), ping).await?;
	assert_eq!(reason(ping), Some(LeftOut::Ping));
	let good = || issue(7, "opened", "OWNER", ANN);
	for (message, wanted) in [
		(changed(good(), |m| m["repository"]["full_name"] = "acme/other".into()), LeftOut::Repository),
		(issue(7, "edited", "OWNER", ANN), LeftOut::Event),
		(changed(good(), |m| m["issue"]["updated_at"] = days_ago(8)), LeftOut::TooOld),
		(changed(good(), |m| m["issue"]["labels"] = json!([])), LeftOut::Label),
		(changed(issue(7, "labeled", "OWNER", BEN), |m| m["label"]["name"] = "bug".into()), LeftOut::Label),
	] {
		assert_eq!(reason(at.send(&message).await?), Some(wanted), "{message}");
	}
	// They use up nothing either, so a label on a hundred issues does not hold up the next one.
	let edited = issue(7, "edited", "OWNER", ANN);
	for answer in few_at_a_time((0..100).map(|_| at.send(&edited))).await? {
		assert_eq!(reason(answer), Some(LeftOut::Event));
	}

	let body = good().to_string();
	let signature = |secret: &str| Some(sign_for_github(secret, body.as_bytes()));
	let invalid = |answer: Answer| answer.expect_err("it is refused").1.map(|problem| (problem.status, problem.code));
	for wrong in [None, signature("another"), Some("sha256=00".into()), signature(&at.secret[6..])] {
		let answer = at.post(0, "issues", wrong.clone(), body.clone()).await?;
		assert_eq!(invalid(answer), Some((401, ErrorCode::SignatureInvalid)), "{wrong:?}");
	}
	let other = body.replace("slow", "fast");
	assert_eq!(
		invalid(at.post(0, "issues", signature(&at.secret), other).await?),
		Some((401, ErrorCode::SignatureInvalid))
	);
	let form = "payload=%7B%7D".to_owned();
	let answer = at.post(0, "issues", Some(sign_for_github(&at.secret, form.as_bytes())), form).await?;
	let problem = answer.expect_err("a form").1.ok_or("no problem")?;
	assert_eq!((problem.status, problem.code), (400, ErrorCode::InvalidRequest));
	let choose = "This is a form. Choose the content type `application/json` for this webhook at GitHub";
	assert_eq!((problem.detail.as_str(), problem.errors[0].message.as_str()), (choose, choose));
	assert_eq!(at.guild.snapshot(kinds).await?, before);
	at.clean().await
}

/// GitHub sends a message again for 3 days if someone asks for it. Guild remembers each for 7.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_comes_days_later_still_counts() -> Outcome {
	let at = Repository::new(1, source()).await?;
	let missed = changed(issue(7, "opened", "OWNER", ANN), |message| message["issue"]["updated_at"] = days_ago(3));
	let (outcome, item) = made(at.send(&missed).await?);
	assert_eq!(outcome, FiringOutcome::Created);
	let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
	at.person().close_work_item(at.id(), &item, &close, &random()).await?;
	assert_eq!(made(at.send(&missed).await?), (FiringOutcome::Created, item.clone()), "it created another one");
	assert_eq!(at.work().await?.len(), 1);

	// What Guild forgets is too old by then, so it never counts twice.
	let first = changed(missed, |message| message["issue"]["updated_at"] = days_ago(7));
	assert_eq!(reason(at.send(&first).await?), Some(LeftOut::TooOld));
	at.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn at_most_a_hundred_strangers_wait() -> Outcome {
	let at = Repository::new(1, source()).await?;
	let (_, listed) = made(at.send(&issue(1, "opened", "NONE", ANN)).await?);
	// The others only have to be counted.
	let items = at.guild.data().await?.collection::<Document>("work_items");
	let one = items.find_one(doc! { "i.involved": at.trigger.as_str() }).await?.ok_or("no work item")?;
	let copies = (2..=99).map(|n| {
		let mut copy = one.clone();
		copy.insert("_id", format!("copy/{n}"));
		copy
	});
	items.insert_many(copies).await?;
	assert_eq!(made(at.send(&issue(100, "opened", "NONE", ANN)).await?).0, FiringOutcome::Created);
	let next = issue(101, "opened", "NONE", ANN);
	assert_eq!(reason(at.send(&next).await?), Some(LeftOut::TooMany));
	assert_eq!(made(at.send(&issue(102, "opened", "OWNER", ANN)).await?).0, FiringOutcome::Created);
	assert_eq!(made(at.send(&issue(103, "labeled", "NONE", BEN)).await?).0, FiringOutcome::Created);
	// The same message counts once there is room.
	at.person().start_work_item(at.id(), &listed, &random()).await?;
	assert_eq!(made(at.send(&next).await?).0, FiringOutcome::Created);
	items.delete_many(doc! { "_id": { "$regex": "^copy/" } }).await?;
	at.clean().await
}

/// The backlog has room for a stranger's issue also then.
#[tokio::test(flavor = "multi_thread")]
async fn no_issue_starts_while_the_queue_is_full() -> Outcome {
	let at = Repository::with(1, source(), vec![("GUILD_MAX_QUEUED_WORK_ITEMS", "1".into())]).await?;
	let first = at.office.assign(0).await?.id;
	let (_, listed) = made(at.send(&issue(1, "opened", "NONE", ANN)).await?);
	let (label, own) = (issue(1, "labeled", "NONE", BEN), issue(2, "opened", "OWNER", ANN));
	let full = |answer: Answer| {
		let problem = answer.expect_err("there is no room").1.expect("no problem");
		assert_eq!((problem.status, problem.limit), (409, Some(StopReason::QueuedWorkItems)));
	};
	full(at.send(&label).await?);
	full(at.send(&own).await?);
	assert_eq!((at.item(&listed).await?.status, at.work().await?.len()), (Status::Backlog, 1));

	// The same message counts once there is room.
	let worker = at.office.worker(0);
	worker.claim_work_item(at.id(), &first, &claim(None), &random()).await?;
	assert_eq!(made(at.send(&label).await?), (FiringOutcome::Started, listed.clone()));
	full(at.send(&own).await?);
	worker.claim_work_item(at.id(), &listed, &claim(None), &random()).await?;
	assert_eq!(made(at.send(&own).await?).0, FiringOutcome::Created);
	at.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trigger_for_issues_follows_the_rules_of_triggers() -> Outcome {
	let at = Repository::new(1, source()).await?;
	let (id, person) = (at.id(), at.person());
	let whole = |change: fn(&mut GithubIssues)| {
		let mut source = source();
		change(&mut source);
		trigger(&at.office, source)
	};
	for (wanted, field) in [
		(whole(|source| source.label = None), "/source/label"),
		(whole(|source| source.label = Some("a\nb".into())), "/source/label"),
		(whole(|source| source.repository = "website".into()), "/source"),
		(whole(|source| source.repository = "https://github.com/acme/website".into()), "/source"),
		(whole(|source| source.events = vec![]), "/source"),
	] {
		let Err(Error::Refused(refusal)) = person.create_trigger(id, &wanted, &random()).await else {
			panic!("it must be refused: {wanted:?}");
		};
		assert_eq!(refusal.problem.code, ErrorCode::InvalidRequest);
		assert!(refusal.problem.errors[0].field.starts_with(field), "{refusal:?}");
	}
	// A filter with a mistake in its name would let too much in.
	let url = format!("{}/v1/workspaces/{id}/triggers", at.guild.url);
	for (name, value) in [("labels", json!(["agent"])), ("events", json!(["issue_opened", "issue_edited"]))] {
		let mut wanted = serde_json::to_value(whole(|_| ()))?;
		wanted["source"][name] = value;
		let call =
			reqwest::Client::new().post(&url).bearer_auth("dev-person-alice").header("idempotency-key", random());
		let call = call.header("content-type", "application/json").body(wanted.to_string());
		assert_eq!(call.send().await?.status(), 400, "{name}");
	}
	let least = json!({ "type": "github", "repository": "acme/website", "events": ["issue_opened"] });
	let TriggerSource::Github(least) = serde_json::from_value(least)? else { panic!("another kind") };
	assert_eq!((least.authors, least.others), (GithubAuthor::trusted(), GithubOthers::List));

	let now = person.get_trigger(id, &at.trigger).await?;
	assert_eq!(now.source, TriggerSource::Github(source()));
	let other = UpdateTrigger { source: Some(TriggerSource::Webhook), ..Default::default() };
	let refused = person.update_trigger(id, &at.trigger, now.revision, &other, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::InvalidState));

	// Another repository has its own issue 7.
	let first = made(at.send(&issue(7, "opened", "OWNER", ANN)).await?).1;
	let moved = TriggerSource::Github(GithubIssues { repository: "Acme/Shop".into(), ..source() });
	let moved = UpdateTrigger { source: Some(moved), ..Default::default() };
	let now = person.get_trigger(id, &at.trigger).await?;
	person.update_trigger(id, &at.trigger, now.revision, &moved, &random()).await?;
	assert_eq!(reason(at.send(&issue(8, "opened", "OWNER", ANN)).await?), Some(LeftOut::Repository));
	let there = |message: &mut Value| message["repository"]["full_name"] = "acme/shop".into();
	let (outcome, second) = made(at.send(&changed(issue(7, "opened", "OWNER", ANN), there)).await?);
	assert_eq!((outcome, first != second), (FiringOutcome::Created, true));

	// The secret can be replaced while messages arrive.
	let overlap = RotateSecret { overlap_seconds: Some(60) };
	let new = person.rotate_trigger_secret(id, &at.trigger, &overlap, &random()).await?.secret;
	let body = changed(issue(9, "opened", "OWNER", ANN), there).to_string();
	for secret in [&at.secret, &new] {
		let answer = at.post(0, "issues", Some(sign_for_github(secret, body.as_bytes())), body.clone()).await?;
		assert_eq!(made(answer).0, FiringOutcome::Created);
	}

	// The trigger can do no more than the person who made it.
	person.put_member(id, "bob", &PutMember::new("Bob", Role::Owner)).await?;
	let bob = client(&at.guild.url, "dev-person-bob");
	let stranger = made(at.send(&changed(issue(10, "opened", "NONE", ANN), there)).await?).1;
	bob.put_member(id, "alice", &PutMember::new("Alice", Role::Viewer)).await?;
	let refused = at.send(&changed(issue(10, "labeled", "NONE", BEN), there)).await?;
	assert_eq!(refused.expect_err("she may give no work").0, 404);
	assert!(!bob.get_trigger(id, &at.trigger).await?.enabled);
	assert_eq!(bob.get_work_item(id, stranger.as_str()).await?.status, Status::Backlog);
	at.clean().await
}
