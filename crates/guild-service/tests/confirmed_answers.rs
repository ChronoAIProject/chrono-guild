//! A person answers an ask outside Guild, such as in a private chat. NyxID is a stand-in here, and everything else is
//! real.

mod support;

use futures_util::future::join_all;
use guild_client::{
	AnswerToConfirm, Client, Error, Held,
	contract::{
		ask::*,
		common::*,
		confirmation::*,
		error::ErrorCode,
		ids::*,
		inbox::{AuditOutcome, AuditRecord},
		lifecycle::Status,
		org::*,
		runtime::*,
		work::*,
	},
};
use serde_json::{Value, json};
use support::{nyxid::NyxId, *};

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn text(text: &str) -> Answer {
	Answer::Question { text: text.into(), note: None }
}

fn decide(choice: Choice, assignee: Option<Assignee>) -> Answer {
	Answer::Decision { choice, assignee, note: "From my phone".into() }
}

struct Chat {
	nyxid: NyxId,
	guild: Guild,
	office: Office,
	alice: Party,
}

impl Chat {
	async fn open(agents: usize) -> Outcome<Self> {
		let nyxid = NyxId::start().await?;
		let mut guild = Guild::serve(&nyxid).await?;
		guild.settings.extend([
			("GUILD_NYXID_CLIENTS", "board, runner, chat".into()),
			("GUILD_NYXID_CONFIRMING_CLIENTS", "chat".into()),
			("GUILD_NYXID_SERVICE_ACCOUNTS", "svc".into()),
		]);
		guild.add().await?;
		guild.add().await?;
		let callers = [client(&guild.url, &nyxid.person("alice")), client(&guild.url, &nyxid.service("svc"))];
		let office = Office::open_as(callers, Delivery::Stream, agents, 9).await?;
		let alice = Party::Member(office.workspace.escalation_contact.clone());
		Ok(Self { nyxid, guild, office, alice })
	}

	fn id(&self) -> &WorkspaceId {
		&self.office.workspace.id
	}

	fn with(&self, token: &str) -> Client {
		client(&self.guild.url, token)
	}

	/// Sends what the client gets that NyxID made a token for these details.
	fn as_confirmed(&self, subject: &str, details: Value) -> Client {
		self.with(&self.nyxid.sign(&NyxId::confirmed_claims(subject, details)))
	}

	/// They confirm this answer, and the product sends it.
	async fn answers(&self, subject: &str, ask: &Ask, answer: Answer, confirmation: &str) -> Result<Ask, Error> {
		let answer = AnswerToConfirm::new(self.id(), ask, answer);
		let entry = answer.confirmed(ConfirmedBy::PrivateChat, confirmation);
		self.as_confirmed(subject, json!([entry])).send_confirmed(&answer, confirmation).await
	}

	/// The agent holds work, and asks this.
	async fn question(&self, to: &Party) -> Outcome<Ask> {
		let (item, worker) = (self.office.assign(0).await?, self.office.worker(0));
		let run = Held::from(&worker.claim_work_item(self.id(), &item.id, &claim(None), &random()).await?);
		let wanted = CreateAsk {
			to: to.clone(),
			text: "Which?".into(),
			choices: vec![],
			escalate_after_seconds: None,
			extensions: Default::default(),
		};
		Ok(worker.during(&run).create_ask(self.id(), &item.id, &wanted, &random()).await?)
	}

	/// The agent does not want this work, and nobody else can find someone. So whoever gave it decides.
	async fn declined(&self, by: &Client, agent: &AgentId) -> Outcome<(WorkItem, Ask)> {
		let work = CreateWorkItem { assignee: Some(Assignee::Agent(agent.clone())), ..self.office.task(0) };
		let item = by.create_work_item(self.id(), &work, &random()).await?;
		self.decline(&item, agent).await?;
		let ask = self.open_ask(&item).await?;
		assert!(matches!(ask.body, AskBody::Decision { reason: StopReason::Declined, .. }), "{ask:?}");
		Ok((item, ask))
	}

	async fn decline(&self, item: &WorkItem, agent: &AgentId) -> Outcome {
		let no = Decline { reason: "Not me".into() };
		self.office.runtime.as_agent(agent).decline_work_item(self.id(), &item.id, &no, &random()).await?;
		Ok(())
	}

	async fn open_ask(&self, item: &WorkItem) -> Outcome<Ask> {
		let about = AskQuery { work_item_id: Some(item.id.clone()), state: Some(AskState::Open), ..Default::default() };
		Ok(self.office.person.list_asks(self.id(), &about).await?.items.pop().ok_or("nobody is asked")?)
	}

	async fn read(&self, item: &WorkItem) -> Outcome<WorkItem> {
		Ok(self.office.person.get_work_item(self.id(), item.id.as_str()).await?)
	}

	/// The records about answers, the newest first.
	async fn records(&self) -> Outcome<Vec<AuditRecord>> {
		let all = PageQuery { limit: Some(200), cursor: None };
		let all = self.office.person.list_audit(self.id(), &all).await?.items;
		Ok(all.into_iter().filter(|record| record.operation == "answerAsk").collect())
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_answers_every_kind_of_ask_in_a_chat() -> Outcome {
	let chat = Chat::open(2).await?;
	let (id, office, alice) = (chat.id(), &chat.office, &chat.office.person);
	let mut asks = vec![];

	let ask = chat.question(&chat.alice).await?;
	let answered = chat.answers("alice", &ask, text("The blue one"), "msg-1").await?;
	assert_eq!((answered.state, &answered.answered_by), (AskState::Answered, &Some(chat.alice.clone())));
	assert_eq!(answered.answer, Some(text("The blue one")));
	asks.push(ask);

	let review = ReviewPolicy::Reviewer { reviewer: chat.alice.clone() };
	let item = alice.create_work_item(id, &CreateWorkItem { review, ..office.task(0) }, &random()).await?;
	let run = Held::from(&office.worker(0).claim_work_item(id, &item.id, &claim(None), &random()).await?);
	let result = Submission { summary: "Done".into(), output: None };
	let submit = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	office.worker(0).submit_run(&run, &submit, &random()).await?;
	let ask = chat.open_ask(&item).await?;
	let good = Answer::Review { verdict: Verdict::Approve, feedback: "Nice".into() };
	chat.answers("alice", &ask, good, "msg-2").await?;
	assert_eq!(chat.read(&item).await?.status, Status::Completed);
	asks.push(ask);

	let (item, ask) = chat.declined(alice, &office.agents[0].id).await?;
	let other = Assignee::Agent(office.agents[1].id.clone());
	chat.answers("alice", &ask, decide(Choice::Reassign, Some(other.clone())), "msg-3").await?;
	let now = chat.read(&item).await?;
	assert_eq!((now.status, now.assignee), (Status::Queued, Some(other)));
	asks.push(ask);
	let (item, ask) = chat.declined(alice, &office.agents[0].id).await?;
	chat.answers("alice", &ask, decide(Choice::Cancel, None), "msg-4").await?;
	assert_eq!(chat.read(&item).await?.status, Status::Canceled);
	asks.push(ask);

	// The coordinator cannot find someone either and passes it on.
	let coordinator = Some(Some(office.agents[1].id.clone()));
	let appoint = UpdateWorkspace { coordinator, coordinator_reads_all: true, ..Default::default() };
	alice.update_workspace(id, alice.get_workspace(id).await?.revision, &appoint, &random()).await?;
	let item = office.assign(0).await?;
	chat.decline(&item, &office.agents[0].id).await?;
	let ask = chat.open_ask(&item).await?;
	let pass = PassAsk { reason: PassReason::NeedsPerson, note: None, usage: None };
	let ask = office.worker(1).pass_ask(id, &ask.id, ask.revision, &pass, &random()).await?;
	assert!(matches!(ask.body, AskBody::Routing { .. }) && ask.to == chat.alice, "{ask:?}");
	let assignee = Assignee::Agent(office.agents[1].id.clone());
	let route = Answer::Routing { assignee: assignee.clone(), note: String::new() };
	chat.answers("alice", &ask, route, "msg-5").await?;
	assert_eq!(chat.read(&item).await?.assignee, Some(assignee));
	asks.push(ask);

	// At a page, she is signed in, and nothing has to be confirmed.
	let ask = chat.question(&chat.alice).await?;
	alice.answer_ask(id, &ask.id, &AnswerAsk { answer: text("Red"), usage: None }, &random()).await?;
	asks.push(ask);
	let records = chat.records().await?;
	let told: Vec<_> = records.iter().rev().map(|one| (one.target.as_str(), one.confirmation.clone())).collect();
	let by_chat = |n: usize| Confirmation { by: ConfirmedBy::PrivateChat, id: format!("msg-{n}") };
	let expected = asks.iter().enumerate().map(|(n, ask)| (ask.id.as_str(), (n < 5).then(|| by_chat(n + 1))));
	assert_eq!(told, expected.collect::<Vec<_>>());
	let hers = |one: &AuditRecord| one.subject == "alice" && one.outcome == AuditOutcome::Allowed;
	assert!(records.iter().all(hers), "{records:?}");
	chat.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_answer_that_they_confirmed_counts() -> Outcome {
	let chat = Chat::open(2).await?;
	let (id, office, nyxid) = (chat.id(), &chat.office, &chat.nyxid);
	office.person.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	let other = chat.question(&chat.alice).await?;
	// An agent passed this one on to her, so it is not at its first revision.
	let ask = chat.question(&Party::Agent(office.agents[1].id.clone())).await?;
	let pass = PassAsk { reason: PassReason::NeedsPerson, note: None, usage: None };
	let ask = office.worker(1).pass_ask(id, &ask.id, ask.revision, &pass, &random()).await?;
	assert_eq!((&ask.to, ask.revision), (&chat.alice, Revision(2)));

	let answer = AnswerToConfirm::new(id, &ask, text("The blue one"));
	let entry = json!(answer.confirmed(ConfirmedBy::PrivateChat, "msg-1"));
	let with = |field: &str, value: Value| {
		let mut entry = entry.clone();
		entry[field] = value;
		json!([entry])
	};
	let hers = |details: Value| chat.as_confirmed("alice", details);
	let fits = || hers(json!([entry]));
	let signed = |field: &str, value: Value| {
		let mut claims = NyxId::confirmed_claims("alice", json!([entry]));
		claims[field] = value;
		chat.with(&nyxid.sign(&claims))
	};
	let body = |body: String| AnswerToConfirm { body, ..answer.clone() };
	let (red, longer) = (body(answer.body.replace("blue", "red")), body(format!("{}\n", answer.body)));
	let elsewhere = AnswerToConfirm { ask_id: other.id.clone(), ..answer.clone() };
	let nowhere = AnswerToConfirm { workspace_id: serde_json::from_value(json!(swapped(id)))?, ..answer.clone() };
	let past = jiff::Timestamp::now().as_second() - 60;
	let withdrawn = nyxid.sign(&NyxId::confirmed_claims("alice", json!([entry])));
	nyxid.revoke_token(&withdrawn);
	let named_otherwise = |details: Value| {
		let token = nyxid.sign(&NyxId::confirmed_claims("alice", json!([entry])));
		nyxid.says_details(&token, details);
		chat.with(&token)
	};
	let own = |details: Value| {
		let mut claims = NyxId::claims(Some("board"), "alice");
		claims["authorization_details"] = details;
		chat.with(&nyxid.sign(&claims))
	};

	use ErrorCode::*;
	let cases: Vec<(&str, Client, &AnswerToConfirm, ErrorCode)> = vec![
		("another ask", fits(), &elsewhere, PersonRequired),
		("another workspace", fits(), &nowhere, PersonRequired),
		("an earlier revision", hers(with("ask_revision", json!(1))), &answer, RevisionMismatch),
		("a revision that is not there yet", hers(with("ask_revision", json!(3))), &answer, RevisionMismatch),
		("another body", fits(), &red, PersonRequired),
		("one more line break", fits(), &longer, PersonRequired),
		("an expired token", signed("exp", json!(past)), &answer, Unauthenticated),
		("a withdrawn token", chat.with(&withdrawn), &answer, Unauthenticated),
		("an agent", fits().as_agent(&office.agents[0].id), &answer, PersonRequired),
		("a runtime", fits().as_runtime(&office.runtime_id), &answer, PersonRequired),
		("someone else", chat.as_confirmed("bob", json!([entry])), &answer, Forbidden),
		("a stranger", chat.as_confirmed("mallory", json!([entry])), &answer, NotFound),
		("another client", signed("client_id", json!("runner")), &answer, Unauthenticated),
		("a token that is not delegated", signed("delegated", json!(false)), &answer, Unauthenticated),
		("her own sign-in with a limit", own(json!([entry])), &answer, Unauthenticated),
		("NyxID names another answer", named_otherwise(with("ask_revision", json!(3))), &answer, Unauthenticated),
		("NyxID names none", named_otherwise(json!([])), &answer, Unauthenticated),
		("no details", hers(json!([])), &answer, PersonRequired),
		("details of null", hers(Value::Null), &answer, PersonRequired),
		("details of no known form", hers(json!("guild_answer")), &answer, Unauthenticated),
		("two entries", hers(json!([entry, entry])), &answer, Unauthenticated),
		("another type", hers(with("type", json!("guild_review"))), &answer, Unauthenticated),
		("another condition", hers(with("not_on", json!("sunday"))), &answer, Unauthenticated),
		("another way to confirm", hers(with("confirmed_by", json!("a_robot"))), &answer, Unauthenticated),
	];
	let mut wrong = vec![];
	for (name, client, answer, expected) in &cases {
		let said = client.send_confirmed(answer, &random()).await;
		if said.as_ref().err().and_then(Error::code) != Some(*expected) {
			wrong.push(format!("{name}: {said:?}"));
		}
	}
	assert!(wrong.is_empty(), "{}", wrong.join("\n"));
	// NyxID is asked for each answer, also about a token that it said yes to just now.
	let twice = nyxid.sign(&NyxId::confirmed_claims("alice", json!([entry])));
	assert_eq!(code(chat.with(&twice).send_confirmed(&elsewhere, &random()).await), Some(PersonRequired));
	nyxid.revoke_token(&twice);
	assert_eq!(code(chat.with(&twice).send_confirmed(&answer, &random()).await), Some(Unauthenticated));
	nyxid.silence(true);
	assert_eq!(code(fits().send_confirmed(&answer, &random()).await), Some(IdentityUnavailable));
	nyxid.silence(false);
	for asked in [&ask, &other] {
		assert_eq!(office.person.get_ask(id, &asked.id).await?, *asked);
	}

	// Each try without a confirmation that fits is on record here, except the one in another workspace.
	let records = chat.records().await?;
	assert!(records.iter().all(|one| one.outcome == AuditOutcome::Denied && one.subject == "alice"), "{records:?}");
	let confirmed = records.iter().filter(|one| one.confirmation.is_some()).count();
	assert_eq!((records.len(), confirmed), (8, 6), "{records:?}");
	fits().send_confirmed(&answer, &random()).await?;
	chat.guild.clean().await
}

/// The same id with another end.
fn swapped(id: &WorkspaceId) -> String {
	let (start, end) = id.as_str().split_at(id.as_str().len() - 1);
	format!("{start}{}", if end == "0" { "1" } else { "0" })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_confirmed_answer_needs_the_role_that_they_have_now() -> Outcome {
	let chat = Chat::open(1).await?;
	let (id, office) = (chat.id(), &chat.office);
	let role = async |role| office.person.put_member(id, "bob", &PutMember::new("Bob", role)).await;
	let bob = Party::Member(role(Role::Admin).await?.id);
	let him = chat.with(&chat.nyxid.person("bob"));
	// Only admins may start this one, because it belongs to the workspace.
	chat.nyxid.make_operator("alice");
	let public = CreateRuntime {
		name: "Shared".into(),
		principal: Some("svc".into()),
		visibility: Some(RuntimeVisibility::Public),
		delivery: Delivery::Stream,
		external_id: None,
	};
	let public = office.person.create_runtime(&public, &random()).await?.runtime.id;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
	office.person.put_connection(id, &public, &scopes).await?;
	let shared: PutAgent = serde_json::from_value(json!({ "name": "Shared", "owner": { "type": "workspace" } }))?;
	let shared = office.runtime.put_agent(id, &public, "shared", &shared).await?;
	assert_eq!(shared.access, AgentAccess::Owner);
	let choose = || decide(Choice::Reassign, Some(Assignee::Agent(shared.id.clone())));

	let (first, ask) = chat.declined(&him, &shared.id).await?;
	assert_eq!(ask.to, bob);
	chat.answers("bob", &ask, choose(), "msg-1").await?;
	assert_eq!(chat.read(&first).await?.assignee, Some(Assignee::Agent(shared.id.clone())));
	let (second, ask) = chat.declined(&him, &shared.id).await?;
	role(Role::Member).await?;
	assert_eq!(code(chat.answers("bob", &ask, choose(), "msg-2").await), Some(ErrorCode::Forbidden));
	office.person.remove_member(id, "bob").await?;
	let refused = chat.answers("bob", &ask, decide(Choice::Cancel, None), "msg-3").await;
	assert_eq!(code(refused), Some(ErrorCode::NotFound));
	let left = chat.open_ask(&second).await?;
	assert_eq!((&left.id, &left.to), (&ask.id, &chat.alice));

	// It moved, so what she confirms now has to be for this revision.
	let old = Ask { revision: ask.revision, ..left.clone() };
	let refused = chat.answers("alice", &old, decide(Choice::Cancel, None), "msg-4").await;
	assert_eq!(code(refused), Some(ErrorCode::RevisionMismatch));
	chat.answers("alice", &left, decide(Choice::Cancel, None), "msg-5").await?;
	assert_eq!(chat.read(&second).await?.status, Status::Canceled);
	chat.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_confirmed_answer_that_is_sent_again_is_the_same_answer() -> Outcome {
	let chat = Chat::open(1).await?;
	let id = chat.id();
	let ask = chat.question(&chat.alice).await?;
	// Six at once, each with a token of its own for the same confirmation, through both replicas.
	let all = join_all((0..6).map(|_| async {
		loop {
			match chat.answers("alice", &ask, text("Blue"), "msg-1").await {
				Err(error) if error.repeat().is_some() => tokio::time::sleep(error.repeat().unwrap()).await,
				said => return said,
			}
		}
	}));
	let mut said = all.await.into_iter().collect::<Result<Vec<_>, _>>()?;
	said.push(chat.answers("alice", &ask, text("Blue"), "msg-1").await?);
	assert_eq!(said[0].answer, Some(text("Blue")));
	assert!(said.iter().all(|one| *one == said[0]), "{said:?}");
	assert_eq!(chat.records().await?.len(), 1);

	let refused = chat.answers("alice", &ask, text("Red"), "msg-1").await;
	assert_eq!(code(refused), Some(ErrorCode::IdempotencyConflict));
	assert_eq!(code(chat.answers("alice", &ask, text("Red"), "msg-2").await), Some(ErrorCode::AlreadyAnswered));
	assert_eq!(chat.office.person.get_ask(id, &ask.id).await?, said[0]);
	chat.guild.clean().await
}

/// A deployment that names no such client has nothing of this.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_setting_no_confirmation_counts() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.settings.push(("GUILD_NYXID_CONFIRMING_CLIENTS", "chat".into()));
	assert!(guild.add().await.is_err(), "the client is not in GUILD_NYXID_CLIENTS");
	guild.settings.extend([
		("GUILD_NYXID_CLIENTS", "board, chat".into()),
		("GUILD_NYXID_CONFIRMING_CLIENTS", String::new()),
		("GUILD_NYXID_SERVICE_ACCOUNTS", "svc".into()),
	]);
	guild.add().await?;
	let callers = [client(&guild.url, &nyxid.person("alice")), client(&guild.url, &nyxid.service("svc"))];
	let office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	let alice = Party::Member(office.workspace.escalation_contact.clone());
	let chat = Chat { nyxid, guild, office, alice };
	let ask = chat.question(&chat.alice).await?;
	assert_eq!(code(chat.answers("alice", &ask, text("Blue"), "msg-1").await), Some(ErrorCode::Unauthenticated));
	let ordinary = chat.as_confirmed("alice", json!([]));
	let refused =
		ordinary.answer_ask(chat.id(), &ask.id, &AnswerAsk { answer: text("Blue"), usage: None }, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::PersonRequired));
	assert_eq!(chat.office.person.get_ask(chat.id(), &ask.id).await?, ask);
	chat.guild.clean().await
}

/// Beside an assertion that names an agent key, no person counts.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_key_beside_it_does_not_count_as_the_person() -> Outcome {
	let chat = Chat::open(1).await?;
	let ask = chat.question(&chat.alice).await?;
	let (_, key) = chat.nyxid.agent_key("alice");
	let answer = AnswerToConfirm::new(chat.id(), &ask, text("Blue"));
	let entry = json!([answer.confirmed(ConfirmedBy::PrivateChat, "msg-1")]);
	let token = chat.nyxid.sign(&NyxId::confirmed_claims("alice", entry));
	let send = async |assertion: Value| {
		let request = reqwest::Client::new().post(format!(
			"{}/v1/workspaces/{}/asks/{}/answer",
			chat.guild.url,
			chat.id(),
			ask.id
		));
		let request = request.bearer_auth(&token).header("x-nyxid-identity-token", chat.nyxid.sign(&assertion));
		let request = request.header("idempotency-key", random()).header("content-type", "application/json");
		Outcome::Ok(request.body(answer.body.clone()).send().await?.status().as_u16())
	};
	assert_eq!(send(NyxId::key_claims(&key, "alice")).await?, 401);
	assert_eq!(send(NyxId::assertion_claims("bob")).await?, 401);
	assert_eq!(send(NyxId::assertion_claims("alice")).await?, 200);
	chat.guild.clean().await
}
