//! What the store holds. Each document wraps a contract type and adds what only the service needs.

use std::{
	collections::{BTreeMap, BTreeSet},
	fmt::Display,
};

use guild_contract::{
	ask::{Ask, AskBody, AskState, StopReason},
	common::*,
	contracts::{Approval, ChainEntry, Contract, ContractRun, ContractVersion, NodeSubject, VersionState},
	erasure::{Erasure, ErasureState},
	event::Event,
	identity::ClearIdentity,
	ids::*,
	inbox::{AuditRecord, InboxEntry, OwnerChange},
	lifecycle::Status,
	org::*,
	runtime::*,
	trigger::*,
	work::*,
};
use guild_rules::positions::{self, Position};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
	auth::Named,
	bills::Bill,
	blockers::Telling,
	costs::Costly,
	keys::{Sealed, data_key},
	meters::MeterDoc,
	outage::Outages,
	queues::QueueDoc,
	store::{Doc, Scalar},
	totals::{Counted, TotalDoc},
	vault::sha256,
};

/// Counts the changes to the search fields of one kind of document. When a field is added, raise the
/// number of that kind, and the service writes the older documents again.
pub const INDEX_VERSION: &str = "v";
pub const WORKSPACES_VERSION: i64 = 2;
pub const MEMBERS_VERSION: i64 = 3;
pub const AGENTS_VERSION: i64 = 1;
pub const DEPARTMENTS_VERSION: i64 = 1;
pub const PROJECTS_VERSION: i64 = 1;
pub const CONTRACTS_VERSION: i64 = 1;
pub const CONTRACT_VERSIONS_VERSION: i64 = 2;
pub const CONTRACT_RUNS_VERSION: i64 = 1;
pub const RUNTIMES_VERSION: i64 = 2;
pub const ITEMS_VERSION: i64 = 7;
pub const ITEMS_WITH_TIMING: i64 = 5;
/// The first version that includes the label marks.
pub const ITEMS_WITH_LABELS: i64 = 4;
/// Before work was found by its labels.
const ITEMS_WITHOUT_LABELS: i64 = 3;
pub const ASKS_VERSION: i64 = 4;
pub const EVENTS_VERSION: i64 = 2;
/// An event that says not yet what it is about.
pub const EVENTS_WITHOUT_FILTERS: i64 = 1;

/// The data keys of the sealed values in a document.
pub const SEALED: &str = "sealed";

/// The group of closed tasks without a credited agent or without a department.
pub const UNATTRIBUTED: &str = "unattributed";

/// Stands for every caller in the field `for` of a runtime.
pub const EVERYONE: &str = "everyone";

pub fn subject_key(subject: &str) -> String {
	format!("subject/{subject}")
}

/// How long a repeated request gets the first answer.
pub const REPLAY_MS: i64 = 7 * 86_400_000;

/// The part of the background work that a workspace belongs to.
fn shard(workspace: &WorkspaceId) -> i64 {
	guild_valkey::shard_of(workspace.as_str()).into()
}

pub fn within(workspace: &WorkspaceId, rest: impl std::fmt::Display) -> String {
	format!("{workspace}/{rest}")
}

/// The other way round.
pub fn workspace_of(key: &str) -> &str {
	key.split_once('/').map_or(key, |(workspace, _)| workspace)
}

/// The id in the key of something in a workspace.
pub fn id_of(key: &str) -> &str {
	key.rsplit_once('/').map_or(key, |(_, id)| id)
}

pub fn word(value: impl Serialize) -> String {
	match serde_json::to_value(value) {
		Ok(Value::String(text)) => text,
		other => unreachable!("a unit variant is a string, not {other:?}"),
	}
}

macro_rules! docs {
	(@together together) => { true };
	(@together $($other:ident)?) => { false };
	(@plain plain) => { true };
	(@plain $($other:ident)?) => { false };
	($($doc:ident $name:literal $($word:ident)?, |$d:ident| $key:expr, [$($field:literal => $value:expr),*];)*) => {$(
		impl Doc for $doc {
			const NAME: &'static str = $name;
			const TOGETHER: bool = docs!(@together $($word)?);
			const PLAIN: bool = docs!(@plain $($word)?);

			fn key(&self) -> String {
				let $d = self;
				$key
			}

			fn index(&self) -> Vec<(&'static str, Scalar)> {
				#[allow(unused_variables)]
				let $d = self;
				#[allow(unused_mut)]
				let mut fields = Vec::new();
				$(fields.extend($value.into_iter().map(|v| ($field, Scalar::from(v))));)*
				fields
			}
		}
	)*
		/// The name of every kind that is stored, so that a new kind is never forgotten.
		pub const KINDS: &[&str] = &[$($name),*];

		/// Does this for every kind that is stored sealed, so that a new kind is never forgotten.
		pub async fn each_sealed_kind(work: &impl crate::bodies::EachKind) -> Result<(), crate::fault::Fault> {
			$(if !$doc::PLAIN {
				work.kind::<$doc>().await?;
			})*
			Ok(())
		}
	};
}

/// Holds the counter that orders the workspace's events. Every transaction that emits one writes this
/// document, so two such transactions in one workspace can never both succeed on the same old state.
#[derive(Clone, Serialize, Deserialize)]
pub struct WorkspaceDoc {
	pub workspace: Workspace,
	pub sequence: u64,
	pub items: u64,
	/// Rises with every write. The database drops a write that changes nothing, and then two
	/// transactions would not notice each other.
	pub writes: u64,
	/// Since when `TotalDoc` has everything. A version before it drops this when it writes, and counting starts
	/// again after that.
	#[serde(default)]
	pub counted_since: Option<Timestamp>,
	/// Its owner already had a workspace with this `key_prefix` when they took it over in an erasure. The prefix
	/// never changes, so this one leaves it to the other.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub same_prefix: bool,
	/// When it went from one person to another. None if it never did, or if an older version did it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub owner_since: Option<Timestamp>,
	/// Whether this owner has switched on one of its own agents since then, and so agreed to pay for them.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub owner_agreed: bool,
	/// How long all stops were that have ended.
	#[serde(default)]
	pub stopped_ms: i64,
	/// The time in the ids that the last change here gave out.
	#[serde(default)]
	pub last_ids_at: Option<Timestamp>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct MemberDoc {
	pub workspace_id: WorkspaceId,
	pub member: Member,
	/// When NyxID was asked for the name, in milliseconds since 1970. None if a person chose the name, or if
	/// nobody knows where it came from.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub named_ms: Option<i64>,
}

impl MemberDoc {
	/// Someone new, who is called by their subject id until somebody says a name.
	pub fn new(workspace_id: WorkspaceId, id: MemberId, subject: String, role: Role, created_at: Timestamp) -> Self {
		let (revision, display_name) = (Revision(1), subject.clone());
		let member =
			Member { id, revision, subject, display_name, role, effective_role: None, active: true, created_at };
		Self { workspace_id, member, named_ms: None }
	}

	/// Takes the name that NyxID says, and returns whether that changes anything. A name that a person chose
	/// stays, and so does one that NyxID said later.
	pub fn rename(&mut self, named: &Named) -> bool {
		let member = &mut self.member;
		let unknown = member.display_name == member.subject;
		let newer = self.named_ms.is_some_and(|before| before < named.asked_ms);
		if member.display_name == named.name || !(unknown || newer) {
			return false;
		}
		member.display_name.clone_from(&named.name);
		self.named_ms = Some(named.asked_ms);
		true
	}
}

/// An invitation link that nobody has used yet.
#[derive(Clone, Serialize, Deserialize)]
pub struct InvitationDoc {
	pub workspace_id: WorkspaceId,
	pub invitation: Invitation,
	pub token_hash: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RuntimeDoc {
	pub runtime: Runtime,
	/// Encrypted. The newest is first.
	pub secrets: Vec<SealedSecret>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TriggerDoc {
	pub workspace_id: WorkspaceId,
	pub trigger: Trigger,
	/// Encrypted. The newest is first. A schedule has none.
	pub secrets: Vec<SealedSecret>,
	/// What the last firing created.
	pub last_item: Option<WorkItemId>,
	/// The first time that came while the workspace was stopped. After that, `missed` says what becomes of it.
	#[serde(default)]
	pub held_fire: Option<Timestamp>,
	/// What else keeps it off beside `switched_off`. See [`crate::switches`].
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub also_off: Vec<SwitchedOff>,
}

impl TriggerDoc {
	/// The sealed ones that count then.
	pub fn secrets_at(&self, now_ms: i64) -> impl Iterator<Item = &str> {
		self.secrets.iter().filter(move |secret| secret.expires_ms.is_none_or(|at| at > now_ms)).map(|s| &*s.sealed)
	}
}

/// Whether others send to it, and so have a secret.
pub fn is_hook(source: &TriggerSource) -> bool {
	matches!(source, TriggerSource::Webhook | TriggerSource::Github(_))
}

/// How long the id of a message to a webhook is remembered.
pub const FIRING_MS: i64 = 7 * 24 * 3_600_000;

/// Every transaction that adds something of which an owner may have only so many writes this. So two of
/// them never both succeed on the same old count. It names nobody and ends soon after.
#[derive(Clone, Serialize, Deserialize)]
pub struct OwnerDoc {
	/// A digest of what is counted and whose it is.
	pub key: String,
	pub writes: u64,
	pub expires_ms: i64,
}

/// Whether the runtime counts toward what its owner may have.
pub fn is_counted(runtime: &Runtime) -> bool {
	runtime.visibility == RuntimeVisibility::Private && runtime.state == Lifecycle::Active
}

/// The first answer to a message that arrived at a webhook.
#[derive(Clone, Serialize, Deserialize)]
pub struct FiringDoc {
	pub key: String,
	pub firing: Firing,
	pub received_ms: i64,
}

impl FiringDoc {
	/// The sender chooses the id, so it is stored only as a digest. A message of GitHub has the digest of its body.
	pub fn key_of(workspace: &WorkspaceId, trigger: &TriggerId, message: &str) -> String {
		within(workspace, format_args!("{trigger}/{}", sha256(&[message.as_bytes()])))
	}
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SealedSecret {
	pub sealed: String,
	pub expires_ms: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ConnectionDoc {
	pub connection: Connection,
	pub connected: bool,
	/// The runtime takes its events from a stream, so nothing is pushed.
	#[serde(default)]
	pub streams: bool,
	/// The event that records the disconnection. Delivery goes on until the runtime has it.
	pub closing: Option<Sequence>,
	/// Stored before the first attempt, so that every attempt sends the same bytes.
	pub batch: Option<Batch>,
	pub failures: u32,
	pub failing_since_ms: Option<i64>,
	pub next_attempt_ms: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Batch {
	pub id: DeliveryId,
	pub through: Sequence,
	pub scopes: Vec<Scope>,
	/// What was left out of the events because its owner had no access. See `Sight`.
	#[serde(default)]
	pub withheld: BTreeSet<String>,
	pub body: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AgentDoc {
	pub workspace_id: WorkspaceId,
	#[serde(deserialize_with = "marked")]
	pub agent: Agent,
	/// None if it is not archived, or if an older version archived it. It moves to the time when the workspace went
	/// to a new owner, as soon as the agent has `new_owner` for that.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub archived_at: Option<Timestamp>,
	/// What else keeps it off beside `switched_off`. See [`crate::switches`].
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub also_off: Vec<SwitchedOff>,
}

/// The runtime of an agent that calls by itself. Nothing is stored for it, and its id comes from the agent's.
pub fn own_runtime_id(agent: &AgentId) -> RuntimeId {
	let id = format!("{}{}", RuntimeId::PREFIX, &agent.as_str()[AgentId::PREFIX.len()..]);
	RuntimeId::try_from(id).unwrap_or_else(|_| unreachable!("both have the same form"))
}

/// An older version drops what it does not know, so the id of the runtime says who calls by itself.
fn marked<'de, D: Deserializer<'de>>(from: D) -> Result<Agent, D::Error> {
	let mut agent = Agent::deserialize(from)?;
	agent.calls_by_itself = agent.runtime_id == own_runtime_id(&agent.id);
	if agent.calls_by_itself && agent.scopes.is_empty() {
		agent.scopes = vec![Scope::WorkPerform];
	}
	Ok(agent)
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DepartmentDoc {
	pub workspace_id: WorkspaceId,
	#[serde(deserialize_with = "led_by_an_agent")]
	pub department: Department,
}

impl DepartmentDoc {
	pub fn leader(&self) -> Option<&AgentId> {
		self.department.leader.as_ref()?.agent()
	}
}

/// Before `leader` had to be an agent, a person could lead a department. Such a record has no leader now.
fn led_by_an_agent<'de, D: Deserializer<'de>>(from: D) -> Result<Department, D::Error> {
	let mut department = Department::deserialize(from)?;
	department.leader = department.leader.filter(|leader| leader.agent().is_some());
	Ok(department)
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ContractDoc {
	pub contract: Contract,
	pub approval: Option<Approval>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ContractVersionDoc {
	// Before this field, only a catalog copy could contain a module.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub built_in: Option<bool>,
	pub workspace_id: WorkspaceId,
	pub contract_id: ContractId,
	pub version: ContractVersion,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub module: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub image_id: Option<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub build_status: Option<BuildStatus>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub tries: Option<u32>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub stopped: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BuildStatus {
	pub state: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reason: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct BuilderDoc {
	pub withdrawn: BTreeSet<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub claim: Option<BuildClaim>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub pause: Option<BuildPause>,
	// A withdrawal must preserve claims written by a newer server.
	#[serde(flatten)]
	pub other: BTreeMap<String, Value>,
}

#[derive(Serialize, Deserialize)]
pub struct BuildClaim {
	pub attempt_id: String,
	pub version: String,
	pub until_ms: i64,
	pub image_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct BuildPause {
	pub until_ms: i64,
	pub delay_ms: i64,
}

impl BuilderDoc {
	pub const KEY: &str = "all";
}

#[derive(Serialize, Deserialize)]
pub struct BuildTurnDoc {
	pub owner: Owner,
	pub last_turn: i64,
	pub workspaces: BTreeMap<WorkspaceId, i64>,
}

impl BuildTurnDoc {
	pub fn key_for(owner: &Owner) -> String {
		crate::erasure::by(&owner_key(owner))
	}
}

#[derive(Serialize, Deserialize)]
pub struct ContractGrantDoc {
	pub workspace_id: WorkspaceId,
	pub contract_id: ContractId,
	pub number: u32,
	pub recipient: String,
	pub granted_by: MemberId,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ContractEntryDoc {
	pub workspace_id: WorkspaceId,
	pub root: WorkItemId,
	pub entry: ChainEntry,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct OrderedStep {
	pub item: WorkItemId,
	pub phase: u32,
	#[serde(default)]
	pub by: Option<Party>,
	#[serde(default)]
	pub owner: Option<AgentOwner>,
	#[serde(default)]
	pub run_id: Option<RunId>,
	pub subject: Option<NodeSubject>,
	pub ask: Option<AskId>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ContractRunDoc {
	#[serde(default)]
	pub erased: bool,
	#[serde(default)]
	pub adopted: Option<u32>,
	pub workspace_id: WorkspaceId,
	pub run: ContractRun,
	pub approval: Approval,
	pub needs: String,
	pub state: String,
	pub batches: Vec<String>,
	#[serde(default)]
	pub principals: Vec<String>,
	pub steps: Vec<OrderedStep>,
	pub events: Vec<String>,
	pub module_sha256: String,
	pub engine: program_engine::EngineId,
	pub limits: program_engine::Limits,
}

impl ContractVersionDoc {
	pub fn waiting(&self) -> bool {
		self.version.state == VersionState::Submitted
			&& self.version.source.is_some()
			&& self.version.build.is_none()
			&& self.stopped != Some(true)
	}

	pub fn is_catalog_version(&self) -> bool {
		self.built_in.unwrap_or_else(|| self.module.is_some() && self.version.state == VersionState::Built)
	}
	pub fn key_for(workspace: &WorkspaceId, contract: &ContractId, number: u32) -> String {
		format!("{workspace}/{contract}/{number:010}")
	}
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectDoc {
	pub workspace_id: WorkspaceId,
	pub project: Project,
}

/// Keep JSON numbers in check arguments as written, also across a read and a later write.
pub type StoredItem = WorkItem<Box<serde_json::value::RawValue>>;

#[derive(Clone, Serialize, Deserialize)]
pub struct ItemDoc {
	#[serde(with = "crate::costs")]
	pub item: Costly<StoredItem>,
	/// None until the runs and child links of an older item have been read together.
	#[serde(default)]
	pub timing: Option<Timing>,
	/// The agents that worked or answered here, and people who reported spend. None if an older version stored
	/// it, and then nobody can say whose spend it is.
	#[serde(default)]
	pub spenders: Option<BTreeSet<String>>,
	pub offer: u64,
	/// Who the current offer went to. Empty while nothing is on offer.
	pub candidates: Vec<Party>,
	/// This offer of a part used a contract step's exclusions. This only
	/// selects the refusal to give someone left out of the offer. A claim
	/// on an older offer still checks the step before starting work.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub contract_offer: bool,
	/// No offer before this time, after a failure or a return.
	pub ready_ms: i64,
	/// When the background worker must look at it again.
	pub wake_ms: Option<i64>,
	/// Since when it waits for a claim that does not come, or for anyone to be named.
	pub offered_since_ms: Option<i64>,
	/// The originator was told that nobody is asked to do it.
	#[serde(default)]
	pub unrouted_told: bool,
	/// The originator was told that none of the people who could take it did.
	#[serde(default)]
	pub unclaimed_told: bool,
	/// How long all outages and stops were before that.
	#[serde(default)]
	pub outages_before_ms: i64,
	/// The run that paused last, and when.
	#[serde(default)]
	pub paused_run: Option<RunId>,
	#[serde(default)]
	pub paused_ms: i64,
	/// How many pauses in a row were short and counted as returns.
	#[serde(default)]
	pub short_waits: u32,
	/// Its assignee went away. Someone must be told instead of letting it wait.
	pub assignee_gone: bool,
	/// Why the leader of its department must choose who does it, also where routing is `open`.
	#[serde(default)]
	pub back: Option<Back>,
	/// The open ask that says who does it.
	#[serde(default)]
	pub route_ask: Option<AskId>,
	/// Guild chose by role or the reviewer called `passAsk`. A new leader leaves this round with them.
	#[serde(default)]
	pub keep_reviewer: bool,
	/// Who gave it to its assignee. A department looks at the `access` of its agents with this.
	#[serde(default)]
	pub given_by: Option<Actor>,
	/// The assignment the holder claimed, before `end` named that holder. Cleared on reassignment.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub claimed_as: Option<Assignee>,
	/// Extra full allowances that people granted, by the reason that stopped it. If `yes` has the reason, this is only
	/// for older versions.
	pub passes: BTreeMap<String, u32>,
	/// The last yes to go on past a limit on spend, by the reason and by what has the limit.
	#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
	pub yes: BTreeMap<String, BTreeMap<String, Yes>>,
	/// On a root, how many of its spend allowances people were told are used up.
	#[serde(default)]
	pub spend_notices: u32,
	/// Agents and members who are or were assignee, candidate or holder, or were asked about it. It follows the agent, so an
	/// agent that moves to another runtime takes its past along.
	pub involved: BTreeSet<String>,
	#[serde(default)]
	pub place: Option<Place>,
	/// On a root with `follows_id`, the first root of the line.
	#[serde(default)]
	pub first_id: Option<WorkItemId>,
	/// The `due_at` that people were told has passed.
	#[serde(default)]
	pub overdue: Option<Timestamp>,
	/// The limits that people were told are used up, and how high they were. Those of a line are on its first
	/// root.
	#[serde(default)]
	pub told: BTreeMap<String, u32>,
	/// The blockers that an agent added. Only these may an agent remove.
	#[serde(default)]
	pub agent_blockers: BTreeSet<String>,
	/// What each holder last saved, by its id.
	pub continuations: BTreeMap<String, String>,
	/// Stands for the labels in the search fields. None if an older version wrote this.
	#[serde(default)]
	pub label_marks: Option<Vec<String>>,
	#[serde(default)]
	pub said: Said,
	/// Set while work that waits for this one has not heard yet that it is closed.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub telling: Option<Telling>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Timing {
	pub last_holder: Option<AgentId>,
	pub last_submitter: Option<AgentId>,
	pub has_children: bool,
}

/// How much the participants of a conversation wrote within the hour. See [`crate::talk`].
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Said {
	pub together: Hour,
	/// By the id of the agent. Only hours that are not over.
	pub each: BTreeMap<String, Hour>,
}

/// It begins with the first comment after the last one is over.
#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub struct Hour {
	pub since_ms: i64,
	pub comments: u32,
}

/// A person let work go on past a limit on spend. From then on, it can use the whole limit once more.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Yes {
	pub at_ms: i64,
	/// What a root and all below it had spent. For a limit on a period, `spend::spent_since` of that moment.
	pub used: u64,
}

/// How a work item came back to its department, or to the coordinator.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Back {
	pub declined_reason: Option<String>,
	/// Nobody took it, or whoever had it is gone.
	pub unclaimed: bool,
}

impl ItemDoc {
	pub fn note_child(&mut self) -> bool {
		let Some(timing) = &mut self.timing else { return false };
		!std::mem::replace(&mut timing.has_children, true)
	}

	pub fn note_run(&mut self, holder: &Party, start: Timestamp, state: RunState) {
		let Some(timing) = &mut self.timing else { return };
		timing.last_holder = match holder {
			Party::Agent(id) => {
				self.item.first_agent_started_at.get_or_insert(start);
				Some(id.clone())
			}
			Party::Member(_) => None,
		};
		if state == RunState::Submitted {
			timing.last_submitter.clone_from(&timing.last_holder);
		}
	}

	fn closed_ms(&self) -> Option<i64> {
		self.item
			.closed_at
			.filter(|_| self.timing.as_ref().is_some_and(|t| !t.has_children))
			.map(|t| t.0.as_millisecond())
	}

	fn closed_group(&self, id: Option<&str>) -> Option<String> {
		self.closed_ms().map(|_| within(&self.item.workspace_id, id.unwrap_or(UNATTRIBUTED)))
	}

	fn credited_agent(&self) -> Option<&AgentId> {
		let timing = self.timing.as_ref()?;
		if self.item.status == Status::Completed { timing.last_submitter.as_ref() } else { timing.last_holder.as_ref() }
	}

	/// A person lets it go on past this limit on spend.
	pub fn go_on(&mut self, reason: StopReason, yes: BTreeMap<String, Yes>) {
		*self.passes.entry(word(reason)).or_default() += 1;
		self.yes.entry(word(reason)).or_default().extend(yes);
	}

	/// The run that it waits after. A decision can come later than the last pause, and has no run.
	pub fn paused_on(&self) -> Option<&RunId> {
		let paused = self.item.status == Status::Waiting
			&& !matches!(self.item.waiting_for, Some(WaitFor::Decision { .. }) | None);
		self.paused_run.as_ref().filter(|_| paused)
	}

	pub fn has_continuation(&self) -> bool {
		let holder = self.item.assignee.as_ref().map(assignee_id);
		holder.and_then(|id| self.continuations.get(id)).is_some_and(|saved| !saved.is_empty())
	}

	/// Whose queue it is in. A department also limits work that it gave to one agent. Work for a role is also in the
	/// queue of the workspace, which says that there is some.
	pub fn queued_for(&self) -> BTreeSet<&str> {
		let assignee = self.item.assignee.as_ref().map(assignee_id);
		let department = self.item.department_id.as_ref().map(|id| id.as_str());
		// Neither roles nor checks exist on earlier items, so their queue entries need no rebuild.
		let everywhere = self.role().map(|_| self.item.workspace_id.as_str());
		// A change of workers on the original or one of its parts can change the offer.
		let original = self.item.checks_id.as_ref().map(WorkItemId::as_str);
		let queues = assignee.into_iter().chain(department).chain(everywhere).chain(original);
		queues.filter(|_| self.item.status == Status::Queued).collect()
	}

	pub fn assignment(&self) -> Option<&Assignee> {
		self.claimed_as.as_ref().or(self.item.assignee.as_ref())
	}

	pub fn role(&self) -> Option<&str> {
		match self.assignment() {
			Some(Assignee::Department { role, .. }) => role.as_deref(),
			_ => None,
		}
	}

	/// When people must be told that it is late.
	pub fn due(&self) -> Option<Timestamp> {
		self.item.due_at.filter(|due| !self.item.status.is_terminal() && self.overdue != Some(*due))
	}

	/// Whoever created it or was ever part of it, and what its `participants` name.
	pub fn parties(&self) -> BTreeSet<&str> {
		let speakers = self.item.participants.iter().filter_map(|participant| match participant {
			Participant::Agent(id) => Some(id.as_str()),
			Participant::Department(id) => Some(id.as_str()),
			Participant::Unknown => None,
		});
		self.involved.iter().map(String::as_str).chain(actor_id(&self.item.created_by)).chain(speakers).collect()
	}

	/// The departments whose agents take part in its conversation.
	pub fn speaking_departments(&self) -> impl Iterator<Item = &DepartmentId> {
		self.item.participants.iter().filter_map(|participant| match participant {
			Participant::Department(id) => Some(id),
			Participant::Agent(_) | Participant::Unknown => None,
		})
	}

	/// Remembers who can have caused spend here.
	pub fn note_spender(&mut self, party: &Party) {
		if let Some(spenders) = &mut self.spenders {
			spenders.insert(party_id(party).to_owned());
		}
	}

	pub fn concerns(&self, own: &BTreeSet<String>) -> bool {
		self.parties().iter().any(|id| own.contains(*id))
	}
}

/// Where an agent created a work item and wants to hear about it, in the words of its runtime. It is
/// kept outside the work item and its events, so that only a reader who may have it gets it.
#[derive(Clone, Serialize, Deserialize)]
pub struct Place {
	pub runtime_id: RuntimeId,
	pub agent_id: AgentId,
	pub creator_ref: String,
}

impl Place {
	/// For the runtime that set it, as long as the agent is still there.
	pub fn for_runtime(&self, runtime: &RuntimeId, own: &BTreeSet<String>) -> Option<String> {
		(self.runtime_id == *runtime && own.contains(self.agent_id.as_str())).then(|| self.creator_ref.clone())
	}
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RunDoc {
	pub workspace_id: WorkspaceId,
	#[serde(with = "crate::costs")]
	pub run: Costly<Run>,
	/// Until its cost is known.
	#[serde(default)]
	pub counted: Option<Counted>,
	/// Who reports its spend. The holder does if this is empty.
	#[serde(default)]
	pub bills: Vec<Bill>,
	pub lease_seconds: Option<u32>,
	/// The outage for which it got one more lease since its last heartbeat.
	#[serde(default)]
	pub extra_lease_for: Option<String>,
	/// Someone ended its next pause before it began.
	#[serde(default)]
	pub resumed: Option<Resumed>,
	/// When its progress was last sent as an event.
	#[serde(default)]
	pub progress_sent_ms: i64,
	/// The beginning of the stop that ended it.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ended_by_stop: Option<Timestamp>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Resumed {
	pub by_person: bool,
	/// Whoever said the note. An older version does not store it.
	#[serde(default)]
	pub by: Option<Actor>,
	pub note: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AskDoc {
	pub workspace_id: WorkspaceId,
	pub ask: Ask,
	/// The first root of the line, if an agent asked it. The limit counts these.
	#[serde(default)]
	pub line: Option<WorkItemId>,
	/// How long all outages and stops were before it, or before its time last moved.
	#[serde(default)]
	pub outages_before_ms: i64,
	/// It was put to someone while the workspace was stopped, so they hear of it after that.
	#[serde(default)]
	pub untold: bool,
	/// Until the cost of the answer is known.
	#[serde(default)]
	pub counted: Option<Counted>,
	/// Who reports what the answer costs, for everyone who was asked.
	#[serde(default)]
	pub bills: Vec<Bill>,
	/// The agent that had it when it was paused or switched off. It may finish an answer that it has begun.
	#[serde(default)]
	pub begun: Option<Begun>,
}

/// An agent can have begun to answer this revision of an ask.
#[derive(Clone, Serialize, Deserialize)]
pub struct Begun {
	pub agent: AgentId,
	pub revision: Revision,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct GuidanceDoc {
	pub workspace_id: WorkspaceId,
	pub guidance: Guidance,
	/// The first root of the line, if an agent sent it. The limit counts these.
	pub line: Option<WorkItemId>,
}

pub fn open_review_key(item: &WorkItemId) -> String {
	format!("open/{item}")
}

impl AskDoc {
	/// The work item. A question to the coordinator is filed under the workspace.
	pub fn place(&self) -> &str {
		self.ask.work_item_id.as_ref().map_or(self.workspace_id.as_str(), |id| id.as_str())
	}

	/// Where it counts as one of the open questions that an agent waits for, or that wait for the coordinator.
	fn open_on(&self) -> Option<&str> {
		let asked = match (&self.ask.body, &self.ask.from) {
			(AskBody::Question { .. }, Actor::Agent(_)) => true,
			(AskBody::Question { .. }, _) => self.ask.work_item_id.is_none(),
			_ => false,
		};
		(asked && self.ask.state == AskState::Open).then(|| self.place())
	}
}

impl GuidanceDoc {
	fn waits(&self) -> bool {
		self.guidance.state == GuidanceState::Pending
	}
}

/// An entry in the inbox of one person.
#[derive(Clone, Serialize, Deserialize)]
pub struct InboxDoc {
	pub subject: String,
	pub entry: InboxEntry,
}

/// A member who wants to know how the work ends.
#[derive(Clone, Serialize, Deserialize)]
pub struct WatchDoc {
	pub workspace_id: WorkspaceId,
	pub work_item_id: WorkItemId,
	pub member_id: MemberId,
	pub active: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CommentDoc {
	pub workspace_id: WorkspaceId,
	pub comment: Comment,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ArtifactDoc {
	pub workspace_id: WorkspaceId,
	pub artifact: Artifact,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct HistoryDoc {
	pub workspace_id: WorkspaceId,
	pub work_item_id: WorkItemId,
	pub part: u32,
	pub entry: HistoryEntry,
}

/// Consecutive entries of a run's log, as one request brought them.
#[derive(Clone, Serialize, Deserialize)]
pub struct LogDoc {
	pub workspace_id: WorkspaceId,
	pub run_id: RunId,
	pub holder: String,
	/// The number of the first entry.
	pub first: u64,
	pub entries: Vec<LogEntry>,
}

impl LogDoc {
	pub fn key_at(workspace: &WorkspaceId, run: &RunId, first: u64) -> String {
		within(workspace, format_args!("{run}/{first:019}"))
	}
}

/// Two requests that extend the same log both write this, so only one of them can succeed.
#[derive(Clone, Serialize, Deserialize)]
pub struct LogEndDoc {
	pub workspace_id: WorkspaceId,
	pub run_id: RunId,
	/// The number of the last entry.
	pub through: u64,
	pub bytes: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EventDoc {
	pub event: Event,
	/// Who removed an agent is visible with the members, also on the work that changed in the same step.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub actor_needs_directory: bool,
	/// Agents, and runtimes, that may see it without `workspace_read`.
	pub visible_to: BTreeSet<String>,
	#[serde(default)]
	pub place: Option<Place>,
	/// None if a version before the filters stored it.
	#[serde(default)]
	pub about: Option<About>,
}

/// What an event is about, beside what its body says. The filters use it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct About {
	/// The root of the work item. It never changes.
	pub root: Option<WorkItemId>,
	pub agents: BTreeSet<AgentId>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(from = "StoredAudit", into = "StoredAudit")]
pub struct AuditDoc {
	pub workspace_id: Option<WorkspaceId>,
	pub record: AuditRecord,
}

#[derive(Serialize, Deserialize)]
struct StoredAudit {
	workspace_id: Option<WorkspaceId>,
	record: AuditRecord,
	/// The `owner_change` of the record if no erasure caused it. Versions up to 1.0.0-draft.8 cannot read a record
	/// with such a one in it, and so not the list that it is in.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	owner_change: Option<OwnerChange>,
}

impl From<StoredAudit> for AuditDoc {
	fn from(StoredAudit { workspace_id, mut record, owner_change }: StoredAudit) -> Self {
		record.owner_change = record.owner_change.or(owner_change);
		Self { workspace_id, record }
	}
}

impl From<AuditDoc> for StoredAudit {
	fn from(AuditDoc { workspace_id, mut record }: AuditDoc) -> Self {
		let owner_change = record.owner_change.take_if(|change| change.erasure_id.is_none());
		Self { workspace_id, record, owner_change }
	}
}

#[test]
fn stored_audit_records_accept_missing_and_unknown_fields() {
	let mut stored = serde_json::json!({
		"workspace_id": null,
		"record": {
			"id": "aud_01jgfj0000e8g9q8q8q8q8q8q8", "at": "2026-01-01T00:00:00Z", "subject": "admin",
			"operation": "putMember", "target": "member", "request_id": "request", "outcome": "denied", "fields": []
		}
	});
	let old: AuditDoc = serde_json::from_value(stored.clone()).unwrap();
	assert_eq!(serde_json::to_value(&old).unwrap(), stored);
	stored["record"]["future_field"] = "extra".into();
	let new: AuditDoc = serde_json::from_value(stored.clone()).unwrap();
	assert_eq!(new.record, old.record);
	stored["record"]["app"] = "shop".into();
	let named: AuditDoc = serde_json::from_value(stored).unwrap();
	assert_eq!(named.record.app.as_deref(), Some("shop"));
}

/// The first response to an `Idempotency-Key`. The body is encrypted, because some hold a secret.
#[derive(Clone, Serialize, Deserialize)]
pub struct ReplayDoc {
	pub key: String,
	pub fingerprint: String,
	pub status: u16,
	pub sealed_body: String,
	pub run_id: Option<(WorkspaceId, RunId)>,
	pub created_ms: i64,
	/// Where the request was made, and a hash of who made it. An erasure finds it by these.
	#[serde(default)]
	pub workspace_id: Option<WorkspaceId>,
	#[serde(default)]
	pub by: Option<String>,
}

/// The one record of outages that all replicas share.
#[derive(Clone, Serialize, Deserialize)]
pub struct OutageDoc {
	pub outages: Outages,
}

impl OutageDoc {
	pub const KEY: &str = "all";
}

/// NyxID has answered who belongs to an organization. From then on, Guild never does without that answer.
#[derive(Clone, Serialize, Deserialize)]
pub struct DirectoryDoc {
	pub confirmed_ms: i64,
}

impl DirectoryDoc {
	pub const KEY: &str = "all";
}

/// Up to where a workspace's events are deleted. It is not in the workspace itself, because a replica of an
/// older version would drop the field there.
#[derive(Clone, Serialize, Deserialize)]
pub struct KeptDoc {
	pub workspace_id: WorkspaceId,
	/// Every event up to here is gone. Every later one is there, except an old `run.progressed`.
	pub gone: Sequence,
	/// Runtimes that keep events from being deleted. The admins were told of these.
	pub held_by: BTreeSet<RuntimeId>,
	/// Rises when a position moves back, so that events after it are not deleted at the same moment.
	pub writes: u64,
	/// The numbers that restores passed over, oldest first.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub passed_over: Vec<PassedOver>,
}

/// The numbers between these two belong to a time that a restore took away. Neither is one of them.
#[derive(Clone, Serialize, Deserialize)]
pub struct PassedOver {
	pub from: Sequence,
	pub to: Sequence,
}

impl KeptDoc {
	pub fn new(workspace_id: WorkspaceId) -> Self {
		Self { workspace_id, gone: Sequence::default(), held_by: BTreeSet::new(), writes: 0, passed_over: vec![] }
	}

	/// Whether someone at this position has seen events that the restored database does not have.
	pub fn passed(&self, position: Sequence) -> bool {
		self.passed_over.iter().any(|numbers| numbers.from < position && position < numbers.to)
	}
}

/// Names the one stream of a runtime that may acknowledge. None after a replay or skip closed it.
#[derive(Clone, Serialize, Deserialize)]
pub struct StreamDoc {
	pub runtime_id: RuntimeId,
	pub open: Option<StreamId>,
	/// When the runtime first said that the stream arrives, or last said so while no workspace was connected. The
	/// later times are the `last_seen_at` of its connections. None if it does not say so.
	#[serde(default)]
	pub confirmed_at: Option<Timestamp>,
}

impl StreamDoc {
	pub fn new(runtime_id: RuntimeId, open: Option<StreamId>) -> Self {
		Self { runtime_id, open, confirmed_at: None }
	}
}

/// When an agent last came with a key of its own. It is not in the agent, because a change there waits for every other
/// change in the workspace.
#[derive(Clone, Serialize, Deserialize)]
pub struct KeyUseDoc {
	/// The key of the agent's own document.
	pub of: String,
	pub at: Timestamp,
}

impl KeyUseDoc {
	/// In place of an agent. No agent counts as away for some time after this.
	pub const EVERYONE: &str = "everyone";
}

/// A key that seals values, wrapped by a key provider. The ids sort by age.
#[derive(Clone, Serialize, Deserialize)]
pub struct DataKeyDoc {
	pub id: String,
	pub created_ms: i64,
	/// Nobody seals with it before.
	pub starts_ms: i64,
	/// The provider that wrapped it now, and the one that did at first.
	pub by: String,
	pub origin: String,
	pub wrapped: String,
}

/// Every replica that has read this seals whole documents from `starts_ms` on. It is there from the start
/// in a new database.
#[derive(Clone, Serialize, Deserialize)]
pub struct SealingDoc {
	pub starts_ms: i64,
	/// The provider whose data keys sealed every document, once a look at all of them has found so.
	pub complete_for: Option<String>,
}

impl SealingDoc {
	pub const KEY: &str = "all";
}

/// When a whole list of the erasures was last written for a place outside the database.
#[derive(Clone, Serialize, Deserialize)]
pub struct ErasureListDoc {
	pub written_ms: i64,
	/// Some workspaces of a restored database may still give out numbers that others know.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub raising: bool,
}

impl ErasureListDoc {
	pub const KEY: &str = "latest";
}

/// Makes the hashes that stand for labels and for people. It is made once and never changes.
#[derive(Clone, Serialize, Deserialize)]
pub struct MarkKeyDoc {
	pub key: Zeroizing<String>,
}

impl MarkKeyDoc {
	pub const KEY: &str = "all";
}

/// Someone who was erased here and stays out until an admin adds them.
#[derive(Clone, Serialize, Deserialize)]
pub struct KeptOutDoc {
	pub workspace_id: WorkspaceId,
	/// Their subject as a keyed hash.
	pub mark: String,
}

/// An order to forget something that NyxID said. The answer to whoever gave it comes after this is stored.
#[derive(Clone, Serialize, Deserialize)]
pub struct ClearDoc {
	/// Names the event, so that a repeated one changes nothing.
	pub key: String,
	pub clear: ClearIdentity,
	pub received_ms: i64,
	/// The shared cache no longer has it.
	pub done: bool,
	/// The id of a key of this person that has ended. The agents that have it say so.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ended_key: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ErasureDoc {
	pub erasure: Erasure,
	/// Who it is, as long as that is needed to find the rest.
	pub subject: Option<String>,
	/// It went through everything once.
	pub looked: bool,
	/// The list of erasures has it, and nobody has begun with it in this restored database. Nobody may serve
	/// until then.
	#[serde(default, skip_serializing_if = "std::ops::Not::not")]
	pub waits: bool,
}

/// Someone who is signed in on the web board.
#[derive(Clone, Serialize, Deserialize)]
pub struct SessionDoc {
	/// A hash of the cookie.
	pub key: String,
	pub subject: String,
	/// NyxID's tokens and the person's name. Encrypted, and empty after the end.
	pub sealed_tokens: String,
	pub created_ms: i64,
	pub access_expires_ms: i64,
	pub expires_ms: i64,
	/// Until then, one request is getting new tokens.
	pub renewing_until_ms: i64,
	pub ended: bool,
}

const CLEAR_KEPT_MS: i64 = 7 * 24 * 3_600_000;

impl ConnectionDoc {
	/// What stands for the connection of an agent that calls by itself. None for one that a runtime runs.
	pub fn of(workspace_id: &WorkspaceId, agent: &Agent) -> Option<Self> {
		agent.calls_by_itself.then(|| Self {
			connection: Connection {
				workspace_id: workspace_id.clone(),
				runtime_id: agent.runtime_id.clone(),
				revision: agent.revision,
				scopes: agent.scopes.clone(),
				delivery_state: DeliveryState::Healthy,
				acknowledged: Sequence::default(),
				last_acknowledged_at: None,
				last_seen_at: None,
				spend_reporter: None,
				created_at: agent.created_at,
			},
			connected: true,
			streams: false,
			closing: None,
			batch: None,
			failures: 0,
			failing_since_ms: None,
			next_attempt_ms: 0,
		})
	}

	pub fn position(&self) -> Position {
		Position {
			acknowledged: self.connection.acknowledged.get(),
			batch: self.batch.as_ref().map(|batch| batch.through.get()),
			closing: self.closing.map(Sequence::get),
		}
	}

	/// The runtime has everything up to this event.
	pub fn reach(&mut self, through: Sequence) {
		let position = positions::reach(self.position(), through.get());
		self.connection.acknowledged = Sequence::new(position.acknowledged).unwrap_or(through);
		self.batch.take_if(|_| position.batch.is_none());
		self.closing.take_if(|_| position.closing.is_none());
	}

	fn may_deliver(&self) -> bool {
		(self.connected || self.closing.is_some()) && self.connection.delivery_state != DeliveryState::Suspended
	}

	fn may_push(&self) -> bool {
		self.may_deliver() && !self.streams
	}

	pub fn may_work(&self) -> bool {
		self.connected && self.connection.scopes.contains(&Scope::WorkPerform)
	}

	/// For how long Guild has not reached the runtime. Zero if nothing says so. A push needs something to send, so
	/// only failed ones count.
	pub fn silent_ms(&self, now: i64) -> i64 {
		let Connection { delivery_state, last_seen_at, created_at, .. } = &self.connection;
		let since = match delivery_state {
			DeliveryState::Suspended => return i64::MAX,
			_ if self.streams => Some(last_seen_at.unwrap_or(*created_at).0.as_millisecond()),
			_ => self.failing_since_ms,
		};
		since.map_or(0, |since| now - since)
	}
}

/// The contract lets an answer leave this out. A stored runtime always has it.
pub fn owner_of(runtime: &Runtime) -> Result<&str, crate::fault::Fault> {
	runtime.owner_subject.as_deref().ok_or_else(|| crate::fault::Fault::Internal("a runtime has no owner".into()))
}

impl RuntimeDoc {
	pub fn belongs_to(&self, subject: &str) -> bool {
		[&self.runtime.owner_subject, &self.runtime.principal].into_iter().flatten().any(|known| known == subject)
	}

	fn external_key(&self) -> Option<String> {
		Some(external_key(self.runtime.owner_subject.as_ref()?, self.runtime.external_id.as_ref()?))
	}

	/// A runtime without a secret still says so, because a missing field stands for the older format.
	fn data_keys(&self) -> BTreeSet<&str> {
		used_keys(&self.secrets)
	}

	fn listed_for(&self) -> BTreeSet<String> {
		let runtime = &self.runtime;
		let known = [&runtime.owner_subject, &runtime.principal].into_iter().flatten();
		let mut callers: BTreeSet<String> = known.map(|subject| subject_key(subject)).collect();
		if runtime.visibility == RuntimeVisibility::Public {
			callers.insert(EVERYONE.to_owned());
		}
		callers
	}
}

impl Sealed for RuntimeDoc {
	const FIELD: &'static str = "secrets";
	const PURPOSE: &'static str = "signing secret";

	fn sealed(&mut self) -> Vec<&mut String> {
		self.secrets.iter_mut().map(|secret| &mut secret.sealed).collect()
	}
}

impl Sealed for TriggerDoc {
	const FIELD: &'static str = "secrets";
	const PURPOSE: &'static str = "webhook secret";

	fn sealed(&mut self) -> Vec<&mut String> {
		self.secrets.iter_mut().map(|secret| &mut secret.sealed).collect()
	}
}

fn used_keys(secrets: &[SealedSecret]) -> BTreeSet<&str> {
	let used: BTreeSet<_> = secrets.iter().map(|secret| data_key(&secret.sealed)).collect();
	if used.is_empty() { BTreeSet::from(["none"]) } else { used }
}

impl Sealed for ReplayDoc {
	const FIELD: &'static str = "sealed_body";
	const PURPOSE: &'static str = "first answer";

	fn sealed(&mut self) -> Vec<&mut String> {
		vec![&mut self.sealed_body]
	}
}

impl Sealed for SessionDoc {
	const FIELD: &'static str = "sealed_tokens";
	const PURPOSE: &'static str = "board session";

	fn sealed(&mut self) -> Vec<&mut String> {
		vec![&mut self.sealed_tokens]
	}
}

pub fn owner_key(owner: &Owner) -> String {
	match owner {
		Owner::Organization(id) => format!("organization/{id}"),
		Owner::Person(id) => format!("person/{id}"),
	}
}

pub fn assignee_id(assignee: &Assignee) -> &str {
	match assignee {
		Assignee::Agent(id) => id.as_str(),
		Assignee::Member(id) => id.as_str(),
		Assignee::Department { id, .. } => id.as_str(),
	}
}

pub fn assignee_of(party: &Party) -> Assignee {
	match party.clone() {
		Party::Agent(id) => Assignee::Agent(id),
		Party::Member(id) => Assignee::Member(id),
	}
}

pub fn actor_id(actor: &Actor) -> Option<&str> {
	match actor {
		Actor::Agent(id) => Some(id.as_str()),
		Actor::Member(id) => Some(id.as_str()),
		Actor::Runtime(id) => Some(id.as_str()),
		Actor::Trigger(_) | Actor::System | Actor::Unknown => None,
	}
}

pub fn party_id(party: &Party) -> &str {
	match party {
		Party::Agent(id) => id.as_str(),
		Party::Member(id) => id.as_str(),
	}
}

/// No two workspaces have the same one.
pub fn prefix_key(doc: &WorkspaceDoc) -> String {
	let Workspace { id, owner, key_prefix, .. } = &doc.workspace;
	let key = format!("{}/{key_prefix}", owner_key(owner));
	if doc.same_prefix { format!("{key}/{id}") } else { key }
}

/// How something with an `external_id` is found. `of` is what it is unique in.
pub fn external_key(of: impl Display, id: &str) -> String {
	format!("{of}/{id}")
}

docs! {
	WorkspaceDoc "workspaces", |d| d.workspace.id.to_string(), [
		"prefix" => [prefix_key(d)],
		// No older document of these three kinds can have one, so it needs no new version.
		"external" => d.workspace.external_id.as_ref().map(|id| external_key(owner_key(&d.workspace.owner), id)),
		"organization" => match &d.workspace.owner { Owner::Organization(id) => Some(id.as_str()), _ => None },
		"owner" => (d.workspace.state == Lifecycle::Active).then(|| owner_key(&d.workspace.owner)),
		// No older document can have it, so this needs no new version.
		"stopped" => d.workspace.stopped.is_some().then_some(1),
		"v" => [WORKSPACES_VERSION]
	];
	MemberDoc "members" together, |d| within(&d.workspace_id, &d.member.subject), [
		"workspace" => [d.workspace_id.as_str()],
		"id" => [d.member.id.as_str()],
		"subject" => d.member.active.then_some(d.member.subject.as_str()),
		"person" => [d.member.subject.as_str()],
		"active" => d.member.active.then_some(d.workspace_id.as_str()),
		"v" => [MEMBERS_VERSION]
	];
	InvitationDoc "invitations" together, |d| within(&d.workspace_id, &d.invitation.id), [
		"workspace" => [d.workspace_id.as_str()],
		"by" => [d.invitation.created_by.as_str()],
		"expires" => [Scalar::Time(d.invitation.expires_at.0.as_millisecond())]
	];
	RuntimeDoc "runtimes", |d| d.runtime.id.to_string(), [
		"for" => d.listed_for(),
		"sealed" => d.data_keys(),
		"owner" => d.runtime.owner_subject.as_deref().filter(|_| is_counted(&d.runtime)),
		"external" => d.external_key(),
		"v" => [RUNTIMES_VERSION]
	];
	ConnectionDoc "connections", |d| within(&d.connection.workspace_id, &d.connection.runtime_id), [
		"runtime" => d.connected.then(|| d.connection.runtime_id.as_str()),
		"deliver" => d.may_push().then(|| d.connection.workspace_id.as_str()),
		"open" => d.may_push().then_some(1),
		"retry" => (d.may_push() && (d.batch.is_some() || d.next_attempt_ms > 0)).then_some(d.next_attempt_ms),
		"stream" => (d.streams && d.may_deliver()).then(|| d.connection.runtime_id.as_str()),
		"shard" => [shard(&d.connection.workspace_id)],
		"workspace" => d.connected.then(|| d.connection.workspace_id.as_str())
	];
	AgentDoc "agents" together, |d| within(&d.workspace_id, &d.agent.id), [
		"workspace" => [d.workspace_id.as_str()],
		"runtime" => [within(&d.workspace_id, &d.agent.runtime_id)],
		"external" => [within(&d.workspace_id, format_args!("{}/{}", d.agent.runtime_id, d.agent.external_id))],
		"key" => d.agent.key_ids.iter().map(|id| within(&d.workspace_id, id)),
		"owner" => match &d.agent.owner { AgentOwner::Member(id) => Some(id.as_str()), AgentOwner::Workspace => None },
		"active" => (d.agent.state != AgentState::Archived).then_some(d.workspace_id.as_str()),
		"v" => [AGENTS_VERSION]
	];
	DepartmentDoc "departments" together, |d| within(&d.workspace_id, &d.department.id), [
		"workspace" => [d.workspace_id.as_str()],
		"external" => d.department.external_id.as_ref().map(|id| external_key(&d.workspace_id, id)),
		"member" => d.department.members.iter().map(party_id).collect::<Vec<_>>(),
		"active" => (d.department.state == Lifecycle::Active).then_some(d.workspace_id.as_str()),
		"v" => [DEPARTMENTS_VERSION]
	];
	MeterDoc "meters" together, |d| within(&d.workspace_id, &d.of), [
		"sweep" => d.sweep.is_some().then_some(1),
		"shard" => [shard(&d.workspace_id)]
	];
	QueueDoc "queues" together, |d| within(&d.workspace_id, &d.of), [
		"due" => [1],
		"shard" => [shard(&d.workspace_id)]
	];
	TotalDoc "totals" together, |d| d.key_of(), [
		"month" => [d.month_key()],
		"expires" => [d.expires()]
	];
	TriggerDoc "triggers" together, |d| within(&d.workspace_id, &d.trigger.id), [
		"workspace" => [d.workspace_id.as_str()],
		"originator" => [d.trigger.originator.as_str()],
		"hook" => is_hook(&d.trigger.source).then(|| d.trigger.id.as_str()),
		"fire" => d.trigger.next_fire_at.map(|at| at.0.as_millisecond()),
		"sealed" => used_keys(&d.secrets),
		"shard" => [shard(&d.workspace_id)]
	];
	OwnerDoc "owners" plain, |d| d.key.clone(), [
		"expires" => [Scalar::Time(d.expires_ms)]
	];
	FiringDoc "firings" plain, |d| d.key.clone(), [
		"expires" => [Scalar::Time(d.received_ms + FIRING_MS)]
	];
	ProjectDoc "projects" together, |d| within(&d.workspace_id, &d.project.id), [
		"workspace" => [d.workspace_id.as_str()],
		"active" => (d.project.state == Lifecycle::Active).then_some(d.workspace_id.as_str()),
		"v" => [PROJECTS_VERSION]
	];
	ContractDoc "contracts" together, |d| within(&d.contract.workspace_id, &d.contract.id), [
		"workspace" => [d.contract.workspace_id.as_str()],
		"state" => [word(d.contract.state)],
		"v" => [CONTRACTS_VERSION]
	];
	ContractVersionDoc "contract_versions" together, |d| Self::key_for(&d.workspace_id, &d.contract_id, d.version.number), [
		"workspace" => [d.workspace_id.as_str()],
		"contract" => [d.contract_id.as_str()],
		"waiting" => d.waiting().then_some(d.workspace_id.as_str()),
		"saved_ms" => [d.version.published_at.0.as_millisecond()],
		"v" => [CONTRACT_VERSIONS_VERSION]
	];
	BuilderDoc "builder" plain, |_d| Self::KEY.to_owned(), [];
	BuildTurnDoc "build_turns", |d| Self::key_for(&d.owner), [
		"last_turn" => [d.last_turn],
		"workspace" => d.workspaces.keys().map(|id| id.as_str())
	];
	ContractGrantDoc "contract_grants", |d| {
		let version = ContractVersionDoc::key_for(&d.workspace_id, &d.contract_id, d.number);
		format!("{version}/{}", crate::erasure::by(&d.recipient))
	}, [
		"workspace" => [d.workspace_id.as_str()],
		"recipient" => [crate::erasure::by(&d.recipient)],
		"by" => [d.granted_by.as_str()]
	];
	ContractRunDoc "contract_runs" together, |d| within(&d.workspace_id,&d.run.work_item_id), [
		"workspace" => [d.workspace_id.as_str()],
		"open" => d.run.ended_at.is_none().then_some(d.workspace_id.as_str()),
		"v" => [CONTRACT_RUNS_VERSION]
	];
	ContractEntryDoc "contract_history" together, |d| format!("{}/{}/{:020}",d.workspace_id,d.root,d.entry.number), [
		"workspace" => [d.workspace_id.as_str()],
		"root" => [d.root.as_str()]
	];
	ItemDoc "work_items" together, |d| within(&d.item.workspace_id, &d.item.id), [
		"workspace" => [d.item.workspace_id.as_str()],
		"key" => [within(&d.item.workspace_id, &d.item.key)],
		"status" => [word(d.item.status)],
		"open" => (!d.item.status.is_terminal()).then_some(1),
		"queued" => (d.item.status == Status::Queued).then(|| d.item.workspace_id.as_str()),
		"queued_for" => d.queued_for(),
		"assignee" => d.item.assignee.as_ref().map(assignee_id),
		"candidate" => d.candidates.iter().map(party_id).collect::<Vec<_>>(),
		"parent" => d.item.parent_id.as_ref().map(|id| id.as_str()),
		"checks" => d.item.checks_id.as_ref().map(|id| id.as_str()),
		"check_id" => d.item.checks_id.as_ref().map(|_| d.item.id.as_str()),
		"check_start" => d.item.checks_id.as_ref().map(|_| d.item.created_at.0.to_string()),
		"check_end" => d.item.checks_id.as_ref().and(d.item.closed_at).map(|at| at.0.to_string()),
		"check_role" => d.item.checks_id.as_ref().and(d.role()).map(|_| 1),
		"submitter" => d.item.checks_id.as_ref().and_then(|_| d.timing.as_ref()?.last_submitter.as_ref()).map(AgentId::as_str),
		"active_run" => d.item.run_id.as_ref().map(RunId::as_str),
		"speaking" => d.speaking_departments().map(DepartmentId::as_str).collect::<Vec<_>>(),
		"root" => [d.item.root_id.as_str()],
		"department" => d.item.department_id.as_ref().map(|id| id.as_str()),
		"project" => d.item.project_id.as_ref().map(|id| id.as_str()),
		"blocker" => d.item.blocked_by.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
		"involved" => d.parties(),
		"first" => d.first_id.as_ref().map(|id| id.as_str()),
		"wake" => d.wake_ms,
		// No older document has one, so it needs no new version.
		"telling" => d.telling.is_some().then_some(1),
		"due" => d.due().map(|t| t.0.as_millisecond()),
		"shard" => [shard(&d.item.workspace_id)],
		"label" => d.label_marks.clone().unwrap_or_default(),
		"closed_ms" => d.closed_ms(),
		"closed_agent" => d.closed_group(d.credited_agent().map(AgentId::as_str)),
		"closed_department" => d.closed_group(d.item.department_id.as_ref().map(DepartmentId::as_str)),
		"started_ms" => d.item.first_agent_started_at.map(|t| t.0.as_millisecond()),
		"credited" => d.credited_agent().map(|id| id.as_str()),
		"v" => [match (&d.label_marks, &d.timing) {
			(None, _) => ITEMS_WITHOUT_LABELS,
			(_, None) => ITEMS_WITH_LABELS,
			_ => ITEMS_VERSION,
		}]
	];
	RunDoc "runs", |d| within(&d.workspace_id, &d.run.id), [
		"item" => [d.run.work_item_id.as_str()],
		"active_holder" => (d.run.state == RunState::Active).then(|| party_id(&d.run.holder)),
		"active_runtime" => (d.run.state == RunState::Active).then(|| d.run.runtime_id.as_ref().map(|id| within(&d.workspace_id, id))).flatten(),
		"lease" => (d.run.state == RunState::Active).then(|| d.run.lease_expires_at.map(|t| t.0.as_millisecond())).flatten(),
		"shard" => [shard(&d.workspace_id)]
	];
	AskDoc "asks" together, |d| within(&d.workspace_id, &d.ask.id), [
		"workspace" => [d.workspace_id.as_str()],
		"item" => [d.place()],
		"review" => match (&d.ask.body, d.ask.state) {
			(AskBody::Review { .. }, AskState::Open | AskState::Answered) => d.ask.work_item_id.as_ref().map(WorkItemId::as_str),
			_ => None,
		},
		"review" => match (&d.ask.body, d.ask.state) {
			(AskBody::Review { .. }, AskState::Open) => d.ask.work_item_id.as_ref().map(open_review_key),
			_ => None,
		},
		"state" => [word(d.ask.state)],
		"to" => [party_id(&d.ask.to)],
		"line" => d.line.as_ref().map(|id| id.as_str()),
		"open_on" => d.open_on(),
		"open_to" => (d.ask.state == AskState::Open).then(|| party_id(&d.ask.to)),
		"untold" => (d.untold && d.ask.state == AskState::Open).then_some(d.workspace_id.as_str()),
		"late" => (d.ask.state == AskState::Open).then(|| d.ask.escalates_at.map(|t| t.0.as_millisecond())).flatten(),
		"shard" => [shard(&d.workspace_id)],
		"v" => [ASKS_VERSION]
	];
	GuidanceDoc "guidance" together, |d| within(&d.workspace_id, &d.guidance.id), [
		"item" => [d.guidance.work_item_id.as_str()],
		"line" => d.line.as_ref().map(|id| id.as_str()),
		"for_item" => (d.waits() && d.guidance.to.is_none()).then(|| d.guidance.work_item_id.as_str()),
		"for_agent" => d.guidance.to.as_ref().filter(|_| d.waits()).map(|id| id.as_str())
	];
	InboxDoc "inbox", |d| d.entry.id.to_string(), [
		"for" => [subject_key(&d.subject)],
		"for_state" => [format!("{}/{}", subject_key(&d.subject), word(d.entry.state))],
		"ask" => d.entry.ask_id.as_ref().map(|id| id.as_str())
	];
	LogDoc "logs", |d| Self::key_at(&d.workspace_id, &d.run_id, d.first), ["holder" => [d.holder.as_str()]];
	LogEndDoc "log_ends" plain, |d| within(&d.workspace_id, &d.run_id), [];
	WatchDoc "watches", |d| within(&d.workspace_id, format_args!("{}/{}", d.work_item_id, d.member_id)), [
		"item" => d.active.then_some(d.work_item_id.as_str())
	];
	CommentDoc "comments", |d| within(&d.workspace_id, &d.comment.id), ["item" => [d.comment.work_item_id.as_str()]];
	ArtifactDoc "artifacts", |d| within(&d.workspace_id, &d.artifact.id), ["item" => [d.artifact.work_item_id.as_str()]];
	HistoryDoc "history", |d| within(&d.workspace_id, format_args!("{}/{}/{:04}", d.work_item_id, String::from(d.entry.sequence), d.part)), [
		"item" => [d.work_item_id.as_str()]
	];
	EventDoc "events", |d| within(&d.event.workspaceid, String::from(d.event.sequence)), [
		"workspace" => [d.event.workspaceid.as_str()],
		"root" => d.about.as_ref().and_then(|about| about.root.as_ref()).map(|id| id.as_str()),
		"agent" => d.about.iter().flat_map(|about| &about.agents).map(|id| id.as_str()).collect::<Vec<_>>(),
		"type" => [within(&d.event.workspaceid, d.event.body.name())],
		"v" => [if d.about.is_some() { EVENTS_VERSION } else { EVENTS_WITHOUT_FILTERS }]
	];
	AuditDoc "audit", |d| d.record.id.to_string(), [
		"workspace" => d.workspace_id.as_ref().map(|id| id.as_str()),
		"outside" => d.workspace_id.is_none().then_some(1)
	];
	// Its only text is sealed on its own.
	ReplayDoc "replays" plain, |d| d.key.clone(), [
		"sealed" => [data_key(&d.sealed_body)],
		"expires" => [Scalar::Time(d.created_ms + REPLAY_MS)],
		"workspace" => d.workspace_id.as_ref().map(|id| id.as_str()),
		"by" => d.by.as_deref()
	];
	// All that is secret in it is sealed on its own.
	SessionDoc "board_sessions" plain, |d| d.key.clone(), [
		"sealed" => [data_key(&d.sealed_tokens)],
		"subject" => [d.subject.as_str()],
		"expires" => [Scalar::Time(d.expires_ms)]
	];
	DirectoryDoc "directory" plain, |_d| Self::KEY.to_owned(), [];
	OutageDoc "outages" plain, |_d| Self::KEY.to_owned(), [];
	KeptDoc "kept" plain, |d| d.workspace_id.to_string(), [];
	StreamDoc "streams", |d| d.runtime_id.to_string(), [];
	KeyUseDoc "key_uses" plain, |d| d.of.clone(), [];
	DataKeyDoc "data_keys" plain, |d| d.id.clone(), [];
	SealingDoc "sealing" plain, |_d| Self::KEY.to_owned(), [];
	// It was for labels only at first.
	MarkKeyDoc "label_keys", |_d| Self::KEY.to_owned(), [];
	KeptOutDoc "kept_out" together, |d| within(&d.workspace_id, &d.mark), [];
	ClearDoc "identity_clears", |d| d.key.clone(), [
		"unfinished" => (!d.done).then_some(1),
		// Negative, so that `at_most` finds the newest.
		"recent" => (d.clear == ClearIdentity::Everything).then_some(-d.received_ms),
		"expires" => d.done.then_some(Scalar::Time(d.received_ms + CLEAR_KEPT_MS)),
		"user" => match &d.clear { ClearIdentity::User(user) => Some(user.0.as_str()), _ => None }
	];
	ErasureListDoc "erasure_lists" plain, |_d| Self::KEY.to_owned(), [];
	ErasureDoc "erasures", |d| d.erasure.id.to_string(), [
		"unfinished" => (d.erasure.state != ErasureState::Done).then_some(1),
		"waits" => d.waits.then_some(1),
		"of" => d.erasure.member_id.as_ref().map(|id| within(&d.erasure.workspace_id, id))
	];
}
