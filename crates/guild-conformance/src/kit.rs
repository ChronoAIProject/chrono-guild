//! What every check needs: callers, a workspace of its own, and a receiver for pushes.

use std::{
	collections::HashMap,
	str::FromStr,
	sync::{Arc, Mutex},
	time::Duration,
};

use anyhow::{Context, bail, ensure};
use axum::{
	Router,
	body::Bytes,
	extract::{Path, State},
	http::{HeaderMap, StatusCode},
	routing::post,
};
use guild_client::{
	Client, Credential, Error, Push,
	contract::{
		common::Assignee,
		error::{Conflict, ErrorCode},
		event::{Event, EventBody},
		operation::EventQuery,
		org::{CreateWorkspace, Owner, Workspace},
		request::Received,
		runtime::*,
		signing::Secret,
		work::{CreateWorkItem, WorkItem},
	},
};
use tokio::sync::Notify;

#[derive(Clone)]
pub struct Login {
	pub subject: String,
	token: String,
}

impl std::fmt::Display for Login {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{}={}", self.subject, self.token)
	}
}

impl FromStr for Login {
	type Err = &'static str;

	fn from_str(text: &str) -> Result<Self, Self::Err> {
		let (subject, token) = text.split_once('=').ok_or("expected subject=token")?;
		Ok(Self { subject: subject.into(), token: token.into() })
	}
}

impl Login {
	pub fn token(&self) -> &str {
		&self.token
	}
}

/// A caller that only some deployments have. An empty text means that there is none.
#[derive(Clone)]
pub struct MaybeLogin(Option<Login>);

impl std::fmt::Display for MaybeLogin {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		self.0.as_ref().map_or(Ok(()), |login| login.fmt(f))
	}
}

impl FromStr for MaybeLogin {
	type Err = &'static str;

	fn from_str(text: &str) -> Result<Self, Self::Err> {
		Ok(Self(if text.is_empty() { None } else { Some(text.parse()?) }))
	}
}

/// Why a check could not run. It is no failure.
#[derive(Debug)]
pub struct Skipped(pub &'static str);

impl std::fmt::Display for Skipped {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.0)
	}
}

impl std::error::Error for Skipped {}

pub fn client(url: &str, login: Option<&Login>) -> anyhow::Result<Client> {
	let http = reqwest::Client::builder().timeout(Duration::from_secs(20)).build()?;
	Ok(Client::new(http, url, login.map(|l| Credential::Bearer(l.token.clone()))))
}

pub struct Kit {
	pub url: String,
	pub identity_secret: String,
	pub anonymous: Client,
	pub person: (Login, Client),
	pub other_person: (Login, Client),
	pub runtime: (Login, Client),
	pub other_runtime: (Login, Client),
	administrator: Option<(Login, Client)>,
	spend_reporter: Option<(Login, Client)>,
	receiver: Arc<Receiver>,
	push_url: String,
}

impl Kit {
	pub async fn start(args: &crate::Args) -> anyhow::Result<Arc<Self>> {
		let receiver = Arc::new(Receiver::default());
		let listener = tokio::net::TcpListener::bind(args.listen).await?;
		let push_url =
			args.push_url.clone().map_or_else(|| Ok(format!("http://{}", listener.local_addr()?)), anyhow::Ok)?;
		let router = Router::new().route("/{box}", post(arrive)).with_state(receiver.clone());
		tokio::spawn(async move { axum::serve(listener, router).await });
		let login = |login: &Login| anyhow::Ok((login.clone(), client(&args.url, Some(login))?));
		let kit = Self {
			url: args.url.clone(),
			identity_secret: args.identity_secret.clone(),
			anonymous: client(&args.url, None)?,
			person: login(&args.person)?,
			other_person: login(&args.other_person)?,
			runtime: login(&args.runtime)?,
			other_runtime: login(&args.other_runtime)?,
			administrator: args.administrator.0.as_ref().map(login).transpose()?,
			spend_reporter: args.spend_reporter.0.as_ref().map(login).transpose()?,
			receiver,
			push_url: push_url.trim_end_matches('/').to_owned(),
		};
		kit.anonymous.get_readiness().await.with_context(|| format!("no Guild is ready at {}", args.url))?;
		Ok(Arc::new(kit))
	}

	pub fn administrator(&self) -> Result<&Client, Skipped> {
		self.administrator.as_ref().map(|(_, client)| client).ok_or(Skipped("nobody is named in `--administrator`"))
	}

	pub fn spend_reporter(&self) -> Result<&(Login, Client), Skipped> {
		self.spend_reporter.as_ref().ok_or(Skipped("nobody is named in `--spend-reporter`"))
	}

	pub fn new_workspace(&self) -> CreateWorkspace {
		CreateWorkspace {
			organization_access: None,
			questions_to_people: None,
			owner: Owner::Person(self.person.0.subject.clone()),
			name: "Conformance check".into(),
			key_prefix: format!("C{}", &key().to_uppercase()[..8]),
			spend_unit: None,
			limits: Default::default(),
			external_id: None,
			extensions: Default::default(),
		}
	}

	/// A workspace with one connected runtime and one agent.
	pub async fn office(self: &Arc<Self>) -> anyhow::Result<Office> {
		let workspace = self.person.1.create_workspace(&self.new_workspace(), &key()).await?;
		let desk = self.desk(&workspace, &self.runtime, 0).await?;
		let agent = desk.hire("worker", &self.person.0).await?;
		Ok(Office { kit: self.clone(), workspace, desk, agent })
	}

	/// Creates a runtime and connects it. The receiver answers its first `failures` pushes with 500.
	pub async fn desk(&self, to: &Workspace, login: &(Login, Client), failures: u32) -> anyhow::Result<Desk> {
		self.desk_by(&self.person.1, None, to, login, failures).await
	}

	/// The same for a runtime that brings agents of everyone, and of the workspace. Archive it at the end, because
	/// every workspace can see it.
	pub async fn public_desk(&self, to: &Workspace, login: &(Login, Client)) -> anyhow::Result<Desk> {
		self.desk_by(self.administrator()?, Some(RuntimeVisibility::Public), to, login, 0).await
	}

	async fn desk_by(
		&self,
		maker: &Client,
		visibility: Option<RuntimeVisibility>,
		to: &Workspace,
		login: &(Login, Client),
		failures: u32,
	) -> anyhow::Result<Desk> {
		let inbox = key();
		let wanted = CreateRuntime {
			name: "Conformance check".into(),
			principal: Some(login.0.subject.clone()),
			visibility,
			delivery: Delivery::Push { url: format!("{}/{inbox}", self.push_url), max_batch: None },
			external_id: None,
		};
		let made = maker.create_runtime(&wanted, &key()).await?;
		let secret = made.signing_secret.context("`push` delivery came without a signing secret")?.secret;
		let new = Inbox {
			failures,
			secrets: vec![Secret::parse(&secret)?],
			attempts: vec![],
			pushes: vec![],
			refused: vec![],
		};
		self.receiver.inboxes.lock().unwrap().insert(inbox.clone(), new);
		let scopes = vec![Scope::AgentsManage, Scope::WorkPerform];
		self.person.1.put_connection(&to.id, &made.runtime.id, &PutConnection::new(scopes)).await?;
		Ok(Desk {
			workspace: to.id.clone(),
			client: login.1.clone(),
			runtime: made.runtime,
			inbox,
			receiver: self.receiver.clone(),
		})
	}
}

pub struct Office {
	pub kit: Arc<Kit>,
	pub workspace: Workspace,
	pub desk: Desk,
	pub agent: Agent,
}

impl Office {
	pub fn person(&self) -> &Client {
		&self.kit.person.1
	}

	/// Calls as the agent.
	pub fn worker(&self) -> Client {
		self.desk.client.as_agent(&self.agent.id)
	}

	pub fn task(&self) -> CreateWorkItem {
		task(Some(Assignee::Agent(self.agent.id.clone())))
	}

	pub async fn assign(&self, task: &CreateWorkItem) -> anyhow::Result<WorkItem> {
		Ok(self.person().create_work_item(&self.workspace.id, task, &key()).await?)
	}
}

pub fn task(assignee: Option<Assignee>) -> CreateWorkItem {
	CreateWorkItem {
		title: "Check the core set".into(),
		goal: "Show that the rules hold".into(),
		acceptance_criteria: vec![],
		expected_values: vec![],
		priority: Default::default(),
		labels: vec![],
		department_id: None,
		project_id: None,
		parent_id: None,
		blocked_by: vec![],
		participants: vec![],
		assignee,
		originator_subject: None,
		creator_ref: None,
		follows_id: None,
		checks_id: None,
		blocker_failed: None,
		on_failure: None,
		review: Default::default(),
		due_at: None,
		not_before: None,
		resources: vec![],
		input: None,
		limits: Default::default(),
		start: true,
		extensions: Default::default(),
	}
}

/// One runtime's connection to one workspace.
pub struct Desk {
	pub workspace: guild_client::contract::ids::WorkspaceId,
	pub client: Client,
	pub runtime: Runtime,
	inbox: String,
	receiver: Arc<Receiver>,
}

pub fn agent_named(name: &str, owner: &Login) -> PutAgent {
	PutAgent {
		name: name.into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person(owner.subject.clone()),
		access: None,
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: None,
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	}
}

impl Desk {
	pub async fn hire(&self, name: &str, owner: &Login) -> anyhow::Result<Agent> {
		Ok(self.client.put_agent(&self.workspace, &self.runtime.id, name, &agent_named(name, owner)).await?)
	}

	/// Every accepted event so far, without repeats, in the order of arrival.
	pub fn events(&self) -> anyhow::Result<Vec<Event>> {
		let inboxes = self.receiver.inboxes.lock().unwrap();
		let inbox = &inboxes[&self.inbox];
		if let Some(problem) = inbox.refused.first() {
			bail!("a push was not valid: {problem}");
		}
		let mut events: Vec<Event> = Vec::new();
		for event in inbox.pushes.iter().flat_map(|p| &p.events) {
			let Received::Known(event) = event else { continue };
			if !events.iter().any(|e| e.id == event.id) {
				events.push((**event).clone());
			}
		}
		Ok(events)
	}

	/// Waits until Guild knows that every event so far has arrived. Then no push is on its way.
	pub async fn caught_up(&self, person: &Client) -> anyhow::Result<()> {
		let mut query = EventQuery { limit: Some(200), ..Default::default() };
		let newest = loop {
			let slice = person.list_events(&self.workspace, &query).await?;
			if !slice.more {
				break slice.through;
			}
			query.after = Some(slice.through);
		};
		let wait = async {
			loop {
				let connections = person.list_connections(&self.workspace, &Default::default()).await?.items;
				let mine = connections.iter().find(|one| one.runtime_id == self.runtime.id);
				if mine.context("the connection is not listed")?.acknowledged >= newest {
					return Ok(());
				}
				tokio::time::sleep(Duration::from_millis(50)).await;
			}
		};
		tokio::time::timeout(Duration::from_secs(15), wait).await.context("events wait for 15 seconds")?
	}

	/// From now on a push needs this secret.
	pub fn only_trust(&self, secret: &str) -> anyhow::Result<()> {
		let secret = Secret::parse(secret)?;
		let mut inboxes = self.receiver.inboxes.lock().unwrap();
		inboxes.get_mut(&self.inbox).context("the runtime has no inbox")?.secrets = vec![secret];
		Ok(())
	}

	/// The delivery id and body of each attempt, and whether it was accepted.
	pub fn attempts(&self) -> Vec<(String, Bytes, bool)> {
		self.receiver.inboxes.lock().unwrap()[&self.inbox].attempts.clone()
	}

	/// Waits for an event that is about `subject` and fits.
	pub async fn event<T>(
		&self,
		what: &str,
		subject: &str,
		seconds: u64,
		mut fits: impl FnMut(&EventBody) -> Option<T>,
	) -> anyhow::Result<T> {
		let wait = async {
			loop {
				let arrived = self.receiver.arrived.notified();
				let events = self.events()?;
				if let Some(found) = events.iter().filter(|e| e.subject == subject).find_map(|e| fits(&e.body)) {
					return Ok(found);
				}
				let _ = tokio::time::timeout(Duration::from_millis(500), arrived).await;
			}
		};
		tokio::time::timeout(Duration::from_secs(seconds), wait)
			.await
			.with_context(|| format!("no event within {seconds} seconds: {what}"))?
	}

	/// Waits for this offer of the work item. Offers are numbered from 1.
	pub async fn offer(&self, item: &WorkItem, least: u64, seconds: u64) -> anyhow::Result<()> {
		self.event("work_item.offered", item.id.as_str(), seconds, |body| match body {
			EventBody::WorkItemOffered(offer) if offer.offer >= least => Some(()),
			_ => None,
		})
		.await
	}
}

#[derive(Default)]
struct Receiver {
	inboxes: Mutex<HashMap<String, Inbox>>,
	arrived: Notify,
}

struct Inbox {
	failures: u32,
	secrets: Vec<Secret>,
	attempts: Vec<(String, Bytes, bool)>,
	pushes: Vec<Push>,
	refused: Vec<String>,
}

async fn arrive(
	State(receiver): State<Arc<Receiver>>,
	Path(name): Path<String>,
	headers: HeaderMap,
	body: Bytes,
) -> StatusCode {
	let mut inboxes = receiver.inboxes.lock().unwrap();
	let Some(inbox) = inboxes.get_mut(&name) else { return StatusCode::NOT_FOUND };
	let push = match guild_client::receive(&inbox.secrets, &headers, &body, jiff::Timestamp::now().as_second()) {
		Ok(push) => push,
		Err(error) => {
			inbox.refused.push(error.to_string());
			return StatusCode::UNAUTHORIZED;
		}
	};
	let accept = inbox.failures == 0;
	inbox.attempts.push((push.delivery_id.clone(), body, accept));
	if !accept {
		inbox.failures -= 1;
		return StatusCode::INTERNAL_SERVER_ERROR;
	}
	inbox.pushes.push(push);
	receiver.arrived.notify_waiters();
	StatusCode::NO_CONTENT
}

/// A new idempotency key.
pub fn key() -> String {
	let mut bytes = [0; 16];
	getrandom::fill(&mut bytes).expect("the system has random numbers");
	bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn refused<T>(what: &str, outcome: Result<T, Error>, code: ErrorCode) -> anyhow::Result<()> {
	conflict(what, outcome, code).map(drop)
}

/// The same, and because of this status or state.
pub fn is<T>(what: &str, outcome: Result<T, Error>, code: ErrorCode, status: &str) -> anyhow::Result<()> {
	let found = conflict(what, outcome, code)?.status;
	ensure!(found.as_deref() == Some(status), "{what}: expected the status `{status}`, got {found:?}");
	Ok(())
}

/// What the refusal says that a program can act on. It must have what each refusal with its code has.
pub fn conflict<T>(what: &str, outcome: Result<T, Error>, code: ErrorCode) -> anyhow::Result<Conflict> {
	let error = match outcome {
		Ok(_) => bail!("{what} succeeded, expected `{}`", code.as_str()),
		Err(Error::Refused(refusal)) if refusal.problem.code == code => refusal,
		Err(error) => bail!("{what}: expected `{}`, got {error}", code.as_str()),
	};
	let conflict = error.problem.conflict.unwrap_or_default();
	let complete = match code {
		ErrorCode::RevisionMismatch => conflict.revision.is_some(),
		ErrorCode::NotClaimable | ErrorCode::AlreadyAnswered => conflict.status.is_some(),
		ErrorCode::EventsGone => conflict.oldest.is_some() && conflict.newest.is_some(),
		_ => true,
	};
	ensure!(complete, "{what}: `{}` came with {conflict:?}", code.as_str());
	Ok(conflict)
}
