use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{common::*, ids::*, operation::EventOrder};

/// The limit that stopped work or refused a request. Guild puts work that it stopped to a person.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
	Depth,
	Children,
	Descendants,
	Handoffs,
	Revisions,
	Attempts,
	Returns,
	Unclaimed,
	RunsPerPeriod,
	SpendPerPeriod,
	SpendPerRoot,
	/// Agents sent as many messages under one root as they may. It stops messages and no work.
	Messages,
	/// Agents asked as many questions under one root as they may. It refuses the next one and stops no work.
	Asks,
	/// As many questions are open as may be. These are 20 from agents about one work item, one of each caller to
	/// the coordinator, and 20 to the coordinator in a workspace. It refuses the next one until one is answered or
	/// withdrawn, and stops no work.
	OpenAsks,
	/// As many root work items follow from one first root as may. It refuses the next one and stops no work.
	FollowUps,
	/// One caller sent too many requests to one workspace. Like every limit on requests, it refuses this
	/// request for a moment and stops no work.
	RequestsPerWorkspace,
	/// One person or service account sent too many requests over all workspaces.
	RequestsPerCaller,
	/// Everyone together sent more requests than the deployment takes.
	RequestsPerDeployment,
	/// One webhook got too many messages.
	RequestsPerTrigger,
	/// One caller has too many open streams.
	OpenStreams,
	/// A person or an organization owns as many active workspaces as the deployment allows. Like the next
	/// one, it refuses a new one until another is archived, and stops no work.
	WorkspacesPerOwner,
	/// A person owns as many active private runtimes as the deployment allows.
	RuntimesPerPerson,
	/// The workspace has as many agents as the deployment allows. Archived ones do not count. Like the next
	/// three, it refuses one more, also an archived one that comes back, and stops no work.
	AgentsPerWorkspace,
	/// The same for people in the workspace. Whoever left does not count.
	MembersPerWorkspace,
	/// The same for departments.
	DepartmentsPerWorkspace,
	/// The same for projects.
	ProjectsPerWorkspace,
	/// The workspace has as many queued work items as it may, which are 5,000 unless the deployment sets another
	/// number. It refuses new work without a parent, also from the backlog, until fewer are queued. It stops no work.
	QueuedWorkItems,
	/// The workspace has 50 open invitation links. It refuses the next one until one is used, revoked or over,
	/// and stops no work.
	InvitationsPerWorkspace,
	/// The workspace has 200 triggers. It refuses the next one until one is deleted, and stops no work.
	TriggersPerWorkspace,
	/// The work item has 10,000 comments. It refuses the next one and stops no work.
	CommentsPerWorkItem,
	/// An agent that only takes part in a conversation wrote 60 comments there within an hour, or all such agents
	/// together wrote 200. It refuses the next one until the hour is over, and stops no work.
	CommentsPerHour,
	/// The work item has 20 participants. It refuses the next one until one is removed.
	ParticipantsPerWorkItem,
	/// The work item has 1,000 artifacts. It refuses more, also those of a result, and stops no work.
	ArtifactsPerWorkItem,
	/// The work item waits for 50 others. It refuses the next blocker until one is removed.
	BlockersPerWorkItem,
	/// The agent has 10 keys of NyxID. It refuses the next one until one is removed.
	KeysPerAgent,
	/// Five secrets of a runtime or webhook still count. It refuses a new one until one has expired.
	SigningSecrets,
	/// The log of the run has 10,000 entries or 10 MB. It refuses more, and the run goes on.
	RunLog,
	/// The workspace started as many runs in 24 hours as the deployment allows any workspace. Nobody in the
	/// workspace can raise it.
	RunsPerDay,
	/// The same for reported spend.
	SpendPerDay,
	BlockerFailed,
	/// The worker declined and nobody else can route the work item.
	Declined,
	/// The assignee left, was archived or lost its runtime, and nobody else can route the work item.
	AssigneeGone,
	/// Everyone who could review the result also worked on it, or left.
	NoReviewer,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
	/// Go on past this stop once. For a period limit, it applies to this work item only. For a failed
	/// blocker, it removes that blocker.
	Continue,
	/// Give it to `assignee` and go on.
	Reassign,
	/// Complete it with the last submitted result.
	Accept,
	Cancel,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AskBody {
	/// A person or agent needs information.
	Question {
		text: String,
		choices: Vec<String>,
		/// If true, the answer must equal one of the choices.
		#[serde(default, skip_serializing_if = "std::ops::Not::not")]
		closed: bool,
	},
	/// Is the submitted result acceptable?
	Review { run_id: RunId, round: u32 },
	/// Which worker should take this?
	Routing {
		#[serde(default, skip_serializing_if = "Option::is_none")]
		declined_reason: Option<String>,
		/// True when the last worker named did not claim in time, or is gone.
		#[serde(default)]
		unclaimed: bool,
	},
	/// Guild stopped. What should happen now? Always put to a person.
	Decision {
		reason: StopReason,
		options: Vec<Choice>,
		/// What the worker wrote, for example when it declined. Untrusted.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		detail: Option<String>,
	},
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// The answer must have the same `kind` as the ask.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Answer {
	Question {
		#[schemars(length(min = 1, max = 20000))]
		text: String,
		/// Optional feedback for the next plan. The exact choice stays in text.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		#[schemars(length(max = 2000))]
		note: Option<String>,
	},
	Review {
		verdict: Verdict,
		/// Required for `request_changes`.
		#[serde(default)]
		#[schemars(length(max = 20000))]
		feedback: String,
	},
	Routing {
		/// A department only for work that is in none yet.
		assignee: Assignee,
		#[serde(default)]
		#[schemars(length(max = 2000))]
		note: String,
	},
	Decision {
		choice: Choice,
		/// Required for `reassign`.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		assignee: Option<Assignee>,
		#[serde(default)]
		#[schemars(length(max = 2000))]
		note: String,
	},
	// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
	Approve,
	RequestChanges,
	// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AskState {
	Open,
	Answered,
	/// The work item closed, or whoever asked withdrew it.
	Canceled,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// Why an ask moved to somebody else. An agent sends one of the first eight with `passAsk`. Guild says the others
/// itself, and refuses them there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PassReason {
	/// There is no credit to run the agent.
	NoCredit,
	/// Someone paused or stopped the agent, or switched it off. Guild says it too when it passes an ask on for that
	/// reason, or because the agent takes no work any more, or because its owner may not work here now.
	AgentStopped,
	/// The agent has no model that it can use.
	NoModel,
	/// A limit of the product that runs the agent is reached.
	LimitReached,
	/// The agent worked on the answer for longer than it may.
	TookTooLong,
	/// Only a person can know or decide this.
	NeedsPerson,
	/// The agent has what it needs and cannot tell which answer is right.
	CannotJudge,
	/// Anything else.
	Other,
	/// Nobody answered until `escalates_at`.
	NoAnswerInTime,
	/// The agent is archived, or the person may not work here any more.
	Gone,
	/// The agent's `access` does not let it answer this.
	NoAccess,
	/// The agent's runtime is not connected, or the connection lacks the scope `work_perform`. Or the agent was
	/// `offline` when a leader or the coordinator had to act.
	Disconnected,
	/// The agent or the person worked on the result, so somebody else has to review it.
	NotIndependent,
	/// The agent is not the coordinator any more, and no other agent could take its place for this.
	NotCoordinator,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

impl PassReason {
	/// Whether an agent can send it. Guild says the others itself.
	pub fn is_of_agent(self) -> bool {
		!matches!(
			self,
			Self::NoAnswerInTime
				| Self::Gone
				| Self::NoAccess
				| Self::Disconnected
				| Self::NotIndependent
				| Self::NotCoordinator
				| Self::Unknown
		)
	}
}

/// Something put to one agent or person that needs one answer. The first valid answer wins.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Ask {
	pub id: AskId,
	pub revision: Revision,
	/// Absent for a question to the coordinator, which is about the workspace as a whole.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub work_item_id: Option<WorkItemId>,
	pub from: Actor,
	/// Who has to answer now.
	pub to: Party,
	/// The person whom the agent asked, if an agent that leads it got the question first. If that one does not answer,
	/// the person gets it. It stays here after that.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub meant_for: Option<MemberId>,
	pub body: AskBody,
	pub state: AskState,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub answer: Option<Answer>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub answered_by: Option<Party>,
	/// When an unanswered ask moves to the person in `meant_for`, or else to the escalation contact. Absent when a
	/// person holds it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub escalates_at: Option<Timestamp>,
	/// Who had it before, or who would have got it and could not. `pass_reason` says why.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub escalated_from: Option<Party>,
	/// Why it moved, or why it could not go to whom it was for. They are in `escalated_from`, or in `to` if nobody else
	/// could answer and the ask was canceled. Absent if it did not move, or if a version before `1.0.0-draft.10` moved
	/// it without an agent.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub pass_reason: Option<PassReason>,
	/// What stopped that agent, in its own words. Treat it as untrusted, like every text of an agent. Absent if it
	/// wrote nothing.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub pass_note: Option<String>,
	/// The service that reports what the answer costs. If it is there, send `spend_micros` as 0 with the answer.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub spend_reporter: Option<String>,
	/// What the caller that asked put there. Guild puts nothing there itself.
	#[serde(default)]
	pub extensions: Extensions,
	pub created_at: Timestamp,
	pub answered_at: Option<Timestamp>,
}

/// Puts a question to an agent or person. The other kinds are created by Guild. With `questions_to_people` set to
/// `through_lead`, an agent's question to a person can go to another agent first, so read `to` in the answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAsk {
	pub to: Party,
	#[schemars(length(min = 1, max = 20000))]
	pub text: String,
	/// Suggested answers. The answer may still be free text.
	#[serde(default)]
	#[schemars(length(max = 10), inner(length(min = 1, max = 200)))]
	pub choices: Vec<String>,
	/// For a question to an agent, which moves to a person after this time. Refused for a question to a person.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(range(min = 60, max = 604_800), extend("default" = 3_600))]
	pub escalate_after_seconds: Option<u32>,
	/// Put an id of your own here, and you find the question again if no answer to this call arrives. During an update
	/// of Guild, a replica of the version before it can still refuse this with `invalid_request`.
	#[serde(default, skip_serializing_if = "Extensions::is_empty")]
	pub extensions: Extensions,
}

/// A question to the coordinator about the workspace as a whole, for example how things are.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AskCoordinator {
	#[schemars(length(min = 1, max = 20000))]
	pub text: String,
	/// As in `createAsk`.
	#[serde(default, skip_serializing_if = "Extensions::is_empty")]
	pub extensions: Extensions,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerAsk {
	pub answer: Answer,
	/// What an agent spent on the answer.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub usage: Option<Usage>,
}

/// Passes an ask on that the agent cannot answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PassAsk {
	pub reason: PassReason,
	/// What stops the agent, for the person who gets the ask. One line with at least one character that people can
	/// see. Everyone who may read the ask can read it there, as `pass_note`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schemars(length(min = 1, max = 500))]
	pub note: Option<String>,
	/// What the agent spent on the attempt.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub usage: Option<Usage>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AskQuery {
	pub state: Option<AskState>,
	pub work_item_id: Option<WorkItemId>,
	/// The agent or member the ask is put to.
	#[schemars(length(max = 64))]
	pub to_id: Option<String>,
	/// True for the questions to the coordinator, which belong to no work item. They are left out otherwise.
	#[serde(skip_serializing_if = "std::ops::Not::not")]
	pub to_coordinator: bool,
	/// By the time at which the asks were created. Defaults to `oldest`. During an update of Guild, a replica of the
	/// version before it can still refuse this with `invalid_request`.
	pub order: Option<EventOrder>,
	#[schemars(range(min = 1, max = 200), extend("default" = 50))]
	pub limit: Option<u32>,
	#[schemars(length(max = 512))]
	pub cursor: Option<String>,
}
