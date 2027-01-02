//! Calls Guild's core operations, follows its event streams and checks the events that it pushes.
//!
//! The types are the contract's own, in [`contract`]. This crate never retries, sleeps or starts a task.
//! [`Error::repeat`] says when the same call may be sent again. [`outbox`] keeps the calls that must not be
//! lost.

mod confirm;
pub mod outbox;
mod push;
mod stream;

use std::time::Duration;

pub use confirm::{AnswerToConfirm, RequestToConfirm};
pub use guild_contract as contract;
use guild_contract::{
	ask::{AnswerAsk, Ask, AskQuery, CreateAsk, PassAsk},
	common::{ExternalIdQuery, Fence, NewArtifact, Page, PageQuery, Revision},
	contracts::{
		ApproveContract, BuiltInContract, ChainEntry, Contract, ContractGraph, ContractQuery, ContractRun,
		ContractVersion, CreateContract, MoveContractRun, PublishContractVersion, StartContract, Verification,
	},
	erasure::{CreateErasure, Erasure, FindPersonRecords, PersonRecord},
	error::{ErrorCode, Problem},
	event::{EventSlice, EventsGone},
	identity::ClearIdentity,
	ids::{
		AgentId, AskId, CommentId, ContractId, DepartmentId, ErasureId, GuidanceId, InboxEntryId, InvitationId,
		ProjectId, RunId, RuntimeId, StreamId, TriggerId, WorkItemId, WorkspaceId,
	},
	inbox::{AuditRecord, InboxEntry, InboxQuery, InboxState, Me, Readiness, UpdateInboxEntry},
	operation::{EventQuery, Method, OPERATIONS, StreamQuery},
	org::{
		CreateDepartment, CreateInvitation, CreateProject, CreateWorkspace, Department, FindWorkspaces,
		FoundWorkspaces, Invitation, InvitationPreview, InvitationToken, Member, MyWorkspaces, NewInvitation,
		PeriodUse, PeriodUseQuery, Project, PutMember, RemoveMember, StopWorkspace, StoppedWorkspace, UpdateDepartment,
		UpdateProject, UpdateWorkspace, Workspace,
	},
	runtime::{
		Acknowledge, Agent, AgentQuery, ArchiveAgentQuery, ConfirmStream, Connection, CreateAgent, CreateRuntime,
		IssuedSecret, MoveAgent, PutAgent, PutConnection, RotateSecret, Runtime, RuntimeAndSecret, SeekConnection,
		UpdateAgent, UpdateRuntime,
	},
	trigger::{CreateTrigger, CreatedTrigger, Trigger, UpdateTrigger},
	usage::{ReportSpend, SpendReported, UsageQuery, UsageReport, WorkStatsQuery, WorkStatsReport},
	view::{Team, WorkTree},
	work::{
		AppendLog, Artifact, Assign, Briefing, Claim, Close, Comment, CommentQuery, CreateComment, CreateWorkItem,
		Decline, Fail, Guidance, GuidanceQuery, HandOff, Heartbeat, HistoryEntry, LogPosition, LogQuery, LogSlice,
		Pause, Release, Resume, Run, SendGuidance, SentGuidance, Submit, UpdateWorkItem, WorkItem, WorkItemQuery,
	},
};
pub use push::{Push, PushError, receive};
use reqwest::{RequestBuilder, Response, StatusCode, header::HeaderValue};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
pub use stream::{Events, Heard, LogEntries, Reconnect};

/// Guild said no.
#[derive(Debug)]
pub struct Refusal {
	pub problem: Problem,
	pub retry_after: Option<Duration>,
	about_run: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
	/// Branch on `problem.code`. For one that is newer than this crate it is `Unknown`. Then go by `problem.status`.
	#[error("{} ({}): {}", .0.problem.code.as_str(), .0.problem.status, .0.problem.detail)]
	Refused(Box<Refusal>),
	/// Not from Guild, or a success other than the one that the contract declares for the call. Even with a 2xx status,
	/// do not treat the call as done.
	#[error("answered {status}, request {}", .request_id.as_deref().unwrap_or("unknown"))]
	Status { status: StatusCode, retry_after: Option<Duration>, request_id: Option<String>, run_ended: bool },
	/// No answer. The call may have worked.
	#[error("no answer: {0}")]
	NoAnswer(#[source] reqwest::Error),
	/// The call worked, and this crate cannot read the answer.
	#[error("cannot read the answer to request {}: {source}", .request_id.as_deref().unwrap_or("unknown"))]
	Unreadable { source: serde_json::Error, request_id: Option<String> },
	#[error("cannot build the request: {0}")]
	Request(String),
}

impl Error {
	pub fn code(&self) -> Option<ErrorCode> {
		match self {
			Self::Refused(refusal) => Some(refusal.problem.code),
			_ => None,
		}
	}

	/// The HTTP status. None if no answer came, or none that this crate can read.
	pub fn status(&self) -> Option<StatusCode> {
		match self {
			Self::Refused(refusal) => StatusCode::from_u16(refusal.problem.status).ok(),
			Self::Status { status, .. } => Some(*status),
			Self::NoAnswer(_) | Self::Unreadable { .. } | Self::Request(_) => None,
		}
	}

	/// Whether it is about who calls, and says nothing about the call. Send it again with a new token. A proxy between
	/// you and Guild can say so too.
	pub fn signed_out(&self) -> bool {
		self.status() == Some(StatusCode::UNAUTHORIZED)
	}

	/// Set when events after the position in the call are gone, because of their age or after a restore of Guild's
	/// database. Read the state you need again, and go on from `newest`.
	pub fn events_gone(&self) -> Option<EventsGone> {
		match self {
			Self::Refused(refusal) if refusal.problem.code == ErrorCode::EventsGone => {
				let Problem { conflict, current, .. } = &refusal.problem;
				// A Guild before `1.0.0-draft.9` has only `current`.
				let Some(conflict) = conflict else { return serde_json::from_value(current.clone()?).ok() };
				Some(EventsGone { oldest: conflict.oldest?, newest: conflict.newest? })
			}
			_ => None,
		}
	}

	/// Whether the stream in the call is closed because a newer one of the same runtime took its place. If you opened
	/// none yourself, another process works for this runtime.
	pub fn replaced(&self) -> bool {
		let conflict = match self {
			Self::Refused(refusal) => refusal.problem.conflict.as_ref(),
			_ => None,
		};
		conflict.is_some_and(|conflict| conflict.status.as_deref() == Some("replaced"))
	}

	/// Quote this when you report a problem. It is in Guild's log.
	pub fn request_id(&self) -> Option<&str> {
		match self {
			Self::Refused(refusal) => Some(&refusal.problem.request_id),
			Self::Status { request_id, .. } | Self::Unreadable { request_id, .. } => request_id.as_deref(),
			Self::NoAnswer(_) | Self::Request(_) => None,
		}
	}

	/// The shortest wait before the same call, with the same key, may be sent again. None if a repeat
	/// cannot help. Add your own backoff to it.
	pub fn repeat(&self) -> Option<Duration> {
		let (again, retry_after) = match self {
			Self::NoAnswer(_) => (true, None),
			Self::Refused(refusal) => {
				let status = refusal.problem.status;
				let running = refusal.problem.code == ErrorCode::IdempotencyInFlight;
				(running || status == 429 || status >= 500, refusal.retry_after)
			}
			Self::Status { status, retry_after, .. } => {
				(status.as_u16() == 429 || status.is_server_error(), *retry_after)
			}
			Self::Unreadable { .. } | Self::Request(_) => (false, None),
		};
		again.then(|| retry_after.unwrap_or_default())
	}

	/// Whether the agent must stop at once, because its run can never be valid again. Rule W8. A
	/// heartbeat can also succeed with a run that is no longer `active`.
	pub fn ends_run(&self) -> bool {
		match self {
			Self::Refused(refusal) => {
				let withdrawn = matches!(refusal.problem.code, ErrorCode::Forbidden | ErrorCode::NotFound);
				refusal.problem.run_ended || (withdrawn && refusal.about_run)
			}
			Self::Status { run_ended, .. } => *run_ended,
			_ => false,
		}
	}
}

/// A NyxID credential.
#[derive(Clone)]
pub enum Credential {
	/// An access token, or an agent key that is tied to an agent.
	Bearer(String),
	/// The assertion that the NyxID proxy adds.
	Assertion(String),
}

impl std::fmt::Debug for Credential {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("Credential(..)")
	}
}

/// The run that a claim started. Every call about the run needs it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
	pub workspace_id: WorkspaceId,
	pub run_id: RunId,
	pub fence: Fence,
}

impl From<&Briefing> for Held {
	fn from(briefing: &Briefing) -> Self {
		Self {
			workspace_id: briefing.work_item.workspace_id.clone(),
			run_id: briefing.run.id.clone(),
			fence: briefing.run.fence,
		}
	}
}

/// Speaks to one Guild as one caller. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Client {
	http: reqwest::Client,
	base: String,
	credential: Option<Credential>,
	acting_as: Option<String>,
	acting_run: Option<RunId>,
}

type Reply<T> = Result<T, Error>;

/// Tokens end long before.
const LONGEST_STREAM: Duration = Duration::from_secs(7 * 86_400);

impl Client {
	/// Give `http` a timeout. This crate sets none.
	pub fn new(http: reqwest::Client, base_url: &str, credential: Option<Credential>) -> Self {
		let base = base_url.trim_end_matches('/').to_owned();
		Self { http, base, credential, acting_as: None, acting_run: None }
	}

	/// The same client with a new token.
	pub fn with(&self, credential: Credential) -> Self {
		Self { credential: Some(credential), ..self.clone() }
	}

	/// Calls for one of the runtime's agents.
	pub fn as_agent(&self, agent: &AgentId) -> Self {
		Self { acting_as: Some(agent.to_string()), acting_run: None, ..self.clone() }
	}

	/// Calls for the runtime itself.
	pub fn as_runtime(&self, runtime: &RuntimeId) -> Self {
		Self { acting_as: Some(runtime.to_string()), acting_run: None, ..self.clone() }
	}

	/// Calls that the agent makes because it holds this run, such as creating a child. Rule W6.
	pub fn during(&self, run: &Held) -> Self {
		Self { acting_run: Some(run.run_id.clone()), ..self.clone() }
	}

	fn call(&self, operation: &'static str, path: &[&str]) -> Call {
		let operation = OPERATIONS.iter().find(|o| o.id == operation).expect("the operation is in the contract");
		let mut url = self.base.clone();
		let mut bad = None;
		let mut values = path.iter();
		for segment in operation.path.split('/').skip(1) {
			url.push('/');
			if segment.starts_with('{') {
				let value = values.next().expect("every path parameter has a value");
				if matches!(*value, "" | "." | "..") {
					bad = Some(Error::Request(format!("`{value}` cannot be part of a path")));
				}
				url.push_str(&escape(value));
			} else {
				url.push_str(segment);
			}
		}
		let method = match operation.method {
			Method::Get => reqwest::Method::GET,
			Method::Post => reqwest::Method::POST,
			Method::Put => reqwest::Method::PUT,
			Method::Patch => reqwest::Method::PATCH,
			Method::Delete => reqwest::Method::DELETE,
		};
		let mut request = self.http.request(method, url);
		request = match &self.credential {
			Some(Credential::Bearer(token)) => request.bearer_auth(token),
			Some(Credential::Assertion(token)) => match HeaderValue::from_str(token) {
				Ok(mut token) => {
					token.set_sensitive(true);
					request.header("x-nyxid-identity-token", token)
				}
				Err(_) => {
					bad = Some(Error::Request("the assertion is not a header value".into()));
					request
				}
			},
			None => request,
		};
		if let Some(id) = &self.acting_as {
			request = request.header("acting-as", id);
		}
		if let Some(id) = &self.acting_run {
			request = request.header("acting-run", id.as_str());
		}
		Call { request, bad, about_run: false, success: operation.success() }
	}

	fn run(&self, operation: &'static str, run: &Held) -> Call {
		let call = self.call(operation, &[run.workspace_id.as_str(), run.run_id.as_str()]);
		Call { request: call.request.header("fencing-token", run.fence.0), about_run: true, ..call }
	}

	pub async fn get_health(&self) -> Reply<()> {
		self.call("getHealth", &[]).empty().await
	}

	pub async fn get_readiness(&self) -> Reply<Readiness> {
		self.call("getReadiness", &[]).json().await
	}

	/// The newest entries first, from every workspace of the signed-in person.
	pub async fn list_inbox(&self, query: &InboxQuery) -> Reply<Page<InboxEntry>> {
		self.call("listInbox", &[]).query(query).json().await
	}

	pub async fn update_inbox_entry(&self, id: &InboxEntryId, state: InboxState) -> Reply<InboxEntry> {
		self.call("updateInboxEntry", &[id.as_str()]).body(&UpdateInboxEntry { state }).json().await
	}

	pub async fn watch_work_item(&self, id: &WorkspaceId, item: &WorkItemId) -> Reply<()> {
		self.call("watchWorkItem", &[id.as_str(), item.as_str()]).empty().await
	}

	pub async fn unwatch_work_item(&self, id: &WorkspaceId, item: &WorkItemId) -> Reply<()> {
		self.call("unwatchWorkItem", &[id.as_str(), item.as_str()]).empty().await
	}

	/// The newest records first.
	pub async fn list_audit(&self, id: &WorkspaceId, query: &PageQuery) -> Reply<Page<AuditRecord>> {
		self.call("listAudit", &[id.as_str()]).query(query).json().await
	}

	/// The workspaces that each need an erasure before nothing says who this person was.
	pub async fn find_person_records(&self, body: &FindPersonRecords) -> Reply<Page<PersonRecord>> {
		self.call("findPersonRecords", &[]).body(body).json().await
	}

	/// Removes who a person was from one workspace. It goes on after this answer. Read it with
	/// [`Client::get_erasure`] until it is done.
	pub async fn create_erasure(&self, body: &CreateErasure, key: &str) -> Reply<Erasure> {
		self.call("createErasure", &[]).body(body).key(key).json().await
	}

	pub async fn get_erasure(&self, id: &ErasureId) -> Reply<Erasure> {
		self.call("getErasure", &[id.as_str()]).json().await
	}

	/// The newest first.
	pub async fn list_erasures(&self, query: &PageQuery) -> Reply<Page<Erasure>> {
		self.call("listErasures", &[]).query(query).json().await
	}

	/// Ends all work in the workspace until [`Client::resume_workspace`]. Every member reads the reason.
	pub async fn stop_workspace(&self, id: &WorkspaceId, body: &StopWorkspace) -> Reply<StoppedWorkspace> {
		self.call("stopWorkspace", &[id.as_str()]).body(body).json().await
	}

	pub async fn resume_workspace(&self, id: &WorkspaceId) -> Reply<()> {
		self.call("resumeWorkspace", &[id.as_str()]).empty().await
	}

	pub async fn list_stopped_workspaces(&self, query: &PageQuery) -> Reply<Page<StoppedWorkspace>> {
		self.call("listStoppedWorkspaces", &[]).query(query).json().await
	}

	/// Forgets what Guild knows about sign-ins from NyxID. It asks NyxID again with the next request.
	pub async fn clear_identity(&self, body: &ClearIdentity, key: &str) -> Reply<()> {
		self.call("clearIdentity", &[]).body(body).key(key).empty().await
	}

	pub async fn list_operator_audit(&self, query: &PageQuery) -> Reply<Page<AuditRecord>> {
		self.call("listOperatorAudit", &[]).query(query).json().await
	}

	pub async fn create_workspace(&self, body: &CreateWorkspace, key: &str) -> Reply<Workspace> {
		self.call("createWorkspace", &[]).body(body).key(key).json().await
	}

	pub async fn get_me(&self) -> Reply<Me> {
		self.call("getMe", &[]).json().await
	}

	/// Only for a signed-in person.
	pub async fn get_my_workspaces(&self) -> Reply<MyWorkspaces> {
		self.call("getMyWorkspaces", &[]).json().await
	}

	/// Only for a service account that the deployment lets ask about people.
	pub async fn find_workspaces(&self, body: &FindWorkspaces) -> Reply<FoundWorkspaces> {
		self.call("findWorkspaces", &[]).body(body).json().await
	}

	/// Only for a signed-in admin of the organization that owns it.
	pub async fn recover_workspace(&self, id: &WorkspaceId) -> Reply<Member> {
		self.call("recoverWorkspace", &[id.as_str()]).json().await
	}

	pub async fn get_workspace(&self, id: &WorkspaceId) -> Reply<Workspace> {
		self.call("getWorkspace", &[id.as_str()]).json().await
	}

	pub async fn update_workspace(
		&self,
		id: &WorkspaceId,
		revision: Revision,
		body: &UpdateWorkspace,
		key: &str,
	) -> Reply<Workspace> {
		self.call("updateWorkspace", &[id.as_str()]).revision(revision).body(body).key(key).json().await
	}

	pub async fn list_members(&self, id: &WorkspaceId, query: &PageQuery) -> Reply<Page<Member>> {
		self.call("listMembers", &[id.as_str()]).query(query).json().await
	}

	pub async fn put_member(&self, id: &WorkspaceId, subject: &str, body: &PutMember) -> Reply<Member> {
		self.call("putMember", &[id.as_str(), subject]).body(body).json().await
	}

	/// Everyone can take themselves out with their own `subject`. Only an admin removes someone else.
	pub async fn remove_member(&self, id: &WorkspaceId, subject: &str) -> Reply<()> {
		self.call("removeMember", &[id.as_str(), subject]).empty().await
	}

	/// The same for a person whose workspace has several other owners. It belongs to `new_owner` from then on.
	pub async fn replace_owner(&self, id: &WorkspaceId, subject: &str, new_owner: &str) -> Reply<()> {
		let query = RemoveMember { new_owner: Some(new_owner.into()) };
		self.call("removeMember", &[id.as_str(), subject]).query(&query).empty().await
	}

	/// How much of each period limit is used, of the workspace or as work in one department meets them.
	/// What was used on the days from `from` to `to`. Go on with `next_cursor` until there is none.
	pub async fn get_usage(&self, id: &WorkspaceId, query: &UsageQuery) -> Reply<UsageReport> {
		self.call("getUsage", &[id.as_str()]).query(query).json().await
	}

	pub async fn get_work_stats(&self, id: &WorkspaceId, query: &WorkStatsQuery) -> Reply<WorkStatsReport> {
		self.call("getWorkStats", &[id.as_str()]).query(query).json().await
	}

	pub async fn get_period_use(&self, id: &WorkspaceId, query: &PeriodUseQuery) -> Reply<PeriodUse> {
		self.call("getPeriodUse", &[id.as_str()]).query(query).json().await
	}

	/// The departments and agents with what they do now. Go on with `next_cursor` until there is none.
	pub async fn get_team(&self, id: &WorkspaceId, query: &AgentQuery) -> Reply<Team> {
		self.call("getTeam", &[id.as_str()]).query(query).json().await
	}

	pub async fn list_invitations(&self, id: &WorkspaceId, query: &PageQuery) -> Reply<Page<Invitation>> {
		self.call("listInvitations", &[id.as_str()]).query(query).json().await
	}

	pub async fn create_invitation(
		&self,
		id: &WorkspaceId,
		body: &CreateInvitation,
		key: &str,
	) -> Reply<NewInvitation> {
		self.call("createInvitation", &[id.as_str()]).body(body).key(key).json().await
	}

	pub async fn revoke_invitation(&self, id: &WorkspaceId, invitation: &InvitationId) -> Reply<()> {
		self.call("revokeInvitation", &[id.as_str(), invitation.as_str()]).empty().await
	}

	pub async fn preview_invitation(
		&self,
		id: &WorkspaceId,
		invitation: &InvitationId,
		body: &InvitationToken,
	) -> Reply<InvitationPreview> {
		self.call("previewInvitation", &[id.as_str(), invitation.as_str()]).body(body).json().await
	}

	pub async fn accept_invitation(
		&self,
		id: &WorkspaceId,
		invitation: &InvitationId,
		body: &InvitationToken,
		key: &str,
	) -> Reply<Member> {
		self.call("acceptInvitation", &[id.as_str(), invitation.as_str()]).body(body).key(key).json().await
	}

	pub async fn list_departments(&self, id: &WorkspaceId, query: &ExternalIdQuery) -> Reply<Page<Department>> {
		self.call("listDepartments", &[id.as_str()]).query(query).json().await
	}

	pub async fn create_department(&self, id: &WorkspaceId, body: &CreateDepartment, key: &str) -> Reply<Department> {
		self.call("createDepartment", &[id.as_str()]).body(body).key(key).json().await
	}

	pub async fn get_department(&self, id: &WorkspaceId, department: &DepartmentId) -> Reply<Department> {
		self.call("getDepartment", &[id.as_str(), department.as_str()]).json().await
	}

	pub async fn update_department(
		&self,
		id: &WorkspaceId,
		department: &DepartmentId,
		revision: Revision,
		body: &UpdateDepartment,
		key: &str,
	) -> Reply<Department> {
		self.call("updateDepartment", &[id.as_str(), department.as_str()])
			.revision(revision)
			.body(body)
			.key(key)
			.json()
			.await
	}

	pub async fn list_projects(&self, id: &WorkspaceId, query: &PageQuery) -> Reply<Page<Project>> {
		self.call("listProjects", &[id.as_str()]).query(query).json().await
	}

	pub async fn create_project(&self, id: &WorkspaceId, body: &CreateProject, key: &str) -> Reply<Project> {
		self.call("createProject", &[id.as_str()]).body(body).key(key).json().await
	}

	pub async fn get_project(&self, id: &WorkspaceId, project: &ProjectId) -> Reply<Project> {
		self.call("getProject", &[id.as_str(), project.as_str()]).json().await
	}

	pub async fn update_project(
		&self,
		id: &WorkspaceId,
		project: &ProjectId,
		revision: Revision,
		body: &UpdateProject,
		key: &str,
	) -> Reply<Project> {
		self.call("updateProject", &[id.as_str(), project.as_str()]).revision(revision).body(body).key(key).json().await
	}

	pub async fn create_runtime(&self, body: &CreateRuntime, key: &str) -> Reply<RuntimeAndSecret> {
		self.call("createRuntime", &[]).body(body).key(key).json().await
	}

	pub async fn list_runtimes(&self, query: &ExternalIdQuery) -> Reply<Page<Runtime>> {
		self.call("listRuntimes", &[]).query(query).json().await
	}

	pub async fn get_runtime(&self, id: &RuntimeId) -> Reply<Runtime> {
		self.call("getRuntime", &[id.as_str()]).json().await
	}

	/// For the runtime's owner. A change from `stream` to `push` returns a signing secret.
	pub async fn update_runtime(
		&self,
		id: &RuntimeId,
		revision: Revision,
		body: &UpdateRuntime,
		key: &str,
	) -> Reply<RuntimeAndSecret> {
		self.call("updateRuntime", &[id.as_str()]).revision(revision).body(body).key(key).json().await
	}

	pub async fn rotate_runtime_secret(&self, id: &RuntimeId, body: &RotateSecret, key: &str) -> Reply<IssuedSecret> {
		self.call("rotateRuntimeSecret", &[id.as_str()]).body(body).key(key).json().await
	}

	pub async fn list_connections(&self, id: &WorkspaceId, query: &PageQuery) -> Reply<Page<Connection>> {
		self.call("listConnections", &[id.as_str()]).query(query).json().await
	}

	pub async fn list_runtime_connections(&self, id: &RuntimeId, query: &PageQuery) -> Reply<Page<Connection>> {
		self.call("listRuntimeConnections", &[id.as_str()]).query(query).json().await
	}

	/// Only for a service that the deployment accepts spend from.
	pub async fn report_spend(&self, id: &WorkspaceId, body: &ReportSpend) -> Reply<SpendReported> {
		self.call("reportSpend", &[id.as_str()]).body(body).json().await
	}

	pub async fn put_connection(
		&self,
		id: &WorkspaceId,
		runtime: &RuntimeId,
		body: &PutConnection,
	) -> Reply<Connection> {
		self.call("putConnection", &[id.as_str(), runtime.as_str()]).body(body).json().await
	}

	pub async fn remove_connection(&self, id: &WorkspaceId, runtime: &RuntimeId) -> Reply<()> {
		self.call("removeConnection", &[id.as_str(), runtime.as_str()]).empty().await
	}

	pub async fn resume_connection(&self, id: &WorkspaceId, runtime: &RuntimeId, key: &str) -> Reply<Connection> {
		self.call("resumeConnection", &[id.as_str(), runtime.as_str()]).key(key).json().await
	}

	/// Moves the position back to replay events, or forward to skip them. An open stream closes.
	pub async fn seek_connection(
		&self,
		id: &WorkspaceId,
		runtime: &RuntimeId,
		body: &SeekConnection,
		key: &str,
	) -> Reply<Connection> {
		self.call("seekConnection", &[id.as_str(), runtime.as_str()]).body(body).key(key).json().await
	}

	/// For recovery and history. Send `through` as `after` while `more` is true, or as `before` when you read the
	/// newest first. If events after that position are gone, it fails, and [`Error::events_gone`] says where
	/// to go on. Events of a type that this version does not know are in `unknown`.
	pub async fn list_events(&self, id: &WorkspaceId, query: &EventQuery) -> Reply<EventSlice> {
		self.call("listEvents", &[id.as_str()]).query(query).json().await
	}

	/// Follows one workspace, for a user interface. To go on after a break, set `after` to the `sequence`
	/// of the last event. If later events are gone, it goes on from the newest one, and the first thing
	/// you hear is [`Heard::ReadAgain`].
	pub async fn stream_events(&self, id: &WorkspaceId, query: &StreamQuery) -> Reply<Events> {
		let open = async |query: &StreamQuery| {
			self.call("streamEvents", &[id.as_str()]).query(query).stream().await.map(Events::new)
		};
		let refused = match open(query).await {
			Err(refused) => refused,
			opened => return opened,
		};
		let Some(gone) = refused.events_gone() else { return Err(refused) };
		let events = open(&StreamQuery { after: Some(gone.newest), ..query.clone() }).await?;
		Ok(events.read_again(gone.newest))
	}

	/// Follows every workspace that this runtime is connected to. It closes the runtime's older stream.
	pub async fn stream_runtime_events(&self, runtime: &RuntimeId) -> Reply<Events> {
		self.call("streamRuntimeEvents", &[runtime.as_str()]).stream().await.map(Events::new)
	}

	/// Call this after the events are stored. A stream that is closed cannot acknowledge. If Guild has no
	/// time for it, keep the stream and send the position again when [`Error::repeat`] says so.
	pub async fn acknowledge_events(&self, runtime: &RuntimeId, body: &Acknowledge) -> Reply<Connection> {
		self.call("acknowledgeEvents", &[runtime.as_str()]).body(body).json().await
	}

	/// Says that this stream still arrives. Call it right after the stream opened and then once a minute, or never.
	/// After the first call, Guild closes the stream when none has come for 3 minutes. An older Guild answers
	/// `not_found`. The stream goes on then, as without the call.
	pub async fn confirm_stream(&self, runtime: &RuntimeId, stream: &StreamId) -> Reply<()> {
		let body = &ConfirmStream { stream_id: stream.clone() };
		self.call("confirmStream", &[runtime.as_str()]).body(body).empty().await
	}

	pub async fn list_agents(&self, id: &WorkspaceId, query: &AgentQuery) -> Reply<Page<Agent>> {
		self.call("listAgents", &[id.as_str()]).query(query).json().await
	}

	/// Leave out `limit` and `cursor`, because one agent has no pages.
	pub async fn get_agent(&self, id: &WorkspaceId, agent: &AgentId, query: &AgentQuery) -> Reply<Agent> {
		self.call("getAgent", &[id.as_str(), agent.as_str()]).query(query).json().await
	}

	pub async fn update_agent(
		&self,
		id: &WorkspaceId,
		agent: &AgentId,
		revision: Revision,
		body: &UpdateAgent,
		key: &str,
	) -> Reply<Agent> {
		self.call("updateAgent", &[id.as_str(), agent.as_str()]).revision(revision).body(body).key(key).json().await
	}

	/// The agent keeps its id, history and open work. Its active runs end.
	pub async fn move_agent(&self, id: &WorkspaceId, agent: &AgentId, body: &MoveAgent, key: &str) -> Reply<Agent> {
		self.call("moveAgent", &[id.as_str(), agent.as_str()]).body(body).key(key).json().await
	}

	/// Registers an agent that no runtime runs. It signs in with the key that has this id.
	pub async fn create_agent(&self, id: &WorkspaceId, body: &CreateAgent, key: &str) -> Reply<Agent> {
		self.call("createAgent", &[id.as_str()]).body(body).key(key).json().await
	}

	/// `key_id` is NyxID's id of the key, never the key itself.
	pub async fn put_agent_key(&self, id: &WorkspaceId, agent: &AgentId, key_id: &str) -> Reply<Agent> {
		self.call("putAgentKey", &[id.as_str(), agent.as_str(), key_id]).json().await
	}

	pub async fn remove_agent_key(&self, id: &WorkspaceId, agent: &AgentId, key_id: &str) -> Reply<()> {
		self.call("removeAgentKey", &[id.as_str(), agent.as_str(), key_id]).empty().await
	}

	/// `external_id` is your lasting id for the agent, never the id of a session or process. Rule W15. For an agent from
	/// [`Self::create_agent`], its owner or an admin calls this with the two ids that the agent has.
	pub async fn put_agent(
		&self,
		id: &WorkspaceId,
		runtime: &RuntimeId,
		external_id: &str,
		body: &PutAgent,
	) -> Reply<Agent> {
		self.call("putAgent", &[id.as_str(), runtime.as_str(), external_id]).body(body).json().await
	}

	/// A runtime archives until registration. An agent's owner or workspace admin removes until restoration.
	/// Use [`Self::archive_agent_as_person`] when the same person is also the runtime's principal.
	pub async fn archive_agent(&self, id: &WorkspaceId, runtime: &RuntimeId, external_id: &str) -> Reply<()> {
		self.call("archiveAgent", &[id.as_str(), runtime.as_str(), external_id]).empty().await
	}

	/// Remove one agent as a person, even if you are also the runtime's principal.
	pub async fn archive_agent_as_person(&self, id: &WorkspaceId, runtime: &RuntimeId, external_id: &str) -> Reply<()> {
		self.call("archiveAgent", &[id.as_str(), runtime.as_str(), external_id])
			.query(&ArchiveAgentQuery { as_person: Some(true) })
			.empty()
			.await
	}

	/// A workspace owner or admin can lift a removal at the revision they saw.
	pub async fn restore_agent(
		&self,
		id: &WorkspaceId,
		agent: &AgentId,
		revision: Revision,
		key: &str,
	) -> Reply<Agent> {
		self.call("restoreAgent", &[id.as_str(), agent.as_str()]).revision(revision).key(key).json().await
	}

	pub async fn list_built_in_contracts(&self) -> Reply<Page<BuiltInContract>> {
		self.call("listBuiltInContracts", &[]).json().await
	}

	pub async fn list_contracts(&self, id: &WorkspaceId, query: &ContractQuery) -> Reply<Page<Contract>> {
		self.call("listContracts", &[id.as_str()]).query(query).json().await
	}

	pub async fn create_contract(&self, id: &WorkspaceId, body: &CreateContract, key: &str) -> Reply<Contract> {
		self.call("createContract", &[id.as_str()]).body(body).key(key).json().await
	}

	pub async fn get_contract(&self, id: &WorkspaceId, contract: &ContractId) -> Reply<Contract> {
		self.call("getContract", &[id.as_str(), contract.as_str()]).json().await
	}

	pub async fn list_contract_versions(
		&self,
		id: &WorkspaceId,
		contract: &ContractId,
		query: &PageQuery,
	) -> Reply<Page<ContractVersion>> {
		self.call("listContractVersions", &[id.as_str(), contract.as_str()]).query(query).json().await
	}

	pub async fn publish_contract_version(
		&self,
		id: &WorkspaceId,
		contract: &ContractId,
		body: &PublishContractVersion,
		key: &str,
	) -> Reply<ContractVersion> {
		self.call("publishContractVersion", &[id.as_str(), contract.as_str()]).body(body).key(key).json().await
	}

	pub async fn get_contract_version(
		&self,
		id: &WorkspaceId,
		contract: &ContractId,
		number: u32,
	) -> Reply<ContractVersion> {
		self.call("getContractVersion", &[id.as_str(), contract.as_str(), &number.to_string()]).json().await
	}

	pub async fn approve_contract(
		&self,
		id: &WorkspaceId,
		contract: &ContractId,
		number: u32,
		body: &ApproveContract,
	) -> Reply<ContractVersion> {
		self.call("approveContract", &[id.as_str(), contract.as_str(), &number.to_string()]).body(body).json().await
	}

	pub async fn revoke_contract_approval(&self, id: &WorkspaceId, contract: &ContractId, number: u32) -> Reply<()> {
		self.call("revokeContractApproval", &[id.as_str(), contract.as_str(), &number.to_string()]).empty().await
	}

	pub async fn start_contract(
		&self,
		id: &WorkspaceId,
		contract: &ContractId,
		body: &StartContract,
		key: &str,
	) -> Reply<WorkItem> {
		self.call("startContract", &[id.as_str(), contract.as_str()]).body(body).key(key).json().await
	}

	pub async fn get_contract_run(&self, id: &WorkspaceId, item: &WorkItemId) -> Reply<ContractRun> {
		self.call("getContractRun", &[id.as_str(), item.as_str()]).json().await
	}

	pub async fn get_contract_graph(&self, id: &WorkspaceId, item: &WorkItemId) -> Reply<ContractGraph> {
		self.call("getContractGraph", &[id.as_str(), item.as_str()]).json().await
	}

	pub async fn list_contract_history(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		query: &PageQuery,
	) -> Reply<Page<ChainEntry>> {
		self.call("listContractHistory", &[id.as_str(), item.as_str()]).query(query).json().await
	}

	pub async fn verify_contract_run(&self, id: &WorkspaceId, item: &WorkItemId) -> Reply<Verification> {
		self.call("verifyContractRun", &[id.as_str(), item.as_str()]).json().await
	}

	pub async fn move_contract_run(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		body: &MoveContractRun,
		key: &str,
	) -> Reply<ContractRun> {
		self.call("moveContractRun", &[id.as_str(), item.as_str()]).body(body).key(key).json().await
	}

	/// An agent needs [`Client::during`] with the run of the parent.
	/// Set `on_failure` to [`End`](contract::work::OnFailure::End) for work that cannot safely be retried.
	/// Set `blocker_failed` to [`Cancel`](contract::work::BlockerFailed::Cancel) to withdraw a dependent item.
	pub async fn create_work_item(&self, id: &WorkspaceId, body: &CreateWorkItem, key: &str) -> Reply<WorkItem> {
		self.call("createWorkItem", &[id.as_str()]).body(body).key(key).json().await
	}

	/// `item` is an id or a key such as `OPS-42`.
	pub async fn get_work_item(&self, id: &WorkspaceId, item: &str) -> Reply<WorkItem> {
		self.call("getWorkItem", &[id.as_str(), item]).json().await
	}

	/// The whole tree that `item` is in. Go on with `next_cursor` until there is none.
	pub async fn get_work_tree(&self, id: &WorkspaceId, item: &str, query: &PageQuery) -> Reply<WorkTree> {
		self.call("getWorkTree", &[id.as_str(), item]).query(query).json().await
	}

	pub async fn list_work_items(&self, id: &WorkspaceId, query: &WorkItemQuery) -> Reply<Page<WorkItem>> {
		self.call("listWorkItems", &[id.as_str()]).query(query).json().await
	}

	/// Finds a work item as [`Client::find_ask`] finds a question. Where the list is long, a label of your own and
	/// `label` in the query find it with one call.
	pub async fn find_work_item(
		&self,
		id: &WorkspaceId,
		query: &WorkItemQuery,
		key: &str,
		value: &Value,
	) -> Reply<Option<WorkItem>> {
		let mut query = query.clone();
		loop {
			let page = self.list_work_items(id, &query).await?;
			let found = page.items.into_iter().find(|item| item.extensions.0.get(key) == Some(value));
			query.cursor = page.next_cursor;
			if found.is_some() || query.cursor.is_none() {
				return Ok(found);
			}
		}
	}

	/// Like [`Client::assign_work_item`], but only if the work item is still at this revision.
	/// On `revision_mismatch`, read it again before deciding who should take it.
	pub async fn assign_work_item_at(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		revision: Revision,
		body: &Assign,
		key: &str,
	) -> Reply<WorkItem> {
		self.call("assignWorkItem", &[id.as_str(), item.as_str()]).revision(revision).body(body).key(key).json().await
	}

	/// Assign at any revision. For a choice on a page, use [`Client::assign_work_item_at`].
	pub async fn assign_work_item(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		body: &Assign,
		key: &str,
	) -> Reply<WorkItem> {
		self.call("assignWorkItem", &[id.as_str(), item.as_str()]).body(body).key(key).json().await
	}

	/// Give the `revision` that you read. If the work item changed since, the answer is `revision_mismatch`.
	/// An agent that holds the parent needs [`Client::during`] with that run, here and to start or block.
	pub async fn update_work_item(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		revision: Revision,
		body: &UpdateWorkItem,
		key: &str,
	) -> Reply<WorkItem> {
		self.call("updateWorkItem", &[id.as_str(), item.as_str()]).revision(revision).body(body).key(key).json().await
	}

	pub async fn start_work_item(&self, id: &WorkspaceId, item: &WorkItemId, key: &str) -> Reply<WorkItem> {
		self.call("startWorkItem", &[id.as_str(), item.as_str()]).key(key).json().await
	}

	pub async fn shelve_work_item(&self, id: &WorkspaceId, item: &WorkItemId, key: &str) -> Reply<WorkItem> {
		self.call("shelveWorkItem", &[id.as_str(), item.as_str()]).key(key).json().await
	}

	/// Only the assignee may decline, and only before a claim.
	pub async fn decline_work_item(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		body: &Decline,
		key: &str,
	) -> Reply<WorkItem> {
		self.call("declineWorkItem", &[id.as_str(), item.as_str()]).body(body).key(key).json().await
	}

	pub async fn put_blocker(&self, id: &WorkspaceId, item: &WorkItemId, blocker: &WorkItemId) -> Reply<WorkItem> {
		self.call("putBlocker", &[id.as_str(), item.as_str(), blocker.as_str()]).json().await
	}

	/// `participant` is the id of an agent or of a department.
	pub async fn put_participant(&self, id: &WorkspaceId, item: &WorkItemId, participant: &str) -> Reply<WorkItem> {
		self.call("putParticipant", &[id.as_str(), item.as_str(), participant]).json().await
	}

	pub async fn remove_participant(&self, id: &WorkspaceId, item: &WorkItemId, participant: &str) -> Reply<WorkItem> {
		self.call("removeParticipant", &[id.as_str(), item.as_str(), participant]).json().await
	}

	pub async fn remove_blocker(&self, id: &WorkspaceId, item: &WorkItemId, blocker: &WorkItemId) -> Reply<WorkItem> {
		self.call("removeBlocker", &[id.as_str(), item.as_str(), blocker.as_str()]).json().await
	}

	pub async fn list_work_item_history(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		query: &PageQuery,
	) -> Reply<Page<HistoryEntry>> {
		self.call("listWorkItemHistory", &[id.as_str(), item.as_str()]).query(query).json().await
	}

	/// The originator can cancel work with a member key even while it waits for a decision.
	/// This withdraws the ask. Answering it still requires a person.
	pub async fn close_work_item(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		body: &Close,
		key: &str,
	) -> Reply<WorkItem> {
		self.call("closeWorkItem", &[id.as_str(), item.as_str()]).body(body).key(key).json().await
	}

	/// The agent may start only after this succeeds. Rule W4. Take the key from the event that offered
	/// the work item, so that a repeat after a crash finds the same run.
	pub async fn claim_work_item(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		body: &Claim,
		key: &str,
	) -> Reply<Briefing> {
		self.claim(id, item, body, key).json().await
	}

	fn claim(&self, id: &WorkspaceId, item: &WorkItemId, body: &Claim, key: &str) -> Call {
		self.call("claimWorkItem", &[id.as_str(), item.as_str()]).body(body).key(key)
	}

	/// Also read `input` from the same reply as a type of your choice. For example, use
	/// `Box<serde_json::value::RawValue>` to keep the exact spelling of numbers.
	pub async fn claim_work_item_with_input<I: DeserializeOwned>(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		body: &Claim,
		key: &str,
	) -> Reply<(Briefing, Option<I>)> {
		#[derive(Deserialize)]
		struct WithInput<I> {
			work_item: Input<I>,
		}
		#[derive(Deserialize)]
		struct Input<I> {
			input: Option<I>,
		}
		let (bytes, request_id) = self.claim(id, item, body, key).send().await?;
		let read =
			|| Ok((serde_json::from_slice(&bytes)?, serde_json::from_slice::<WithInput<I>>(&bytes)?.work_item.input));
		read().map_err(|source| Error::Unreadable { source, request_id })
	}

	pub async fn list_runs(&self, id: &WorkspaceId, item: &WorkItemId, query: &PageQuery) -> Reply<Page<Run>> {
		self.call("listRuns", &[id.as_str(), item.as_str()]).query(query).json().await
	}

	/// An agent needs [`Client::during`] with the run, unless an open ask is put to it.
	pub async fn create_comment(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		body: &CreateComment,
		key: &str,
	) -> Reply<Comment> {
		self.call("createComment", &[id.as_str(), item.as_str()]).body(body).key(key).json().await
	}

	pub async fn list_comments(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		query: &CommentQuery,
	) -> Reply<Page<Comment>> {
		self.call("listComments", &[id.as_str(), item.as_str()]).query(query).json().await
	}

	/// The one that an inbox entry or an event names.
	pub async fn get_comment(&self, id: &WorkspaceId, item: &WorkItemId, comment: &CommentId) -> Reply<Comment> {
		self.call("getComment", &[id.as_str(), item.as_str(), comment.as_str()]).json().await
	}

	/// An agent needs [`Client::during`] with the run.
	pub async fn create_artifact(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		body: &NewArtifact,
		key: &str,
	) -> Reply<Artifact> {
		self.call("createArtifact", &[id.as_str(), item.as_str()]).body(body).key(key).json().await
	}

	pub async fn list_artifacts(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		query: &PageQuery,
	) -> Reply<Page<Artifact>> {
		self.call("listArtifacts", &[id.as_str(), item.as_str()]).query(query).json().await
	}

	pub async fn get_run(&self, id: &WorkspaceId, run: &RunId) -> Reply<Run> {
		self.call("getRun", &[id.as_str(), run.as_str()]).json().await
	}

	/// Stop the agent if the run in the answer is not `active`. Rule W8.
	pub async fn heartbeat_run(&self, run: &Held, body: &Heartbeat) -> Reply<Run> {
		self.run("heartbeatRun", run).body(body).json().await
	}

	/// Number the entries from 1 without a gap. After an unclear answer, send the same ones again. Go on after
	/// `stored_through`.
	pub async fn append_run_log(&self, run: &Held, body: &AppendLog) -> Reply<LogPosition> {
		self.run("appendRunLog", run).body(body).json().await
	}

	pub async fn list_run_log(&self, id: &WorkspaceId, run: &RunId, query: &LogQuery) -> Reply<LogSlice> {
		self.call("listRunLog", &[id.as_str(), run.as_str()]).query(query).json().await
	}

	/// Follows the log until the run ends. `after` is the number of the last entry that you have, or 0.
	pub async fn stream_run_log(&self, id: &WorkspaceId, run: &RunId, after: u64) -> Reply<LogEntries> {
		let call = self.call("streamRunLog", &[id.as_str(), run.as_str()]);
		let call = Call { request: call.request.header("last-event-id", after), ..call };
		call.stream().await.map(LogEntries::new)
	}

	pub async fn submit_run(&self, run: &Held, body: &Submit, key: &str) -> Reply<WorkItem> {
		self.run("submitRun", run).body(body).key(key).json().await
	}

	/// Keep the agent from acting until its next claim. Rule W14.
	pub async fn pause_run(&self, run: &Held, body: &Pause, key: &str) -> Reply<WorkItem> {
		self.run("pauseRun", run).body(body).key(key).json().await
	}

	/// A runtime must name the run that paused.
	pub async fn resume_work_item(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		body: &Resume,
		key: &str,
	) -> Reply<WorkItem> {
		self.call("resumeWorkItem", &[id.as_str(), item.as_str()]).body(body).key(key).json().await
	}

	pub async fn release_run(&self, run: &Held, body: &Release, key: &str) -> Reply<WorkItem> {
		self.run("releaseRun", run).body(body).key(key).json().await
	}

	/// Ends the run and gives the work to someone else.
	pub async fn hand_off_run(&self, run: &Held, body: &HandOff, key: &str) -> Reply<WorkItem> {
		self.run("handOffRun", run).body(body).key(key).json().await
	}

	pub async fn fail_run(&self, run: &Held, body: &Fail, key: &str) -> Reply<WorkItem> {
		self.run("failRun", run).body(body).key(key).json().await
	}

	/// Sends a message and reports its effect when known. An agent that sends because it holds another
	/// work item needs [`Client::during`] with that run.
	pub async fn send_guidance(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		body: &SendGuidance,
		key: &str,
	) -> Reply<SentGuidance> {
		self.call("sendGuidance", &[id.as_str(), item.as_str()]).body(body).key(key).json().await
	}

	/// Call it after the agent has the text. The worker needs [`Client::during`], and an agent that the
	/// message is put to does not. Rule W17.
	pub async fn take_guidance(&self, id: &WorkspaceId, item: &WorkItemId, message: &GuidanceId) -> Reply<Guidance> {
		self.call("takeGuidance", &[id.as_str(), item.as_str(), message.as_str()]).json().await
	}

	pub async fn list_guidance(
		&self,
		id: &WorkspaceId,
		item: &WorkItemId,
		query: &GuidanceQuery,
	) -> Reply<Page<Guidance>> {
		self.call("listGuidance", &[id.as_str(), item.as_str()]).query(query).json().await
	}

	pub async fn get_ask(&self, id: &WorkspaceId, ask: &AskId) -> Reply<Ask> {
		self.call("getAsk", &[id.as_str(), ask.as_str()]).json().await
	}

	/// An agent needs [`Client::during`] with the run that it asks about.
	pub async fn create_ask(&self, id: &WorkspaceId, item: &WorkItemId, body: &CreateAsk, key: &str) -> Reply<Ask> {
		self.call("createAsk", &[id.as_str(), item.as_str()]).body(body).key(key).json().await
	}

	/// Its answer comes with `ask.answered`, or read it with [`Client::get_ask`].
	pub async fn ask_coordinator(
		&self,
		id: &WorkspaceId,
		body: &guild_contract::ask::AskCoordinator,
		key: &str,
	) -> Reply<Ask> {
		self.call("askCoordinator", &[id.as_str()]).body(body).key(key).json().await
	}

	pub async fn list_asks(&self, id: &WorkspaceId, query: &AskQuery) -> Reply<Page<Ask>> {
		self.call("listAsks", &[id.as_str()]).query(query).json().await
	}

	/// Finds a question by the value that your product put under this key of its `extensions`, for example after an
	/// answer that did not arrive. It reads what `query` asks for to its end, so name the work item there, or set
	/// `to_coordinator`. None does not say that your request is lost, because it can still be on its way. Send it again
	/// with the same `Idempotency-Key` then.
	pub async fn find_ask(&self, id: &WorkspaceId, query: &AskQuery, key: &str, value: &Value) -> Reply<Option<Ask>> {
		let mut query = query.clone();
		loop {
			let page = self.list_asks(id, &query).await?;
			let found = page.items.into_iter().find(|ask| ask.extensions.0.get(key) == Some(value));
			query.cursor = page.next_cursor;
			if found.is_some() || query.cursor.is_none() {
				return Ok(found);
			}
		}
	}

	/// The agent that asked needs [`Client::during`].
	pub async fn cancel_ask(&self, id: &WorkspaceId, ask: &AskId, key: &str) -> Reply<Ask> {
		self.call("cancelAsk", &[id.as_str(), ask.as_str()]).key(key).json().await
	}

	pub async fn list_triggers(&self, id: &WorkspaceId, query: &PageQuery) -> Reply<Page<Trigger>> {
		self.call("listTriggers", &[id.as_str()]).query(query).json().await
	}

	/// The signed-in person becomes the originator of everything that it creates. The secret of a webhook is
	/// only in this answer.
	pub async fn create_trigger(&self, id: &WorkspaceId, body: &CreateTrigger, key: &str) -> Reply<CreatedTrigger> {
		self.call("createTrigger", &[id.as_str()]).body(body).key(key).json().await
	}

	pub async fn get_trigger(&self, id: &WorkspaceId, trigger: &TriggerId) -> Reply<Trigger> {
		self.call("getTrigger", &[id.as_str(), trigger.as_str()]).json().await
	}

	pub async fn update_trigger(
		&self,
		id: &WorkspaceId,
		trigger: &TriggerId,
		revision: Revision,
		body: &UpdateTrigger,
		key: &str,
	) -> Reply<Trigger> {
		let call = self.call("updateTrigger", &[id.as_str(), trigger.as_str()]);
		call.revision(revision).body(body).key(key).json().await
	}

	pub async fn delete_trigger(&self, id: &WorkspaceId, trigger: &TriggerId) -> Reply<()> {
		self.call("deleteTrigger", &[id.as_str(), trigger.as_str()]).empty().await
	}

	pub async fn rotate_trigger_secret(
		&self,
		id: &WorkspaceId,
		trigger: &TriggerId,
		body: &RotateSecret,
		key: &str,
	) -> Reply<IssuedSecret> {
		self.call("rotateTriggerSecret", &[id.as_str(), trigger.as_str()]).body(body).key(key).json().await
	}

	pub async fn answer_ask(&self, id: &WorkspaceId, ask: &AskId, body: &AnswerAsk, key: &str) -> Reply<Ask> {
		self.call("answerAsk", &[id.as_str(), ask.as_str()]).body(body).key(key).json().await
	}

	/// Like [`Client::answer_ask`], and refused with `revision_mismatch` if the ask is not at this revision any
	/// more. An agent should use it with the revision that it read.
	pub async fn answer_ask_at(
		&self,
		id: &WorkspaceId,
		ask: &AskId,
		revision: Revision,
		body: &AnswerAsk,
		key: &str,
	) -> Reply<Ask> {
		self.call("answerAsk", &[id.as_str(), ask.as_str()]).revision(revision).body(body).key(key).json().await
	}

	/// Sends an answer that the person confirmed outside Guild. The token of this client is the one that NyxID made
	/// for it, with [`AnswerToConfirm::confirmed`] in its `authorization_details`. It can do nothing else.
	///
	/// Take the id of the confirmation as `key`. After a lost answer, a new token for the same confirmation then gets
	/// the first answer again.
	pub async fn send_confirmed(&self, answer: &AnswerToConfirm, key: &str) -> Reply<Ask> {
		let call = self.call("answerAsk", &[answer.workspace_id.as_str(), answer.ask_id.as_str()]);
		call.bytes(answer.body.clone().into_bytes()).key(key).json().await
	}

	/// For an agent that cannot answer. A person gets the ask at once.
	pub async fn pass_ask(
		&self,
		id: &WorkspaceId,
		ask: &AskId,
		revision: Revision,
		body: &PassAsk,
		key: &str,
	) -> Reply<Ask> {
		self.call("passAsk", &[id.as_str(), ask.as_str()]).revision(revision).body(body).key(key).json().await
	}
}

struct Call {
	request: RequestBuilder,
	bad: Option<Error>,
	about_run: bool,
	success: u16,
}

impl Call {
	fn body(mut self, body: &impl Serialize) -> Self {
		match serde_json::to_vec(body) {
			Ok(bytes) => return self.bytes(bytes),
			Err(error) => self.bad = Some(Error::Request(error.to_string())),
		}
		self
	}

	fn bytes(mut self, body: Vec<u8>) -> Self {
		self.request = self.request.header("content-type", "application/json").body(body);
		self
	}

	fn query(mut self, query: &impl Serialize) -> Self {
		self.request = self.request.query(query);
		self
	}

	fn revision(mut self, revision: Revision) -> Self {
		self.request = self.request.header("if-match", format!("\"{}\"", revision.0));
		self
	}

	fn key(mut self, key: &str) -> Self {
		self.request = self.request.header("idempotency-key", key);
		self
	}

	/// The answer, once its status says that the call worked.
	async fn answer(self) -> Reply<Response> {
		if let Some(bad) = self.bad {
			return Err(bad);
		}
		let sent = self.request.send().await;
		let response =
			sent.map_err(|e| if e.is_builder() { Error::Request(e.to_string()) } else { Error::NoAnswer(e) })?;
		let status = response.status();
		if status.as_u16() == self.success {
			return Ok(response);
		}
		let after = response.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse().ok());
		let retry_after = after.map(Duration::from_secs);
		let request_id = request_id(&response);
		let body = response.bytes().await.map_err(Error::NoAnswer)?;
		Err(match serde_json::from_slice(&body) {
			Ok(problem) => Error::Refused(Box::new(Refusal { problem, retry_after, about_run: self.about_run })),
			Err(_) => {
				let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
				Error::Status { status, retry_after, request_id, run_ended: body["run_ended"] == true }
			}
		})
	}

	async fn send(self) -> Reply<(Vec<u8>, Option<String>)> {
		let response = self.answer().await?;
		let request_id = request_id(&response);
		Ok((response.bytes().await.map_err(Error::NoAnswer)?.into(), request_id))
	}

	/// The client's own timeout is for whole answers, and a stream has no end.
	async fn stream(mut self) -> Reply<Response> {
		self.request = self.request.timeout(LONGEST_STREAM);
		self.answer().await
	}

	async fn json<T: DeserializeOwned>(self) -> Reply<T> {
		let (body, request_id) = self.send().await?;
		serde_json::from_slice(&body).map_err(|source| Error::Unreadable { source, request_id })
	}

	async fn empty(self) -> Reply<()> {
		self.send().await.map(|_| ())
	}
}

fn request_id(response: &Response) -> Option<String> {
	response.headers().get("x-request-id").and_then(|v| v.to_str().ok()).map(str::to_owned)
}

/// Keeps an id that holds `/`, `?` or `%` inside its own segment.
fn escape(segment: &str) -> String {
	let mut out = String::with_capacity(segment.len());
	for byte in segment.bytes() {
		if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
			out.push(byte.into());
		} else {
			out.push_str(&format!("%{byte:02X}"));
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use std::io::{Read, Write};

	use super::*;

	/// The runner in `guild-conformance` proves that each method works. This proves that none is missing.
	#[test]
	fn every_operation_has_a_method() {
		// NyxID sends the one, and the source of a webhook the other.
		let sent_by_others = ["receiveIdentityEvent", "receiveHook"];
		let source = include_str!("lib.rs");
		for id in OPERATIONS.iter().map(|operation| operation.id).filter(|id| !sent_by_others.contains(id)) {
			assert!(source.contains(&format!("(\"{id}\", ")), "{id} has no method");
		}
	}

	/// The address of a server that gives this answer once. `head` is the status, and headers after it.
	pub(crate) fn refuses(head: &str, body: &str) -> String {
		let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		let url = format!("http://{}", listener.local_addr().unwrap());
		let answer = format!("HTTP/1.1 {head}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
		std::thread::spawn(move || {
			let (mut stream, _) = listener.accept().unwrap();
			assert!(stream.read(&mut [0; 4096]).unwrap() > 0);
			stream.write_all(answer.as_bytes()).unwrap();
		});
		url
	}

	#[tokio::test]
	async fn only_the_declared_success_counts() {
		for (operation, path, declared) in
			[("claimWorkItem", vec!["w", "i"], 201), ("getWorkItem", vec!["w", "i"], 200), ("getHealth", vec![], 204)]
		{
			for status in [200, 201, 202, 204] {
				let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
				let url = format!("http://{}", listener.local_addr().unwrap());
				let server = std::thread::spawn(move || {
					let (mut stream, _) = listener.accept().unwrap();
					let mut request = [0; 4096];
					assert!(stream.read(&mut request).unwrap() > 0);
					let length = if status == 204 { "" } else { "content-length: 0\r\n" };
					write!(stream, "HTTP/1.1 {status} X\r\n{length}connection: close\r\n\r\n").unwrap();
				});
				let answer = Client::new(reqwest::Client::new(), &url, None).call(operation, &path).empty().await;
				server.join().unwrap();
				match answer {
					Ok(()) => assert_eq!(status, declared, "{operation} took {status} as a success"),
					Err(Error::Status { status: seen, .. }) => {
						assert_eq!(seen.as_u16(), status);
						assert_ne!(status, declared, "{operation} refused its own success");
					}
					Err(other) => panic!("{operation} {status}: {other}"),
				}
			}
		}
	}

	/// A reason or a code that is newer than this crate says nothing about the run. The field does.
	#[tokio::test]
	async fn the_refusal_says_whether_the_run_ended() {
		let problem = |code: &str, more: &str| {
			format!(r#"{{"type":"x","title":"x","status":409,"detail":"x","code":"{code}","request_id":"r"{more}}}"#)
		};
		for (body, ended) in [
			(problem("limit_reached", r#","limit":"a_new_reason""#), false),
			(problem("limit_reached", r#","limit":"a_new_reason","run_ended":true"#), true),
			(problem("limit_reached", r#","limit":"children""#), false),
			(problem("a_new_code", ""), false),
			(problem("a_new_code", r#","run_ended":true"#), true),
			(problem("stale_fence", r#","run_ended":true"#), true),
			("no JSON".to_owned(), false),
		] {
			let client = Client::new(reqwest::Client::new(), &refuses("409 X", &body), None);
			let error = client.call("createWorkItem", &["w"]).empty().await.unwrap_err();
			assert_eq!(error.ends_run(), ended, "{body}");
		}
	}

	/// A person or an agent has to read why, also if the code is newer than this crate.
	#[tokio::test]
	async fn a_refusal_with_a_new_code_keeps_what_it_says() {
		let body = r#"{"type":"x","title":"x","status":409,"detail":"The moon is full.","code":"a_new_code","request_id":"r"}"#;
		let client = Client::new(reqwest::Client::new(), &refuses("409 X", body), None);
		let error = client.call("createWorkItem", &["w"]).empty().await.unwrap_err();
		assert!(error.to_string().contains("The moon is full."), "{error}");
		assert_eq!((error.request_id(), error.repeat()), (Some("r"), None));
	}

	/// A stream ends when its replica cannot check the reader any more, and the next try can still reach that replica.
	#[tokio::test]
	async fn a_replica_that_cannot_check_the_reader_is_tried_again_after_the_usual_wait() {
		let body =
			r#"{"type":"x","title":"x","status":503,"detail":"x","code":"identity_unavailable","request_id":"r"}"#;
		let runtime = RuntimeId::try_from("rtm_01jgfjjz00xq5s8k2n7v4m3d9b".to_owned()).unwrap();
		let mut reconnect = Reconnect::default();
		assert_eq!(reconnect.ended(Duration::from_secs(60)), Duration::ZERO, "the first try comes at once");
		for wait in [1, 2, 4] {
			let url = refuses("503 X\r\nretry-after: 1", body);
			let error =
				Client::new(reqwest::Client::new(), &url, None).stream_runtime_events(&runtime).await.unwrap_err();
			assert_eq!(error.code(), Some(ErrorCode::IdentityUnavailable));
			assert!(!error.replaced(), "no other process took the stream");
			assert_eq!(error.repeat(), Some(Duration::from_secs(1)));
			assert_eq!(reconnect.failed(error.repeat()), Duration::from_secs(wait));
		}
	}

	#[test]
	fn a_path_value_cannot_leave_its_segment() {
		assert_eq!(escape("a/b?c%d é"), "a%2Fb%3Fc%25d%20%C3%A9");
		let client = Client::new(reqwest::Client::new(), "http://localhost/", None);
		assert!(client.call("getWorkItem", &["..", "x"]).bad.is_some());
	}
}
