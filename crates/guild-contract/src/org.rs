use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{ask::StopReason, common::*, ids::*};

/// The organization or person that a workspace belongs to, by NyxID subject id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "id", rename_all = "snake_case")]
#[schemars(extend("x-complete" = true))]
pub enum Owner {
	Organization(#[schemars(length(min = 1, max = 128))] String),
	Person(#[schemars(length(min = 1, max = 128))] String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(extend("x-complete" = true))]
pub enum Role {
	/// Reads what the workspace shows to all its members. Today that is everything.
	Viewer,
	/// Creates and works on items, comments, answers asks and registers their own agents.
	Member,
	/// Manages departments, projects, runtimes, triggers, limits, and members below `admin`.
	Admin,
	/// An admin who can also change admins and owners, and archive the workspace.
	Owner,
}

/// What NyxID says about a person in an organization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrganizationRole {
	Viewer,
	Member,
	Admin,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// How people of the organization get into its workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrganizationAccess {
	/// Only whom an admin adds with `putMember`.
	InviteOnly,
	/// Everyone in the organization. A viewer there enters as `viewer`, and anyone else as `member`.
	Members,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// Who gets a question first that an agent asks a person about its work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuestionsToPeople {
	/// That person.
	#[default]
	Direct,
	/// Whoever leads the agent there, which answers it or passes it on to that person.
	ThroughLead,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

impl QuestionsToPeople {
	fn is_direct(&self) -> bool {
		*self == Self::Direct
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
	Active,
	/// Read-only. No new work starts.
	Archived,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Workspace {
	pub id: WorkspaceId,
	pub revision: Revision,
	pub owner: Owner,
	/// The lasting id that a product gave it. Unique among the workspaces of the owner, archived ones too. It never
	/// changes, and it goes if the workspace gets another owner.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub external_id: Option<String>,
	pub name: String,
	/// Starts every work item key, for example `OPS` in `OPS-42`. Never changes.
	pub key_prefix: String,
	pub state: Lifecycle,
	/// The person who decides when a limit stops work and nobody closer can.
	pub escalation_contact: MemberId,
	/// The agent that says who does work without an assignee, and that may read all work here.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub coordinator: Option<AgentId>,
	/// The unit that `spend_micros` counts in millionths, for example `credit`. Never changes.
	pub spend_unit: String,
	pub limits: WorkspaceLimits,
	/// Always there for a workspace of an organization, and only there.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub organization_access: Option<OrganizationAccess>,
	/// Absent means `direct`.
	#[serde(default, skip_serializing_if = "QuestionsToPeople::is_direct")]
	pub questions_to_people: QuestionsToPeople,
	/// Present while a platform administrator has stopped the workspace. No work starts then, whatever `state` is.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub stopped: Option<Stopped>,
	#[serde(default, skip_serializing_if = "Extensions::is_empty")]
	pub extensions: Extensions,
	pub created_at: Timestamp,
	pub updated_at: Timestamp,
}

/// Since when a workspace is stopped, and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Stopped {
	pub at: Timestamp,
	/// In the words of the platform administrator. Every member reads it.
	pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StopWorkspace {
	/// Every member of the workspace reads this, so name no person in it.
	#[schemars(length(min = 1, max = 500))]
	pub reason: String,
}

/// For platform administrators, who do not learn the name of a workspace here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StoppedWorkspace {
	pub workspace_id: WorkspaceId,
	pub stopped: Stopped,
}

/// The caller becomes the first owner and the escalation contact.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateWorkspace {
	pub owner: Owner,
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	pub name: String,
	#[schemars(regex(pattern = r"^[A-Z][A-Z0-9]{1,9}$"))]
	pub key_prefix: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(regex(pattern = r"^[a-z][a-z0-9_.-]{0,31}$"), extend("default" = "credit"))]
	pub spend_unit: Option<String>,
	#[serde(default)]
	pub limits: WorkspaceLimits,
	/// Only for an organization. The default is `members`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub organization_access: Option<OrganizationAccess>,
	/// The default is `direct`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub questions_to_people: Option<QuestionsToPeople>,
	/// Your own lasting id for it. `getMyWorkspaces` shows it, and a second one with the same id is refused.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 200))]
	pub external_id: Option<String>,
	#[serde(default)]
	pub extensions: Extensions,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PeriodUseQuery {
	/// Also the limits of this department.
	pub department_id: Option<DepartmentId>,
}

/// How much of each limit on a period is used now. A claim looks at the same numbers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PeriodUse {
	/// The limits of the workspace, those of the deployment for a day, and those of the department if one was
	/// named. A limit that is not set is not here.
	pub limits: Vec<PeriodLimit>,
	/// At least one of them is used up, so no new run starts under them. A person can let one work item go on
	/// all the same.
	pub used_up: bool,
	/// When the last of those that are used up has room again, which ends the wait. Absent if none is used up, or
	/// if waiting never makes room.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub resets_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PeriodLimit {
	/// `runs_per_period`, `spend_per_period`, `runs_per_day` or `spend_per_day`.
	pub reason: StopReason,
	/// Present for a limit of the department.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub department_id: Option<DepartmentId>,
	/// The length of its rolling window.
	pub period_seconds: u32,
	/// Runs, or spend in millionths of the workspace's `spend_unit`.
	pub limit: u64,
	/// What counts now, in the same unit. Absent for spend unless the caller is an owner or admin of the
	/// workspace.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub used: Option<u64>,
	pub used_up: bool,
	/// When the oldest part of what is used stops counting. Absent if nothing is used.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub next_room_at: Option<Timestamp>,
	/// When less than the limit is used again. Absent if it is not used up, or if waiting never makes room.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub resets_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(transform = only_null("coordinator"))]
pub struct UpdateWorkspace {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub escalation_contact: Option<MemberId>,
	/// Null for no coordinator. An agent needs `coordinator_reads_all` in the same request.
	#[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
	pub coordinator: Option<Option<AgentId>>,
	/// Must be true to appoint a coordinator. It says that whoever appoints knows that the agent, and with it the
	/// product that runs it, can then read all work of the workspace.
	#[serde(skip_serializing_if = "std::ops::Not::not")]
	pub coordinator_reads_all: bool,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub limits: Option<UpdateWorkspaceLimits>,
	/// Only for a workspace of an organization. Nobody who is in the workspace leaves because of it.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub organization_access: Option<OrganizationAccess>,
	/// It counts for questions that are asked from then on.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub questions_to_people: Option<QuestionsToPeople>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub state: Option<Lifecycle>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub extensions: Option<UpdateExtensions>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Member {
	pub id: MemberId,
	pub revision: Revision,
	/// The person's NyxID subject id.
	pub subject: String,
	/// Only for people to read. NyxID says it, unless an admin chose one. The subject id if there is none yet.
	pub display_name: String,
	/// The role that they were given here. `effective_role` says which one counts.
	pub role: Role,
	/// The role that counts now, which `getMe` and `getMyWorkspaces` show to the person. It is lower than `role`
	/// while the person's role in the organization allows no more, and missing while they have no access.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub effective_role: Option<Role>,
	/// False once the person left or was removed. The member stays readable in history.
	pub active: bool,
	pub created_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PutMember {
	/// A name other than the present one stays from now on. The subject id gives the name back to NyxID.
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	pub display_name: String,
	pub role: Role,
	/// Who the workspace belongs to from now on, if it belongs to this person and `role` takes `owner` from them.
	/// The NyxID subject id or the member id of another active owner. With only one other, you need not name them.
	/// Leave it out if the workspace stays where it is.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 128))]
	pub new_owner: Option<String>,
}

impl PutMember {
	pub fn new(display_name: impl Into<String>, role: Role) -> Self {
		Self { display_name: display_name.into(), role, new_owner: None }
	}
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RemoveMember {
	/// Who the workspace belongs to from now on, if it belongs to the person who goes. The NyxID subject id or the
	/// member id of another active owner. With only one other, you need not name them. Leave it out if the
	/// workspace stays where it is.
	#[schemars(length(min = 1, max = 128))]
	pub new_owner: Option<String>,
}

/// An open invitation link. It works once.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Invitation {
	pub id: InvitationId,
	/// What the person who accepts becomes.
	pub role: Role,
	pub created_by: MemberId,
	pub created_at: Timestamp,
	/// 7 days after it was made.
	pub expires_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateInvitation {
	/// Never `owner`. Only an owner can offer `admin`.
	pub role: Role,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NewInvitation {
	pub invitation: Invitation,
	/// At most 100 characters that are safe in an address. Whoever has it can accept. Guild keeps only its hash, so it is
	/// shown only here.
	pub token: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InvitationToken {
	#[schemars(length(min = 1, max = 100))]
	pub token: String,
}

/// What a person sees before they accept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InvitationPreview {
	pub workspace_name: String,
	pub role: Role,
	pub expires_at: Timestamp,
	/// The caller's role, if they are in the workspace already. Then they cannot accept.
	pub current_role: Option<Role>,
}

/// How work assigned to a department finds a worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Routing {
	/// The leader answers a `routing` ask that names the worker.
	Leader,
	/// Any agent or person in the department may claim it. The first claim wins.
	Open,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// Something that a department needs somebody for, such as "Tester". Work can go to whoever has it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DepartmentRole {
	/// One line with at least one character that people can see. No two roles of a department have the same name, and
	/// names that differ only in upper and lower case are the same.
	#[schemars(length(min = 1, max = 100))]
	pub name: String,
	/// What somebody with this role does.
	#[serde(default)]
	#[schemars(length(max = 2000))]
	pub description: String,
	/// Each is a member of the department. Empty while nobody has the role.
	#[serde(default)]
	#[schemars(length(max = 200))]
	pub members: Vec<Party>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Department {
	pub id: DepartmentId,
	pub revision: Revision,
	/// The lasting id that a product gave it. Unique in the workspace, among archived ones too. It never changes.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub external_id: Option<String>,
	pub name: String,
	pub description: String,
	/// Guidance given to every worker in the department.
	pub instructions: String,
	/// Missing only in an old department that a person led. It goes on without a leader until someone names one.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub leader: Option<Leader>,
	pub members: Vec<Party>,
	/// Absent if it has none.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub roles: Vec<DepartmentRole>,
	pub routing: Routing,
	/// Runs the department may have active at once.
	pub max_concurrent_runs: u32,
	pub limits: Limits,
	pub state: Lifecycle,
	#[serde(default, skip_serializing_if = "Extensions::is_empty")]
	pub extensions: Extensions,
	pub created_at: Timestamp,
	pub updated_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateDepartment {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	pub name: String,
	#[serde(default)]
	#[schemars(length(max = 2000))]
	pub description: String,
	#[serde(default)]
	#[schemars(length(max = 20000))]
	pub instructions: String,
	/// People can be members.
	pub leader: Leader,
	/// The leader is always a member and need not be listed.
	#[serde(default)]
	#[schemars(length(max = 200))]
	pub members: Vec<Party>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(length(max = 20))]
	pub roles: Vec<DepartmentRole>,
	pub routing: Routing,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 1, max = 1000), extend("default" = 10))]
	pub max_concurrent_runs: Option<u32>,
	#[serde(default)]
	pub limits: Limits,
	/// Your own lasting id for it. `listDepartments` finds it by this, and a second one with the same id is refused.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 200))]
	pub external_id: Option<String>,
	#[serde(default)]
	pub extensions: Extensions,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(transform = only_null(""))]
pub struct UpdateDepartment {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	#[schemars(length(max = 2000))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub description: Option<String>,
	#[schemars(length(max = 20000))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub instructions: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub leader: Option<Leader>,
	/// Replaces the member list. Whoever is not in it any more loses their roles.
	#[schemars(length(max = 200))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub members: Option<Vec<Party>>,
	/// Replaces the list of roles.
	#[schemars(length(max = 20))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub roles: Option<Vec<DepartmentRole>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub routing: Option<Routing>,
	#[schemars(range(min = 1, max = 1000))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub max_concurrent_runs: Option<u32>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub limits: Option<UpdateLimits>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub state: Option<Lifecycle>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub extensions: Option<UpdateExtensions>,
}

/// Groups work items across departments and gives their workers shared resources.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Project {
	pub id: ProjectId,
	pub revision: Revision,
	pub name: String,
	pub description: String,
	pub lead: Option<Party>,
	pub resources: Vec<ResourceRef>,
	pub state: Lifecycle,
	/// Absent if an older version of Guild created it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub created_by: Option<Actor>,
	#[serde(default, skip_serializing_if = "Extensions::is_empty")]
	pub extensions: Extensions,
	pub created_at: Timestamp,
	pub updated_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateProject {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	pub name: String,
	#[serde(default)]
	#[schemars(length(max = 20000))]
	pub description: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub lead: Option<Party>,
	#[serde(default)]
	#[schemars(length(max = 50))]
	pub resources: Vec<ResourceRef>,
	#[serde(default)]
	pub extensions: Extensions,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(transform = only_null("lead"))]
pub struct UpdateProject {
	/// One line with at least one character that people can see.
	#[schemars(length(min = 1, max = 100))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	#[schemars(length(max = 20000))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub description: Option<String>,
	/// Null clears it.
	#[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
	pub lead: Option<Option<Party>>,
	#[schemars(length(max = 50))]
	#[serde(skip_serializing_if = "Option::is_none")]
	pub resources: Option<Vec<ResourceRef>>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub state: Option<Lifecycle>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub extensions: Option<UpdateExtensions>,
}

/// Where a signed-in person can work.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MyWorkspaces {
	pub subject: String,
	/// What the person calls themselves in NyxID.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	/// The person's organizations in NyxID. Missing if NyxID does not tell this client.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub organizations: Option<Vec<MyOrganization>>,
	/// Those that the person is in, and those of their organizations that they can enter.
	pub workspaces: Vec<WorkspacePlace>,
	/// True if there can be more. Guild looks at 1,000 workspaces of the organizations at most.
	#[serde(default)]
	pub partial: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MyOrganization {
	pub id: String,
	/// Missing if NyxID does not tell it to this client.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	/// An `admin` can create a workspace for it.
	pub role: OrganizationRole,
}

/// One workspace, as one person sees it before they enter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspacePlace {
	pub id: WorkspaceId,
	pub name: String,
	pub owner: Owner,
	pub state: Lifecycle,
	/// The role that they have there now, or get when they enter.
	pub role: Role,
	/// False if they were never there. Any request to the workspace enters it.
	pub entered: bool,
	/// See `external_id` of a workspace.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub external_id: Option<String>,
}

/// Asks for a person who is not the caller. Guild believes no role in it and checks each organization.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindWorkspaces {
	/// The person's NyxID subject id.
	#[schemars(length(min = 1, max = 128))]
	pub subject: String,
	#[serde(default)]
	#[schemars(length(max = 100), inner(length(min = 1, max = 128)))]
	pub organization_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FoundWorkspaces {
	/// Those that the person can work in now, or enter.
	pub workspaces: Vec<WorkspacePlace>,
	/// The named organizations for which the person can create a workspace when they sign in to Guild.
	pub can_create_for: Vec<String>,
	/// True if there can be more. Guild looks at 1,000 workspaces of the organizations at most.
	#[serde(default)]
	pub partial: bool,
}
