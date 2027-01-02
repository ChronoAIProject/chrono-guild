//! Every HTTP operation. The OpenAPI document is generated from this table.

use schemars::{JsonSchema, Schema, SchemaGenerator};

use crate::{
	ask::*, common::*, contracts::*, erasure::*, error::ErrorCode, event::EventSlice, identity::*, inbox::*, org::*,
	runtime::*, trigger::*, usage::*, view::*, work::*,
};

pub type TypeFn = fn(&mut SchemaGenerator) -> Schema;

fn of<T: JsonSchema>(g: &mut SchemaGenerator) -> Schema {
	g.subschema_for::<T>()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
	Get,
	Post,
	Put,
	Patch,
	Delete,
}

/// How a repeated request stays safe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
	Safe,
	/// `Idempotency-Key` is required.
	Key,
	/// `If-Match` is required, and `Idempotency-Key` too, so a lost response can be fetched again.
	KeyAndRevision,
	/// Needs no key. The request names its end state, or carries its own identity for a repeat, such as
	/// log entry numbers or `webhook-id`.
	Natural,
}

/// Who may call. Workspace roles are cumulative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
	Public,
	/// No token. A signature proves who sent it.
	Signed,
	Subject,
	Operator,
	/// Every runtime that is connected, whatever its scopes.
	Connected,
	Directory,
	Viewer,
	Member,
	/// Whoever does the work, a person or an agent.
	Worker,
	Admin,
	RuntimeOwner,
	Runtime,
	RuntimeOrOwner,
	RuntimeOrAgentOwner,
	Holder,
	Addressee,
	AskedAgent,
	Planner,
	Messenger,
	Receiver,
	AgentOwner,
	/// An admin of the organization in NyxID.
	OrganizationAdmin,
	/// A service account that the deployment lets ask about people.
	Picker,
	/// A service account that the deployment accepts spend from.
	Reporter,
}

impl Access {
	/// Whether a runtime calls it too, for itself or for an agent, and so says in `Acting-As` which it is.
	#[cfg(feature = "spec")]
	pub(crate) const fn names_the_caller(self) -> bool {
		use Access::*;
		match self {
			Connected | Directory | Viewer | Member | Worker | Holder | Addressee | AskedAgent | Planner
			| Messenger | Receiver => true,
			Public | Signed | Subject | Operator | Admin | RuntimeOwner | Runtime | RuntimeOrOwner
			| RuntimeOrAgentOwner | AgentOwner | OrganizationAdmin | Picker | Reporter => false,
		}
	}

	/// Whether a person who was never in the workspace can call it, and is a member from then on.
	const fn enters(self) -> bool {
		use Access::*;
		matches!(
			self,
			Connected
				| Directory
				| Viewer
				| Member
				| Worker
				| Admin
				| Holder
				| Addressee
				| AskedAgent
				| Planner
				| Messenger
				| Receiver
				| RuntimeOrAgentOwner
				| AgentOwner
		)
	}
}

pub enum Output {
	Json(u16, TypeFn),
	NoContent,
	/// `text/event-stream`. Each `data` line holds this type.
	Stream(TypeFn),
}

pub struct Operation {
	pub id: &'static str,
	pub method: Method,
	pub path: &'static str,
	pub tag: &'static str,
	pub summary: &'static str,
	pub notes: &'static str,
	pub access: Access,
	/// Only a signed-in person may call it, and Guild asks NyxID at that moment.
	pub person: bool,
	/// An agent may call it for work that it holds, and then names its run.
	pub acting_run: bool,
	pub repeat: Repeat,
	/// `If-Match` can be sent, and is checked if it is.
	pub may_match: bool,
	/// It works in a workspace that a platform administrator stopped, although it is no read. See
	/// [`Operation::works_while_stopped`].
	pub while_stopped: bool,
	pub query: Option<TypeFn>,
	pub body: Option<TypeFn>,
	pub output: Output,
	pub errors: &'static [ErrorCode],
}

const fn op(
	id: &'static str,
	method: Method,
	path: &'static str,
	tag: &'static str,
	access: Access,
	repeat: Repeat,
	summary: &'static str,
) -> Operation {
	Operation {
		id,
		method,
		path,
		tag,
		summary,
		notes: "",
		access,
		person: false,
		acting_run: false,
		repeat,
		may_match: false,
		while_stopped: false,
		query: None,
		body: None,
		output: Output::NoContent,
		errors: &[],
	}
}

impl Operation {
	const fn notes(mut self, notes: &'static str) -> Self {
		self.notes = notes;
		self
	}

	const fn person(mut self) -> Self {
		self.person = true;
		self
	}

	const fn acting_run(mut self) -> Self {
		self.acting_run = true;
		self
	}

	const fn may_match(mut self) -> Self {
		self.may_match = true;
		self
	}

	const fn while_stopped(mut self) -> Self {
		self.while_stopped = true;
		self
	}

	const fn query(mut self, schema: TypeFn) -> Self {
		self.query = Some(schema);
		self
	}

	const fn body(mut self, schema: TypeFn) -> Self {
		self.body = Some(schema);
		self
	}

	const fn ok(mut self, schema: TypeFn) -> Self {
		self.output = Output::Json(200, schema);
		self
	}

	const fn created(mut self, schema: TypeFn) -> Self {
		self.output = Output::Json(201, schema);
		self
	}

	const fn stream(mut self, schema: TypeFn) -> Self {
		self.output = Output::Stream(schema);
		self
	}

	const fn errors(mut self, errors: &'static [ErrorCode]) -> Self {
		self.errors = errors;
		self
	}

	/// The one status that means the call worked and is stored.
	pub const fn success(&self) -> u16 {
		match self.output {
			Output::Json(status, _) => status,
			Output::NoContent => 204,
			Output::Stream(_) => 200,
		}
	}

	/// Whether a stopped workspace still allows this. Reads do, and so do platform administrators. Everything else
	/// has to say so, and then it starts no work.
	pub fn works_while_stopped(&self) -> bool {
		self.while_stopped || self.method == Method::Get || self.access == Access::Operator
	}

	/// Whether it is about one workspace.
	fn in_a_workspace(&self) -> bool {
		self.path.starts_with("/v1/workspaces/{workspace_id}") || self.access == Access::Signed && self.tag == TRIGGERS
	}

	/// Errors that follow from how the operation is called, plus its own.
	pub fn all_errors(&self) -> Vec<ErrorCode> {
		use ErrorCode::*;
		let mut all = vec![InvalidRequest, RateLimited, Internal, Unavailable];
		if self.access == Access::Signed {
			all.push(ErrorCode::SignatureInvalid);
		} else if self.access != Access::Public {
			all.extend([Unauthenticated, Forbidden, NotFound, IdentityUnavailable]);
		}
		if self.person {
			all.push(PersonRequired);
		}
		if self.access == Access::Holder || self.acting_run {
			all.extend([StaleFence, PreconditionRequired]);
		}
		match self.repeat {
			Repeat::Safe | Repeat::Natural => {}
			Repeat::Key => all.extend([IdempotencyConflict, IdempotencyInFlight, PreconditionRequired]),
			Repeat::KeyAndRevision => {
				all.extend([IdempotencyConflict, IdempotencyInFlight, PreconditionRequired, RevisionMismatch])
			}
		}
		if self.may_match {
			all.push(RevisionMismatch);
		}
		if self.body.is_some() {
			all.push(PayloadTooLarge);
		}
		if self.in_a_workspace() && !self.works_while_stopped() {
			all.push(InvalidState);
		}
		// The first request of someone new makes them a member, and the workspace can be full.
		if self.in_a_workspace() && self.access.enters() {
			all.push(LimitReached);
		}
		all.extend(self.errors);
		all.sort_by_key(|code| (code.status(), code.as_str()));
		all.dedup();
		all
	}
}

use Access as A;
use ErrorCode as E;
use Method::*;
use Repeat as R;

const WORKSPACES: &str = "Workspaces";
const DEPARTMENTS: &str = "Departments";
const PROJECTS: &str = "Projects";
const RUNTIMES: &str = "Runtimes";
const AGENTS: &str = "Agents";
const CONTRACTS: &str = "Contracts";
const WORK: &str = "Work items";
const RUNS: &str = "Runs";
const ASKS: &str = "Asks";
const TALK: &str = "Comments and artifacts";
const TRIGGERS: &str = "Triggers";
const EVENTS: &str = "Events";
const PEOPLE: &str = "Me";
const OPERATIONS_TAG: &str = "Service";

pub const CORE_OPERATIONS: &[&str] = &[
	"getMe",
	"createWorkspace",
	"getWorkspace",
	"listMembers",
	"putMember",
	"removeMember",
	"listRuntimes",
	"createRuntime",
	"getRuntime",
	"listConnections",
	"putConnection",
	"removeConnection",
	"listRuntimeConnections",
	"resumeConnection",
	"listAgents",
	"getAgent",
	"putAgent",
	"archiveAgent",
	"createWorkItem",
	"getWorkItem",
	"listWorkItems",
	"assignWorkItem",
	"closeWorkItem",
	"claimWorkItem",
	"listRuns",
	"getRun",
	"heartbeatRun",
	"submitRun",
	"releaseRun",
	"failRun",
	"getAsk",
	"answerAsk",
	"listArtifacts",
	"receiveIdentityEvent",
	"getHealth",
	"getReadiness",
];

/// What a product needs that shows Guild to people, beyond the core set.
pub const PEOPLE_OPERATIONS: &[&str] = &[
	"getMyWorkspaces",
	"updateWorkspace",
	"getPeriodUse",
	"getUsage",
	"getWorkStats",
	"getTeam",
	"restoreAgent",
	"getWorkTree",
	"listInvitations",
	"createInvitation",
	"revokeInvitation",
	"previewInvitation",
	"acceptInvitation",
	"listDepartments",
	"createDepartment",
	"getDepartment",
	"updateDepartment",
	"updateWorkItem",
	"startWorkItem",
	"resumeWorkItem",
	"streamRunLog",
	"listRunLog",
	"askCoordinator",
	"listAsks",
	"listComments",
	"createComment",
	"getComment",
	"listInbox",
	"updateInboxEntry",
	"listTriggers",
	"createTrigger",
	"getTrigger",
	"updateTrigger",
	"deleteTrigger",
	"listEvents",
	"streamEvents",
];

pub const OPERATIONS: &[Operation] = &[
	op("getMe", Get, "/v1/me", PEOPLE, A::Subject, R::Safe, "Show who the caller is")
		.notes("Has where the caller is a member, the runtimes that they own or authenticate as, and the version of the contract that this Guild serves. A key of an agent gets `forbidden`. It finds the version with `getReadiness`, and itself with `listAgents`.")
		.ok(of::<Me>),
	op("getMyWorkspaces", Get, "/v1/me/workspaces", PEOPLE, A::Subject, R::Safe, "List where the signed-in person can work")
		.person()
		.notes("Shows the workspaces that the person is in, and those of their organizations that they can enter. It makes nobody a member. The first call into a workspace that is open to the organization does, so make one only for a workspace that the person chose. The names of organizations come from NyxID, which tells them only to clients that it approved.")
		.ok(of::<MyWorkspaces>),
	op("findWorkspaces", Post, "/v1/people/workspaces", PEOPLE, A::Picker, R::Natural, "List where a named person can work")
		.notes("For a product in which a person chooses a workspace, such as NyxID. It only reads. Guild checks every organization with NyxID and leaves out what the person cannot enter. Each call is counted in the audit records of platform administrators.")
		.body(of::<FindWorkspaces>)
		.ok(of::<FoundWorkspaces>),
	op("listInbox", Get, "/v1/me/inbox", PEOPLE, A::Subject, R::Safe, "List the caller's inbox across workspaces")
		.query(of::<InboxQuery>)
		.ok(of::<Page<InboxEntry>>),
	op("updateInboxEntry", Put, "/v1/me/inbox/{inbox_entry_id}", PEOPLE, A::Subject, R::Natural, "Mark an inbox entry")
		.while_stopped()
		.body(of::<UpdateInboxEntry>)
		.ok(of::<InboxEntry>),
	op("createWorkspace", Post, "/v1/workspaces", WORKSPACES, A::Subject, R::Key, "Create a workspace")
		.notes("A person creates one for themselves. For an organization, the caller must be an admin of it in NyxID, or a platform administrator. An owner can have only one workspace with the same `key_prefix`, and archived ones count. The same holds for `external_id`.")
		.person()
		.body(of::<CreateWorkspace>)
		.created(of::<Workspace>)
		.errors(&[E::LimitReached, E::AlreadyExists]),
	op("getWorkspace", Get, "/v1/workspaces/{workspace_id}", WORKSPACES, A::Connected, R::Safe, "Read a workspace")
		.ok(of::<Workspace>),
	op(
		"updateWorkspace",
		Patch,
		"/v1/workspaces/{workspace_id}",
		WORKSPACES,
		A::Admin,
		R::KeyAndRevision,
		"Change a workspace",
	)	.person()

	.body(of::<UpdateWorkspace>)
	.ok(of::<Workspace>)
		.errors(&[E::LimitReached]),
	op(
		"recoverWorkspace",
		Post,
		"/v1/workspaces/{workspace_id}/recover",
		WORKSPACES,
		A::OrganizationAdmin,
		R::Natural,
		"Take over a workspace of one's organization",
	)
	.person()
	.notes("For when nobody who can answer for the workspace is left. The caller must be an admin of the organization in NyxID. They become an owner, also if they left or were removed before. If the escalation contact can no longer work here, the caller takes its place and gets its open asks. While an erasure of the caller runs here, the answer is `invalid_state`.")
	.ok(of::<Member>)
	.errors(&[E::InvalidState]),
	op(
		"getPeriodUse",
		Get,
		"/v1/workspaces/{workspace_id}/period-use",
		WORKSPACES,
		A::Viewer,
		R::Safe,
		"Read how much of each period limit is used",
	)
	.notes("Counts the same numbers as a claim. Work can also wait for a limit of its own, of work above it, or of another department above it. A runtime needs the `workspace_read` scope.")
	.query(of::<PeriodUseQuery>)
	.ok(of::<PeriodUse>),
	op(
		"getUsage",
		Get,
		"/v1/workspaces/{workspace_id}/usage",
		WORKSPACES,
		A::Viewer,
		R::Safe,
		"Read what was used on some days, by department, root or agent",
	)
	.notes("For costs over time. How much room a limit has is in `getPeriodUse`. A runtime needs the `workspace_read` scope.")
	.query(of::<UsageQuery>)
	.ok(of::<UsageReport>),
	op(
		"getWorkStats",
		Get,
		"/v1/workspaces/{workspace_id}/work-stats",
		WORKSPACES,
		A::Viewer,
		R::Safe,
		"Read counts and time taken by agent or department",
	)
	.notes("Counts closed work items without children by closure date. Only completed items with valid times enter the mean and median. A runtime needs the `workspace_read` scope. More than 10,000 matches give `range_too_large`. While an upgrade is incomplete the report gives `unavailable`.")
	.query(of::<WorkStatsQuery>)
	.ok(of::<WorkStatsReport>)
	.errors(&[E::RangeTooLarge]),
	op(
		"reportSpend",
		Post,
		"/v1/workspaces/{workspace_id}/spend-reports",
		WORKSPACES,
		A::Reporter,
		R::Natural,
		"Report what a run or an answer of someone else cost",
	)
	.while_stopped()
	.notes("For a service that calls the model for the agent and so knows the price. It also counts after the run has ended. The answer is `not_found` unless the run or ask names you as its `spend_reporter` and `payer` owns the agent.")
	.body(of::<ReportSpend>)
	.ok(of::<SpendReported>),
	op(
		"getTeam",
		Get,
		"/v1/workspaces/{workspace_id}/team",
		WORKSPACES,
		A::Directory,
		R::Safe,
		"Read who is here and what they work on",
	)
	.notes("Departments and agents in one list, with all departments first. An agent or runtime without the `workspace_read` scope sees the work of its own agents only. With `may_start_for`, each agent says whether the caller may start it for this work.")
	.query(of::<AgentQuery>)
	.ok(of::<Team>),
	op("listMembers", Get, "/v1/workspaces/{workspace_id}/members", WORKSPACES, A::Directory, R::Safe, "List members")
		.notes("Whoever left is there too, with `active` set to `false`.")
		.query(of::<PageQuery>)
		.ok(of::<Page<Member>>),
	op(
		"putMember",
		Put,
		"/v1/workspaces/{workspace_id}/members/{subject}",
		WORKSPACES,
		A::Admin,
		R::Natural,
		"Add a person or change their role",
	)	.person()

	.notes("`subject` is the person's NyxID subject id. Only an owner may grant or remove `owner` or `admin`. In a workspace of an organization, admins of the organization can also grant and remove `admin`. If the workspace belongs to this person and they stop being an owner, it goes to another owner, as in `removeMember`. The agents of a `viewer` do nothing: their runs end, which counts as no attempt, and their open asks go to the escalation contact. If the person was that contact and gets a role below `member`, you become it, or an owner if you are this person. While an erasure of this person runs here, the answer is `invalid_state`.")
	.body(of::<PutMember>)
	.ok(of::<Member>)
	.errors(&[E::LimitReached, E::InvalidState]),
	op(
		"removeMember",
		Delete,
		"/v1/workspaces/{workspace_id}/members/{subject}",
		WORKSPACES,
		A::Admin,
		R::Natural,
		"Remove a person, or leave",
	)
	.while_stopped()
	.person()

	.notes("Everyone may also call this for themselves, to leave. That needs no role, so it also works when NyxID names a lower one than Guild, or none. Only an owner may remove another owner, and the last one stays until someone else is an owner. For admins it is the same as in `putMember`. If the workspace belongs to the person who goes, it goes to the other owner. With several others, name one in `new_owner`, and without it the answer is `invalid_request`. The new owner pays for the agents that the workspace owns, so Guild switches these off until the new owner switches them on. It archives the person's agents, disconnects their `private` runtimes, disables triggers they originated and moves their open asks to the escalation contact. Agents that the workspace owns stay. A person who comes back has the same member id, and their triggers stay disabled. Whoever is out already gets the same answer.")
	.query(of::<RemoveMember>)
	.errors(&[E::InvalidState]),
	op(
		"listInvitations",
		Get,
		"/v1/workspaces/{workspace_id}/invitations",
		WORKSPACES,
		A::Admin,
		R::Safe,
		"List open invitation links",
	)
	.query(of::<PageQuery>)
	.ok(of::<Page<Invitation>>),
	op(
		"createInvitation",
		Post,
		"/v1/workspaces/{workspace_id}/invitations",
		WORKSPACES,
		A::Admin,
		R::Key,
		"Make an invitation link",
	)
	.notes("The link works once, for 7 days. No link gives `owner`, and only an owner's link gives `admin`. A workspace can have 50 open links, and one more gets `limit_reached` with `invitations_per_workspace`. A repeat with the same key gets a new `token`, and the earlier one stops working.")
	.person()
	.body(of::<CreateInvitation>)
	.created(of::<NewInvitation>)
	.errors(&[E::InvalidState, E::LimitReached]),
	op(
		"revokeInvitation",
		Delete,
		"/v1/workspaces/{workspace_id}/invitations/{invitation_id}",
		WORKSPACES,
		A::Admin,
		R::Natural,
		"Revoke an invitation link",
	)
	.while_stopped()
	.notes("Also works for a link that is used, expired or revoked already.")
	.person(),
	op(
		"previewInvitation",
		Post,
		"/v1/workspaces/{workspace_id}/invitations/{invitation_id}/preview",
		WORKSPACES,
		A::Subject,
		R::Natural,
		"See what an invitation link offers",
	)
	.while_stopped()
	.notes("Changes nothing. The token is in the body, so that it is in no address. An unknown, used, revoked or expired link always gets the same `not_found`.")
	.body(of::<InvitationToken>)
	.ok(of::<InvitationPreview>),
	op(
		"acceptInvitation",
		Post,
		"/v1/workspaces/{workspace_id}/invitations/{invitation_id}/accept",
		WORKSPACES,
		A::Subject,
		R::Key,
		"Join a workspace with an invitation link",
	)
	.notes("Uses the link up. The caller's name comes from their sign-in. Someone who is in the workspace already gets `already_exists`, keeps their role and leaves the link unused. An unknown, used, revoked or expired link always gets the same `not_found`. While an erasure of the caller runs here, the answer is `invalid_state`, and the link stays good.")
	.person()
	.body(of::<InvitationToken>)
	.ok(of::<Member>)
	.errors(&[E::LimitReached, E::AlreadyExists, E::InvalidState]),
	op("listAudit", Get, "/v1/workspaces/{workspace_id}/audit", WORKSPACES, A::Admin, R::Safe, "List audit records, newest first")
		.query(of::<PageQuery>)
		.ok(of::<Page<AuditRecord>>),
	op("listDepartments", Get, "/v1/workspaces/{workspace_id}/departments", DEPARTMENTS, A::Directory, R::Safe, "List departments")
		.notes("Archived ones are there too.")
		.query(of::<ExternalIdQuery>)
		.ok(of::<Page<Department>>),
	op("createDepartment", Post, "/v1/workspaces/{workspace_id}/departments", DEPARTMENTS, A::Admin, R::Key, "Create a department")
		.person()
		.body(of::<CreateDepartment>)
		.created(of::<Department>)
		.errors(&[E::LimitReached, E::AlreadyExists, E::InvalidState]),
	op(
		"getDepartment",
		Get,
		"/v1/workspaces/{workspace_id}/departments/{department_id}",
		DEPARTMENTS,
		A::Directory,
		R::Safe,
		"Read a department",
	)
	.ok(of::<Department>),
	op(
		"updateDepartment",
		Patch,
		"/v1/workspaces/{workspace_id}/departments/{department_id}",
		DEPARTMENTS,
		A::Admin,
		R::KeyAndRevision,
		"Change a department",
	)
	.person()
	.notes("An archived department takes no new work, and only `state` can bring it back. Runs go on. Work queued for it waits for a decision.")
	.body(of::<UpdateDepartment>)
	.ok(of::<Department>)
	.errors(&[E::LimitReached, E::AlreadyExists, E::InvalidState]),
	op("listProjects", Get, "/v1/workspaces/{workspace_id}/projects", PROJECTS, A::Directory, R::Safe, "List projects")
		.notes("Archived ones are there too.")
		.query(of::<PageQuery>)
		.ok(of::<Page<Project>>),
	op("createProject", Post, "/v1/workspaces/{workspace_id}/projects", PROJECTS, A::Member, R::Key, "Create a project")
		.body(of::<CreateProject>)
		.created(of::<Project>)
		.errors(&[E::LimitReached, E::AlreadyExists, E::InvalidState]),
	op("getProject", Get, "/v1/workspaces/{workspace_id}/projects/{project_id}", PROJECTS, A::Directory, R::Safe, "Read a project")
		.ok(of::<Project>),
	op(
		"updateProject",
		Patch,
		"/v1/workspaces/{workspace_id}/projects/{project_id}",
		PROJECTS,
		A::Worker,
		R::KeyAndRevision,
		"Change a project",
	)
	.notes("For admins, the project's lead and the person who created it. An agent that leads it can change only the `description`.")
	.body(of::<UpdateProject>)
	.ok(of::<Project>)
	.errors(&[E::LimitReached, E::AlreadyExists, E::InvalidState]),
	op("listRuntimes", Get, "/v1/runtimes", RUNTIMES, A::Subject, R::Safe, "List runtimes the caller owns or may connect")
		.notes("These are the runtimes that the caller owns or authenticates as, and every `public` one. A `private` runtime of another member is not in the list. An admin connects it by its id. With `external_id`, it lists only one that the caller owns.")
		.query(of::<ExternalIdQuery>)
		.ok(of::<Page<Runtime>>),
	op("createRuntime", Post, "/v1/runtimes", RUNTIMES, A::Subject, R::Key, "Register a runtime")
		.person()
		.notes("For `push`, the response holds the signing secret. Only a repeat with the same key returns it again. Only a platform administrator can create a `public` runtime.")
		.body(of::<CreateRuntime>)
		.created(of::<RuntimeAndSecret>)
		.errors(&[E::LimitReached, E::AlreadyExists]),
	op("getRuntime", Get, "/v1/runtimes/{runtime_id}", RUNTIMES, A::Subject, R::Safe, "Read a runtime")
		.notes("A runtime that the caller may not see looks like one that does not exist.")
		.ok(of::<Runtime>),
	op("updateRuntime", Patch, "/v1/runtimes/{runtime_id}", RUNTIMES, A::RuntimeOwner, R::KeyAndRevision, "Change a runtime")
		.person()
		.notes("Changing from `stream` to `push` creates a signing secret, and the response holds it. A runtime can be archived or made `private` only when no workspace connects it. For a `private` one, the refusal names those that do. An admin of each can end the connection with `removeConnection`.")
		.body(of::<UpdateRuntime>)
		.ok(of::<RuntimeAndSecret>)
		.errors(&[E::LimitReached, E::AlreadyExists, E::InvalidState]),
	op(
		"rotateRuntimeSecret",
		Post,
		"/v1/runtimes/{runtime_id}/rotate-secret",
		RUNTIMES,
		A::RuntimeOwner,
		R::Key,
		"Replace the signing secret",
	)
	.person()
	.notes("During the overlap every push carries one signature for each secret. A repeat with the same key returns the same secret. For a public runtime, approval on a page also needs a current platform administrator.")
	.body(of::<RotateSecret>)
	.ok(of::<IssuedSecret>)
	.errors(&[E::LimitReached, E::InvalidState]),
	op(
		"listRuntimeConnections",
		Get,
		"/v1/runtimes/{runtime_id}/connections",
		RUNTIMES,
		A::RuntimeOrOwner,
		R::Safe,
		"List the workspaces that connect this runtime",
	)
	.query(of::<PageQuery>)
	.ok(of::<Page<Connection>>),
	op("listConnections", Get, "/v1/workspaces/{workspace_id}/runtimes", RUNTIMES, A::Viewer, R::Safe, "List connected runtimes")
		.query(of::<PageQuery>)
		.ok(of::<Page<Connection>>),
	op(
		"putConnection",
		Put,
		"/v1/workspaces/{workspace_id}/runtimes/{runtime_id}",
		RUNTIMES,
		A::Admin,
		R::Natural,
		"Connect a runtime or change its scopes",
	)
	.person()
	.notes("Delivery starts with the event that records the connection.")
	.body(of::<PutConnection>)
	.ok(of::<Connection>)
	.errors(&[E::IdempotencyConflict, E::IdempotencyInFlight]),
	op(
		"removeConnection",
		Delete,
		"/v1/workspaces/{workspace_id}/runtimes/{runtime_id}",
		RUNTIMES,
		A::Admin,
		R::Natural,
		"Disconnect a runtime",
	)
	.while_stopped()
	.person()
	.notes("Revokes its active runs and archives its agents. Delivery stops after the event that records the disconnection. Events that Guild kept only for this runtime can then be deleted."),
	op(
		"resumeConnection",
		Post,
		"/v1/workspaces/{workspace_id}/runtimes/{runtime_id}/resume",
		RUNTIMES,
		A::Admin,
		R::Key,
		"Resume suspended delivery",
	)
	.notes("The runtime's own principal may also call this. Anyone else must be signed in as a person.")
	.ok(of::<Connection>)
	.errors(&[E::PersonRequired]),
	op(
		"seekConnection",
		Post,
		"/v1/workspaces/{workspace_id}/runtimes/{runtime_id}/seek",
		RUNTIMES,
		A::Admin,
		R::Key,
		"Replay or skip events",
	)
	.notes("The runtime's own principal may also call this. Anyone else must be signed in as a person. An open stream closes.")
	.body(of::<SeekConnection>)
	.ok(of::<Connection>)
	.errors(&[E::PersonRequired, E::EventsGone]),
	op("listAgents", Get, "/v1/workspaces/{workspace_id}/agents", AGENTS, A::Connected, R::Safe, "List agents")
		.notes("Archived ones are there too. With `may_start_for`, each agent says whether the caller may start it for this work. A runtime with neither `work_perform` nor `workspace_read` sees only its own agents.")
		.query(of::<AgentQuery>)
		.ok(of::<Page<Agent>>),
	op("createAgent", Post, "/v1/workspaces/{workspace_id}/agents", AGENTS, A::Member, R::Key, "Register an agent that calls by itself")
		.person()
		.notes("Registers the agent and ties its key in one step. It has `calls_by_itself`, and needs no runtime and no connection. Its owner or an admin changes it with `putAgent` and withdraws it with `archiveAgent`, both with its `runtime_id` and `external_id`. While nothing comes with its key, nobody can give it work.")
		.body(of::<CreateAgent>)
		.created(of::<Agent>)
		.errors(&[E::LimitReached, E::AlreadyExists]),
	op("getAgent", Get, "/v1/workspaces/{workspace_id}/agents/{agent_id}", AGENTS, A::Connected, R::Safe, "Read an agent")
		.notes("With `may_start_for`, the agent says whether the caller may start it for this work, as in `listAgents`. A runtime with neither `work_perform` nor `workspace_read` can read only its own agents.")
		.query(of::<OneAgentQuery>)
		.ok(of::<Agent>),
	op(
		"putAgent",
		Put,
		"/v1/workspaces/{workspace_id}/runtimes/{runtime_id}/agents/{external_id}",
		AGENTS,
		A::Runtime,
		R::Natural,
		"Register or change an agent",
	)
	.notes("Needs the `agents_manage` scope. For an agent with `calls_by_itself`, its owner or an admin calls this as a signed-in person. A call with an agent's key or through an app gets `person_required`. When a person has removed the agent, registration succeeds with `state` set to `archived` and `removed` present. A new process, machine or model behind the same agent uses the same `external_id`, and the agent keeps its id and history. The `external_id` of a new agent must not be `.` or `..`, and must not contain `/`, `\\` or control characters.")
	.body(of::<PutAgent>)
	.ok(of::<Agent>)
	.errors(&[E::LimitReached, E::InvalidState, E::PersonRequired]),
	op(
		"archiveAgent",
		Delete,
		"/v1/workspaces/{workspace_id}/runtimes/{runtime_id}/agents/{external_id}",
		AGENTS,
		A::RuntimeOrAgentOwner,
		R::Natural,
		"Take one agent off the team",
	)
	.while_stopped()
	.query(of::<ArchiveAgentQuery>)
	.notes("A signed-in person who owns the agent or is a workspace admin can remove it until a workspace admin calls `restoreAgent`. A runtime with `agents_manage` archives its agent until the next registration, even when its principal is a person. In both roles, send `as_person=true` to remove it as a person. A runtime also gets `204` for an unknown agent.")
	.errors(&[E::PersonRequired]),
	op(
		"restoreAgent",
		Post,
		"/v1/workspaces/{workspace_id}/agents/{agent_id}/restore",
		AGENTS,
		A::Admin,
		R::KeyAndRevision,
		"Bring back an agent that a person removed",
	)
	.person()
	.notes("Use the revision of the agent. It returns to the state its runtime registered. If the registration ended, the agent stays archived until registered again. This leaves every switch as it was.")
	.ok(of::<Agent>)
	.errors(&[E::LimitReached, E::InvalidState]),
	op(
		"updateAgent",
		Patch,
		"/v1/workspaces/{workspace_id}/agents/{agent_id}",
		AGENTS,
		A::AgentOwner,
		R::KeyAndRevision,
		"Stop or allow new offers to an agent",
	)
	.person()
	.notes("Switched off, the agent gets no offer and no ask. What it runs goes on. Asks that are open to it go to the escalation contact. Whoever switched it off has to switch it on again: its owner, or an admin for the agent of someone else. An agent of the workspace waits for any admin, or for the new owner if the workspace has one. Everyone else gets `forbidden`. If others keep it off too, the answer is `200` with `enabled` still false, and `switched_off` has the next one.")
	.body(of::<UpdateAgent>)
	.ok(of::<Agent>),
	op(
		"moveAgent",
		Post,
		"/v1/workspaces/{workspace_id}/agents/{agent_id}/move",
		AGENTS,
		A::AgentOwner,
		R::Key,
		"Move an agent to another runtime",
	)
	.person()
	.notes("The agent keeps its id, history and open work. Its active runs end with `restart` unless `on_failure` is `end`, in which case the work fails. The old runtime can no longer act for it.")
	.body(of::<MoveAgent>)
	.ok(of::<Agent>)
	.errors(&[E::AlreadyExists, E::InvalidState]),
	op(
		"putAgentKey",
		Put,
		"/v1/workspaces/{workspace_id}/agents/{agent_id}/keys/{key_id}",
		AGENTS,
		A::AgentOwner,
		R::Natural,
		"Let a NyxID agent key sign in as this agent",
	)
	.person()
	.notes("`key_id` is NyxID's id of the key, never the key itself. The key must belong to the agent's owner. Guild cannot check that here, because it learns the owner only when the key signs in. So the id of someone else's key is stored but never signs in, and `keys` of the agent says so after the first try. An agent can have several, so a new key can be added before the old one is removed.")
	.ok(of::<Agent>)
	.errors(&[E::LimitReached, E::AlreadyExists, E::InvalidState]),
	op(
		"removeAgentKey",
		Delete,
		"/v1/workspaces/{workspace_id}/agents/{agent_id}/keys/{key_id}",
		AGENTS,
		A::AgentOwner,
		R::Natural,
		"Stop a NyxID agent key from signing in as this agent",
	)
	.while_stopped()
	.person(),
	op("listWorkItems", Get, "/v1/workspaces/{workspace_id}/work-items", WORK, A::Viewer, R::Safe, "List work items")
		.query(of::<WorkItemQuery>)
		.ok(of::<Page<WorkItem>>),
	op("createWorkItem", Post, "/v1/workspaces/{workspace_id}/work-items", WORK, A::Member, R::Key, "Create a work item")
		.notes("An agent may create children of a work item it holds. With `Acting-Run`, `parent_id` must be the work item of that run. A runtime needs `work_create` to create a root. A root with `follows_id` counts toward `max_follow_ups`.")
		.acting_run()
		.body(of::<CreateWorkItem>)
		.created(of::<WorkItem>)
		.errors(&[E::LimitReached, E::DependencyCycle, E::InvalidState, E::NotIndependent]),
	op(
		"getWorkTree",
		Get,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/tree",
		WORK,
		A::Viewer,
		R::Safe,
		"Read the tree that a work item is in",
	)
	.notes("The root and everything below it, whichever of them the path names. A page has at most 100 work items.")
	.query(of::<PageQuery>)
	.ok(of::<WorkTree>),
	op("getWorkItem", Get, "/v1/workspaces/{workspace_id}/work-items/{work_item_id}", WORK, A::Viewer, R::Safe, "Read a work item")
		.notes("`work_item_id` may also be the key, for example `OPS-42`, also in small letters.")
		.ok(of::<WorkItem>),
	op(
		"listWorkItemHistory",
		Get,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/history",
		WORK,
		A::Viewer,
		R::Safe,
		"List every change to a work item, oldest first",
	)
	.query(of::<PageQuery>)
	.ok(of::<Page<HistoryEntry>>),
	op(
		"updateWorkItem",
		Patch,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}",
		WORK,
		A::Planner,
		R::KeyAndRevision,
		"Change a work item's description or plan",
	)
	.acting_run()
	.notes("The holder of the parent may also call this. Raising or removing a limit, or changing a review that is already set, needs a signed-in person. So does every change while a decision is open.")
	.body(of::<UpdateWorkItem>)
	.ok(of::<WorkItem>)
	.errors(&[E::InvalidState, E::NotIndependent, E::PersonRequired]),
	op(
		"startWorkItem",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/start",
		WORK,
		A::Planner,
		R::Key,
		"Move a work item from the backlog to the queue, or start failed work again",
	)
	.may_match()
	.acting_run()
	.notes("The holder of the parent may also call this for work in the backlog. Failed work needs a signed-in person and an open parent if it has one. With `on_failure` set to `end`, it cannot start again. It keeps its id, its assignee, its history and what the agent saved.")
	.ok(of::<WorkItem>)
	.errors(&[E::InvalidState, E::PersonRequired, E::LimitReached]),
	op(
		"shelveWorkItem",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/shelve",
		WORK,
		A::Planner,
		R::Key,
		"Move a queued work item back to the backlog",
	)
	.may_match()
	.ok(of::<WorkItem>)
	.errors(&[E::InvalidState]),
	op(
		"assignWorkItem",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/assign",
		WORK,
		A::Planner,
		R::Key,
		"Assign or reassign a work item",
	)
	.may_match()
	.acting_run()
	.notes("The holder of the parent may also call this. While a decision is open it needs a signed-in person, and answers the decision with `reassign`. With `on_failure` set to `end`, Guild refuses reassignment after the first claim, even during review or a decision. Send the work item's `revision` in `If-Match` to assign only what you saw. If it changed, the decision stays open.")
	.body(of::<Assign>)
	.ok(of::<WorkItem>)
	.errors(&[E::InvalidState, E::NotIndependent, E::PersonRequired]),
	op(
		"declineWorkItem",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/decline",
		WORK,
		A::Worker,
		R::Key,
		"Refuse an offered work item",
	)
	.may_match()
	.notes("Only the assignee may decline. That is a person, or an agent that its runtime names in `Acting-As`. After the first claim, declining work with `on_failure` set to `end` fails it permanently.")
	.body(of::<Decline>)
	.ok(of::<WorkItem>)
	.errors(&[E::InvalidState]),
	op(
		"resumeWorkItem",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/resume",
		WORK,
		A::Planner,
		R::Key,
		"End an authorization or time pause",
	)
	.may_match()
	.notes("Only the runtime that paused, or a signed-in person. Refused while a decision is open.")
	.body(of::<Resume>)
	.ok(of::<WorkItem>)
	.errors(&[E::InvalidState, E::StaleFence, E::PersonRequired]),
	op(
		"closeWorkItem",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/close",
		WORK,
		A::Planner,
		R::Key,
		"Cancel or reject a work item and its open descendants",
	)
	.may_match()
	.acting_run()
	.notes("The holder of the parent may also call this. While a decision is open, only a signed-in person can close the item, except that the originator may cancel it with a member key. Closing withdraws the decision.")
	.body(of::<Close>)
	.ok(of::<WorkItem>)
	.errors(&[E::InvalidState, E::PersonRequired]),
	op(
		"putBlocker",
		Put,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/blockers/{blocker_id}",
		WORK,
		A::Planner,
		R::Natural,
		"Make a work item wait for another",
	)
	.may_match()
	.acting_run()
	.notes("The holder of the parent may also call this. While a decision is open it needs a signed-in person.")
	.ok(of::<WorkItem>)
	.errors(&[E::LimitReached, E::DependencyCycle, E::InvalidState, E::PersonRequired]),
	op(
		"removeBlocker",
		Delete,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/blockers/{blocker_id}",
		WORK,
		A::Planner,
		R::Natural,
		"Stop waiting for another work item",
	)
	.may_match()
	.acting_run()
	.notes("The holder of the parent may also call this. An agent may remove only a blocker that an agent added. While a decision is open it needs a signed-in person.")
	.ok(of::<WorkItem>)
	.errors(&[E::InvalidState, E::PersonRequired]),
	op(
		"putParticipant",
		Put,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/participants/{participant_id}",
		TALK,
		A::Planner,
		R::Natural,
		"Let an agent take part in the conversation on a work item",
	)
	.may_match()
	.notes("`participant_id` is the id of an agent, or of a department for all of its agents. The `access` of the agent must allow it, as for a question. The agent reads the work item and comments on it while it is open. This starts nobody. An agent cannot name itself. While a decision is open it needs a signed-in person.")
	.ok(of::<WorkItem>)
	.errors(&[E::LimitReached, E::InvalidState, E::PersonRequired]),
	op(
		"removeParticipant",
		Delete,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/participants/{participant_id}",
		TALK,
		A::Planner,
		R::Natural,
		"Take an agent out of the conversation on a work item",
	)
	.may_match()
	.notes("The agent's comments stay. If nothing else connects it with the work item, it cannot read it any more. While a decision is open it needs a signed-in person.")
	.ok(of::<WorkItem>)
	.errors(&[E::InvalidState, E::PersonRequired]),
	op(
		"watchWorkItem",
		Put,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/watch",
		WORK,
		A::Viewer,
		R::Natural,
		"Get inbox entries when a work item finishes",
	),
	op(
		"unwatchWorkItem",
		Delete,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/watch",
		WORK,
		A::Viewer,
		R::Natural,
		"Stop watching a work item",
	),
	op(
		"claimWorkItem",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/claim",
		RUNS,
		A::Worker,
		R::Key,
		"Claim a work item and receive its briefing",
	)
	.may_match()
	.notes("Exactly one claim succeeds for each offer. A runtime claims for one of its agents, which it names in `Acting-As`. Without the header, only a signed-in person can claim, for themselves. A repeat with the same key returns the briefing only while that run is active, and `stale_fence` after.")
	.body(of::<Claim>)
	.created(of::<Briefing>)
	.errors(&[E::NotClaimable, E::StaleFence, E::PersonRequired, E::NotIndependent]),
	op("listRuns", Get, "/v1/workspaces/{workspace_id}/work-items/{work_item_id}/runs", RUNS, A::Viewer, R::Safe, "List a work item's runs")
		.query(of::<PageQuery>)
		.ok(of::<Page<Run>>),
	op("getRun", Get, "/v1/workspaces/{workspace_id}/runs/{run_id}", RUNS, A::Viewer, R::Safe, "Read a run").ok(of::<Run>),
	op(
		"heartbeatRun",
		Post,
		"/v1/workspaces/{workspace_id}/runs/{run_id}/heartbeat",
		RUNS,
		A::Holder,
		R::Natural,
		"Renew the lease and report progress and usage",
	)
	.while_stopped()
	.notes("Usage is stored even if it uses up a limit. Then the run ends, and `state` in the response says so. It also ends in a workspace that is stopped.")
	.body(of::<Heartbeat>)
	.ok(of::<Run>),
	op("submitRun", Post, "/v1/workspaces/{workspace_id}/runs/{run_id}/submit", RUNS, A::Holder, R::Key, "Submit the result")
		.while_stopped()
		.notes("Completes the work item, or sends it to review. The result is stored even if its usage uses up a limit. Then the work item waits for a decision that can accept it. If a stop of the workspace ended the run, the result still counts while the stop lasts unless `on_failure` is `end`.")
		.body(of::<Submit>)
		.ok(of::<WorkItem>)
		.errors(&[E::LimitReached, E::OpenChildren, E::InvalidState, E::NotIndependent]),
	op("pauseRun", Post, "/v1/workspaces/{workspace_id}/runs/{run_id}/pause", RUNS, A::Holder, R::Key, "Stop until something happens")
		.notes("With `on_failure` set to `end`, only the holder who paused can claim the work again. Without a nonempty `continuation` saved here or in a heartbeat, the item fails when the wait ends. If the wait is already over, the work item returns to the queue at once. Only from the third short pause in a row does it wait there for 10 seconds.")
		.body(of::<Pause>)
		.ok(of::<WorkItem>),
	op("handOffRun", Post, "/v1/workspaces/{workspace_id}/runs/{run_id}/hand-off", RUNS, A::Holder, R::Key, "Give the work to someone else")
		.notes("Refused with `invalid_state` when `on_failure` is `end`. The run stays active.")
		.body(of::<HandOff>)
		.ok(of::<WorkItem>)
		.errors(&[E::LimitReached, E::NotIndependent, E::InvalidState]),
	op("releaseRun", Post, "/v1/workspaces/{workspace_id}/runs/{run_id}/release", RUNS, A::Holder, R::Key, "Give up the run")
		.while_stopped()
		.notes("With `on_failure` set to `end`, the work item fails even when `counts` is false. Otherwise it returns to the queue or stops at a limit.")
		.body(of::<Release>)
		.ok(of::<WorkItem>),
	op("failRun", Post, "/v1/workspaces/{workspace_id}/runs/{run_id}/fail", RUNS, A::Holder, R::Key, "Report a failure")
		.while_stopped()
		.notes("With `on_failure` set to `end`, the work item fails regardless of `retryable`. Otherwise, if a stop of the workspace ended the run, a failure with `retryable` as `false` still counts while the stop lasts.")
		.body(of::<Fail>)
		.ok(of::<WorkItem>),
	op("appendRunLog", Post, "/v1/workspaces/{workspace_id}/runs/{run_id}/log", RUNS, A::Holder, R::Natural, "Append to the run's log")
		.while_stopped()
		.notes("Entry numbers make a repeat safe. Accepted for 60 seconds after the run ends, and `stale_fence` after that. A log takes at most 10,000 entries and 10 MB of text. `limit_reached` says that it is full, and the run goes on.")
		.body(of::<AppendLog>)
		.ok(of::<LogPosition>)
		.errors(&[E::LimitReached, E::InvalidState]),
	op("listRunLog", Get, "/v1/workspaces/{workspace_id}/runs/{run_id}/log", RUNS, A::Viewer, R::Safe, "Read a run's log")
		.query(of::<LogQuery>)
		.ok(of::<LogSlice>),
	op("streamRunLog", Get, "/v1/workspaces/{workspace_id}/runs/{run_id}/log/stream", RUNS, A::Viewer, R::Safe, "Follow a run's log")
		.notes("The SSE `id` is the entry number. Its `event` is `log`. Reconnect with `Last-Event-ID`. The stream ends when the run does. `listRunLog` has the entries that come after that.")
		.stream(of::<LogEntry>),
	op(
		"sendGuidance",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/guidance",
		RUNS,
		A::Messenger,
		R::Key,
		"Send a message about work that is under way",
	)
	.acting_run()
	.notes("Only the worker may send to `requester`. An agent that sends because it holds another work item names that run in `Acting-Run`. The originator, the department leader or an admin may set `restart` for `worker` to end an active run or a pause until a time. Only for that pause, the agent holding the parent may also set `restart`. Other waits continue. At `max_messages` Guild refuses the message and leaves the work as it is.")
	.body(of::<SendGuidance>)
	.created(of::<SentGuidance>)
	.errors(&[E::InvalidState, E::LimitReached]),
	op(
		"takeGuidance",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/guidance/{guidance_id}/take",
		RUNS,
		A::Receiver,
		R::Natural,
		"Confirm that the agent has the guidance",
	)
	.acting_run()
	.notes("Call it after the agent received the text. Until then, later briefings repeat it. The worker names its run in `Acting-Run`. The agent in `recipient` needs no run and no fence.")
	.ok(of::<Guidance>),
	op(
		"listGuidance",
		Get,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/guidance",
		RUNS,
		A::Viewer,
		R::Safe,
		"List guidance, oldest first",
	)
	.query(of::<GuidanceQuery>)
	.ok(of::<Page<Guidance>>),
	op("listAsks", Get, "/v1/workspaces/{workspace_id}/asks", ASKS, A::Viewer, R::Safe, "List asks")
		.query(of::<AskQuery>)
		.ok(of::<Page<Ask>>),
	op("getAsk", Get, "/v1/workspaces/{workspace_id}/asks/{ask_id}", ASKS, A::Viewer, R::Safe, "Read an ask").ok(of::<Ask>),
	op(
		"createAsk",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/asks",
		ASKS,
		A::Member,
		R::Key,
		"Ask an agent or person a question",
	)
	.notes("An agent may ask only about a work item it holds. It then pauses on the ask, or keeps working. At most 20 questions from agents can be open on one work item. There, at `max_asks` and at a period limit, the ask is refused and the run goes on. An agent that is paused or switched off is asked nothing. The answer is then `invalid_state` with `paused` in `conflict.status`.")
	.acting_run()
	.body(of::<CreateAsk>)
	.created(of::<Ask>)
	.errors(&[E::InvalidState, E::LimitReached]),
	op(
		"askCoordinator",
		Post,
		"/v1/workspaces/{workspace_id}/coordinator/asks",
		ASKS,
		A::Member,
		R::Key,
		"Ask the coordinator about the workspace",
	)
	.notes("For questions such as how things are. The ask belongs to no work item, and `answerAsk` answers it. An agent needs `workspace_read`, because the answer can tell about all work. The coordinator itself cannot ask. Each caller can have one such question open, and a workspace 20.")
	.body(of::<AskCoordinator>)
	.created(of::<Ask>)
	.errors(&[E::InvalidState, E::LimitReached]),
	op("answerAsk", Post, "/v1/workspaces/{workspace_id}/asks/{ask_id}/answer", ASKS, A::Addressee, R::Key, "Answer an ask")
		.body(of::<AnswerAsk>)
		.ok(of::<Ask>)
		.may_match()
		.notes("An ask put to a person needs that person signed in, or a token for this one answer, which they confirmed elsewhere. Usage and feedback are stored even if they use up a limit. With `If-Match`, an answer counts only for the ask as the agent read it. An ask can move away and come back with the same id, so an agent should send the header. With it, an agent that is paused or switched off can still finish an answer that it has begun.")
		.errors(&[E::AlreadyAnswered, E::NotIndependent, E::InvalidState, E::PersonRequired]),
	op("passAsk", Post, "/v1/workspaces/{workspace_id}/asks/{ask_id}/pass", ASKS, A::AskedAgent, R::KeyAndRevision, "Pass an ask on that the agent cannot answer")
		.body(of::<PassAsk>)
		.ok(of::<Ask>)
		.notes("Only for an agent that an open ask is put to. The ask moves to the escalation contact at once, as it does when the time to answer runs out. It is canceled if only whoever asked is left. A result that nobody else may review waits for a decision. Usage is stored even if it uses up a limit.")
		.errors(&[E::AlreadyAnswered]),
	op("cancelAsk", Post, "/v1/workspaces/{workspace_id}/asks/{ask_id}/cancel", ASKS, A::Planner, R::Key, "Withdraw a question")
		.acting_run()
		.notes("An agent that asked may also call this while it holds the work item. Whoever asked the coordinator may withdraw that question. Only a `question` can be withdrawn.")
		.ok(of::<Ask>)
		.errors(&[E::InvalidState]),
	op(
		"listComments",
		Get,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/comments",
		TALK,
		A::Viewer,
		R::Safe,
		"List comments",
	)
	.query(of::<CommentQuery>)
	.ok(of::<Page<Comment>>),
	op(
		"createComment",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/comments",
		TALK,
		A::Member,
		R::Key,
		"Add a comment",
	)
	.acting_run()
	.notes("An agent may comment on work that it holds or that has an open ask for it. It may also comment on open work that has it in `participants`. As a participant it needs no `Acting-Run`, may write 60 comments in an hour on one work item, and all participants together 200. The refusal says when there is room again.")
	.body(of::<CreateComment>)
	.created(of::<Comment>)
	.errors(&[E::LimitReached]),
	op(
		"getComment",
		Get,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/comments/{comment_id}",
		TALK,
		A::Viewer,
		R::Safe,
		"Read a comment",
	)
	.notes("For whoever has only its id, from an inbox entry or an event. Whoever may read the work item may read it.")
	.ok(of::<Comment>),
	op(
		"listArtifacts",
		Get,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/artifacts",
		TALK,
		A::Viewer,
		R::Safe,
		"List artifacts",
	)
	.query(of::<PageQuery>)
	.ok(of::<Page<Artifact>>),
	op(
		"createArtifact",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/artifacts",
		TALK,
		A::Member,
		R::Key,
		"Add an artifact reference",
	)
	.acting_run()
	.notes("An agent must hold the work item.")
	.body(of::<NewArtifact>)
	.created(of::<Artifact>)
	.errors(&[E::LimitReached, E::InvalidState]),
	op("listTriggers", Get, "/v1/workspaces/{workspace_id}/triggers", TRIGGERS, A::Viewer, R::Safe, "List triggers")
		.query(of::<PageQuery>)
		.ok(of::<Page<Trigger>>),
	op("createTrigger", Post, "/v1/workspaces/{workspace_id}/triggers", TRIGGERS, A::Member, R::Key, "Create a schedule, a webhook or a source of issues at GitHub")
		.notes("The caller becomes the originator of every work item it creates.")
		.person()
		.body(of::<CreateTrigger>)
		.created(of::<CreatedTrigger>)
		.errors(&[E::LimitReached, E::InvalidState, E::NotIndependent]),
	op("getTrigger", Get, "/v1/workspaces/{workspace_id}/triggers/{trigger_id}", TRIGGERS, A::Viewer, R::Safe, "Read a trigger")
		.ok(of::<Trigger>),
	op(
		"updateTrigger",
		Patch,
		"/v1/workspaces/{workspace_id}/triggers/{trigger_id}",
		TRIGGERS,
		A::Member,
		R::KeyAndRevision,
		"Change, enable or disable a trigger",
	)	.person()

	.notes("Only the originator or an admin may call this. Whoever switched it off has to switch it on again: the originator, or an admin. The other one gets `forbidden`. If both did it, both have to, and until then the answer is `200` with `enabled` still false.")
	.body(of::<UpdateTrigger>)
	.ok(of::<Trigger>)
	.errors(&[E::InvalidState, E::NotIndependent]),
	op(
		"deleteTrigger",
		Delete,
		"/v1/workspaces/{workspace_id}/triggers/{trigger_id}",
		TRIGGERS,
		A::Member,
		R::Natural,
		"Delete a trigger",
	)
	.while_stopped()
	.person()
	.notes("Only the originator or an admin may call this. It cannot be undone. The work items that it created stay. The answer is also `204` if there is no such trigger, so you can send it again."),
	op(
		"rotateTriggerSecret",
		Post,
		"/v1/workspaces/{workspace_id}/triggers/{trigger_id}/rotate-secret",
		TRIGGERS,
		A::Member,
		R::Key,
		"Replace a webhook's signing secret",
	)	.person()

	.notes("Only the originator or an admin may call this.")
	.body(of::<RotateSecret>)
	.ok(of::<IssuedSecret>)
	.errors(&[E::LimitReached, E::InvalidState]),
	op("receiveHook", Post, "/v1/hooks/{trigger_id}", TRIGGERS, A::Signed, R::Natural, "Fire a webhook trigger")
		.notes("Signed as described in the signing document. A repeated `webhook-id` returns the first firing. For a trigger with the source `github`, GitHub sends its own body, headers and signature, and the same body again returns the first firing.")
		.body(of::<HookPayload>)
		.ok(of::<Firing>)
		.errors(&[E::NotFound, E::LimitReached]),
	op("listEvents", Get, "/v1/workspaces/{workspace_id}/events", EVENTS, A::Viewer, R::Safe, "Read events in order")
		.notes("For recovery and history. Live consumers use a stream or push. A history for people reads `order=newest` and continues with `before`. All filters combine.")
		.query(of::<EventQuery>)
		.ok(of::<EventSlice>)
		.errors(&[E::EventsGone]),
	op("streamEvents", Get, "/v1/workspaces/{workspace_id}/events/stream", EVENTS, A::Viewer, R::Safe, "Follow one workspace")
		.notes("For user interfaces. The SSE `id` is the event's `sequence`. Reconnect with `Last-Event-ID`, or start with `after`. All filters combine.")
		.query(of::<StreamQuery>)
		.stream(of::<crate::event::Event>)
		.errors(&[E::EventsGone]),
	op("streamRuntimeEvents", Get, "/v1/runtimes/{runtime_id}/events/stream", EVENTS, A::Runtime, R::Safe, "Follow every connected workspace")
		.notes("For runtimes with `stream` delivery. Starts after each workspace's acknowledged position. A new stream closes the previous one. The `Stream-Id` response header names it.")
		.stream(of::<crate::event::Event>)
		.errors(&[E::InvalidState]),
	op("acknowledgeEvents", Post, "/v1/runtimes/{runtime_id}/events/acknowledge", EVENTS, A::Runtime, R::Natural, "Record what a stream has processed")
		.while_stopped()
		.body(of::<Acknowledge>)
		.ok(of::<Connection>)
		.errors(&[E::InvalidState]),
	op("confirmStream", Post, "/v1/runtimes/{runtime_id}/events/confirm", EVENTS, A::Runtime, R::Natural, "Say that a stream still arrives")
		.notes("Optional. After the first one, Guild closes the stream when none has come for 3 minutes. Send one right after opening the stream and then once a minute.")
		.while_stopped()
		.body(of::<ConfirmStream>)
		.errors(&[E::InvalidState]),
	op("receiveIdentityEvent", Post, "/v1/identity/events", OPERATIONS_TAG, A::Signed, R::Natural, "Forget what NyxID says has changed")
		.notes("Only NyxID can sign it. The answer comes after the clear is stored, so NyxID can repeat a call that got no answer.")
		.body(of::<IdentityEvent>),
	op("clearIdentity", Post, "/v1/admin/identity-clears", OPERATIONS_TAG, A::Operator, R::Key, "Forget cached sign-in data by hand")
		.person()
		.notes("Clears one user, one organization or everything on every replica, and writes an audit record.")
		.body(of::<ClearIdentity>),
	op("listOperatorAudit", Get, "/v1/admin/audit", OPERATIONS_TAG, A::Operator, R::Safe, "List what platform administrators did, newest first")
		.query(of::<PageQuery>)
		.ok(of::<Page<AuditRecord>>),
	op("findPersonRecords", Post, "/v1/admin/people/workspaces", OPERATIONS_TAG, A::Operator, R::Natural, "List the workspaces that hold a record of a person")
		.person()
		.notes("Finds the person also where they were removed long ago. A workspace leaves the list when its erasure begins, so an empty list and no erasure that is `running` mean that nothing is left that says who they were. `needs` says what each erasure needs. It only reads. Each call is counted in the audit records of platform administrators. Right after an update of Guild it can answer `unavailable`, because it never gives a list that may lack a workspace.")
		.body(of::<FindPersonRecords>)
		.ok(of::<Page<PersonRecord>>)
		.errors(&[E::Unavailable]),
	op("createErasure", Post, "/v1/admin/erasures", OPERATIONS_TAG, A::Operator, R::Key, "Erase a person from a workspace")
		.person()
		.notes("The person must have left the workspace or been removed first. There are two exceptions, and `findPersonRecords` says which workspace needs one. If the person is the only owner and others are active, name one of them in `new_owner`. If nobody else is active, only the whole workspace can be erased, with `erase_workspace`. A person who was erased before gets the same erasure again. It works on after the answer, so read it until `state` is `done`.")
		.body(of::<CreateErasure>)
		.created(of::<Erasure>)
		.errors(&[E::InvalidState]),
	op("listErasures", Get, "/v1/admin/erasures", OPERATIONS_TAG, A::Operator, R::Safe, "List erasures, newest first")
		.query(of::<PageQuery>)
		.ok(of::<Page<Erasure>>),
	op("getErasure", Get, "/v1/admin/erasures/{erasure_id}", OPERATIONS_TAG, A::Operator, R::Safe, "Read an erasure")
		.ok(of::<Erasure>),
	op(
		"stopWorkspace",
		Put,
		"/v1/admin/workspaces/{workspace_id}/stop",
		OPERATIONS_TAG,
		A::Operator,
		R::Natural,
		"Stop all work in a workspace",
	)
	.person()
	.notes("For abuse, or cost that nobody else can end. From the answer on, no work, question or schedule starts there, and nobody can change anything but to take a right away. A run ends with its next heartbeat, or else with its lease, and its work waits in the queue unless `on_failure` is `end`. In that case the work fails and a later result is refused. Everyone can still read. **Every member of the workspace reads `reason`, so name no person in it.** They learn that a platform administrator stopped it, and not who. The same `reason` again changes nothing, and another one replaces it. `findPersonRecords` finds the workspaces of a person.")
	.body(of::<StopWorkspace>)
	.ok(of::<StoppedWorkspace>),
	op(
		"resumeWorkspace",
		Delete,
		"/v1/admin/workspaces/{workspace_id}/stop",
		OPERATIONS_TAG,
		A::Operator,
		R::Natural,
		"End the stop of a workspace",
	)
	.person()
	.notes("Queued work is on offer again, and whoever has a question to answer hears of it now. The time of the stop does not count against anyone who has to answer or to take work. It changes nothing in a workspace that is not stopped."),
	op("listStoppedWorkspaces", Get, "/v1/admin/stopped-workspaces", OPERATIONS_TAG, A::Operator, R::Safe, "List the workspaces that are stopped")
		.query(of::<PageQuery>)
		.ok(of::<Page<StoppedWorkspace>>),
	op("getHealth", Get, "/healthz", OPERATIONS_TAG, A::Public, R::Safe, "Report that the process serves requests"),
	op("getReadiness", Get, "/readyz", OPERATIONS_TAG, A::Public, R::Safe, "Report that the service can do work")
		.notes("Answers 503 while draining or when the database does not answer. Otherwise it also says which version of the contract this Guild serves, to everyone and without a sign-in.")
		.ok(of::<Readiness>),
	op(
		"listBuiltInContracts",
		Get,
		"/v1/built-in-contracts",
		CONTRACTS,
		A::Subject,
		R::Safe,
		"List built-in contracts",
	)
	.ok(of::<Page<BuiltInContract>>),
	op(
		"listContracts",
		Get,
		"/v1/workspaces/{workspace_id}/contracts",
		CONTRACTS,
		A::Viewer,
		R::Safe,
		"List contracts",
	)
	.query(of::<ContractQuery>)
	.ok(of::<Page<Contract>>),
	op(
		"createContract",
		Post,
		"/v1/workspaces/{workspace_id}/contracts",
		CONTRACTS,
		A::Worker,
		R::Key,
		"Create a contract",
	)
	.notes("Choose a built-in contract or send the outline and source together. Requires permission to create work.")
	.body(of::<CreateContract>)
	.created(of::<Contract>),
	op(
		"getContract",
		Get,
		"/v1/workspaces/{workspace_id}/contracts/{contract_id}",
		CONTRACTS,
		A::Viewer,
		R::Safe,
		"Read a contract",
	)
	.ok(of::<Contract>),
	op(
		"listContractVersions",
		Get,
		"/v1/workspaces/{workspace_id}/contracts/{contract_id}/versions",
		CONTRACTS,
		A::Viewer,
		R::Safe,
		"List versions of a contract",
	)
	.query(of::<PageQuery>)
	.ok(of::<Page<ContractVersion>>),
	op(
		"publishContractVersion",
		Post,
		"/v1/workspaces/{workspace_id}/contracts/{contract_id}/versions",
		CONTRACTS,
		A::Worker,
		R::Key,
		"Publish a version of a contract",
	)
	.notes("Choose a built-in contract or send the outline and source together. Requires permission to create work.")
	.body(of::<PublishContractVersion>)
	.created(of::<ContractVersion>),
	op(
		"getContractVersion",
		Get,
		"/v1/workspaces/{workspace_id}/contracts/{contract_id}/versions/{number}",
		CONTRACTS,
		A::Viewer,
		R::Safe,
		"Read a version of a contract with its source",
	)
	.ok(of::<ContractVersion>),
	op(
		"approveContract",
		Put,
		"/v1/workspaces/{workspace_id}/contracts/{contract_id}/versions/{number}/approval",
		CONTRACTS,
		A::Admin,
		R::Natural,
		"Approve a version and assign its roles and checks",
	)
	.person()
	.notes("Approve the exact `hash`. Errors point to `/roles/<name>` for an assignment and `/checks/<name>` for a command.")
	.body(of::<ApproveContract>)
	.ok(of::<ContractVersion>)
	.errors(&[E::NotIndependent]),
	op(
		"revokeContractApproval",
		Delete,
		"/v1/workspaces/{workspace_id}/contracts/{contract_id}/versions/{number}/approval",
		CONTRACTS,
		A::Admin,
		R::Natural,
		"Revoke approval of a contract version",
	)
	.person(),
	op(
		"startContract",
		Post,
		"/v1/workspaces/{workspace_id}/contracts/{contract_id}/runs",
		CONTRACTS,
		A::Member,
		R::Key,
		"Start a contract as a work item",
	)
	.notes("Requires permission to create work. The run is a root, so `originator_subject` and `follows_id` have the rules of `createWorkItem` and `Acting-Run` is refused. Input errors point to `/needs/<name>`.")
	.body(of::<StartContract>)
	.created(of::<WorkItem>)
	.errors(&[E::LimitReached, E::NotIndependent]),
	op(
		"getContractRun",
		Get,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/contract",
		CONTRACTS,
		A::Viewer,
		R::Safe,
		"Read the contract run of a work item",
	)
	.notes("Requires access to the work item.")
	.ok(of::<ContractRun>),
	op(
		"getContractGraph",
		Get,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/contract/graph",
		CONTRACTS,
		A::Viewer,
		R::Safe,
		"Read the steps of a run and how they connect",
	)
	.notes("Requires access to the work item.")
	.ok(of::<ContractGraph>).errors(&[E::InvalidState]),
	op(
		"listContractHistory",
		Get,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/contract/history",
		CONTRACTS,
		A::Viewer,
		R::Safe,
		"Read the history of a contract run",
	)
	.notes("Requires access to the work item. Entries whose text was erased have no `body`.")
	.query(of::<PageQuery>)
	.ok(of::<Page<ChainEntry>>),
	op(
		"verifyContractRun",
		Get,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/contract/verification",
		CONTRACTS,
		A::Viewer,
		R::Safe,
		"Check the chain of entries in a contract run",
	)
	.notes("Requires access to the work item.")
	.ok(of::<Verification>),
	op(
		"moveContractRun",
		Post,
		"/v1/workspaces/{workspace_id}/work-items/{work_item_id}/contract/move",
		CONTRACTS,
		A::Admin,
		R::Key,
		"Move a run to another version of the contract",
	)
	.person()
	.body(of::<MoveContractRun>)
	.ok(of::<ContractRun>)
	.errors(&[E::NotIndependent]),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventOrder {
	#[default]
	Oldest,
	Newest,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EventQuery {
	/// Return events after this position. Defaults to the oldest event that is kept.
	pub after: Option<Sequence>,
	/// With `order=newest`. Return events before this position. Defaults to the newest event.
	pub before: Option<Sequence>,
	/// Defaults to `oldest`.
	pub order: Option<EventOrder>,
	/// Only events about this work item.
	pub work_item_id: Option<crate::ids::WorkItemId>,
	/// Only events about work in the tree of this root.
	pub root_id: Option<crate::ids::WorkItemId>,
	/// Only events that this agent caused, or about work, a run, an ask or a message of this agent, and
	/// comments that name it. An offer to a department's members is about none of them.
	pub agent_id: Option<crate::ids::AgentId>,
	/// Only events of this type.
	#[serde(rename = "type")]
	#[schemars(extend("enum" = crate::event::EVENT_TYPES.iter().map(|t| t.name).collect::<Vec<_>>()))]
	pub kind: Option<String>,
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
}

/// Which events a stream brings.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct StreamQuery {
	/// Start after this position. Defaults to now.
	pub after: Option<Sequence>,
	/// Only events about this work item.
	pub work_item_id: Option<crate::ids::WorkItemId>,
	/// Only events about work in the tree of this root.
	pub root_id: Option<crate::ids::WorkItemId>,
	/// Only events that this agent caused, or about work, a run, an ask or a message of this agent, and
	/// comments that name it. An offer to a department's members is about none of them.
	pub agent_id: Option<crate::ids::AgentId>,
	/// Only events of this type.
	#[serde(rename = "type")]
	#[schemars(extend("enum" = crate::event::EVENT_TYPES.iter().map(|t| t.name).collect::<Vec<_>>()))]
	pub kind: Option<String>,
}
