use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ErrorCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
	/// Written down. Nobody is offered it.
	Backlog,
	/// Waiting for a claim. Blockers, a start time or a missing assignee can still hold it.
	Queued,
	/// One run holds it.
	Working,
	/// Paused with no run. `waiting_for` says what ends the pause.
	Waiting,
	/// A result was submitted and a reviewer has not decided.
	InReview,
	Completed,
	Failed,
	Canceled,
	/// Whoever is answerable decided the work should not be done.
	Rejected,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// The same names in `guild_rules`, where the table is. Naming each once keeps the two from being mixed up.
macro_rules! as_in_the_rules {
	($name:ident: $count:literal, $($value:ident)*) => {
		impl $name {
			pub const ALL: [Self; $count] = [$(Self::$value),*];

			/// Nothing for a value that this build does not know.
			pub fn rule(self) -> Option<guild_rules::$name> {
				match self {
					$(Self::$value => Some(guild_rules::$name::$value),)*
					Self::Unknown => None,
				}
			}
		}

		impl From<guild_rules::$name> for $name {
			fn from(value: guild_rules::$name) -> Self {
				match value {
					$(guild_rules::$name::$value => Self::$value,)*
				}
			}
		}
	};
}

as_in_the_rules!(Status: 9, Backlog Queued Working Waiting InReview Completed Failed Canceled Rejected);
as_in_the_rules!(Cause: 24, Start Shelve Claim Submit SubmitForReview Approve RequestChanges Pause Resume HandOff
	Release LeaseExpired RetryableFailure PermanentFailure Reassign LimitReached BlockerFailed Declined Unclaimed
	AssigneeGone NoReviewer Restart Cancel Reject);

impl Status {
	/// False for a status that this build does not know, although the work can be over. `is_over` of the work item, or of
	/// the one in an event, knows it.
	pub fn is_terminal(self) -> bool {
		matches!(self, Self::Completed | Self::Failed | Self::Canceled | Self::Rejected)
	}

	/// The A2A 1.0 `TaskState` that a client of that protocol sees.
	pub fn a2a(self, needs_authorization: bool) -> &'static str {
		match self {
			Self::Backlog | Self::Queued => "TASK_STATE_SUBMITTED",
			Self::Working | Self::InReview | Self::Unknown => "TASK_STATE_WORKING",
			Self::Waiting if needs_authorization => "TASK_STATE_AUTH_REQUIRED",
			Self::Waiting => "TASK_STATE_INPUT_REQUIRED",
			Self::Completed => "TASK_STATE_COMPLETED",
			Self::Failed => "TASK_STATE_FAILED",
			Self::Canceled => "TASK_STATE_CANCELED",
			Self::Rejected => "TASK_STATE_REJECTED",
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
	Start,
	Shelve,
	Claim,
	Submit,
	SubmitForReview,
	Approve,
	RequestChanges,
	Pause,
	Resume,
	HandOff,
	Release,
	LeaseExpired,
	RetryableFailure,
	PermanentFailure,
	Reassign,
	LimitReached,
	BlockerFailed,
	Declined,
	/// Nobody claimed it within `max_unclaimed_seconds`.
	Unclaimed,
	/// The assignee left, was archived or lost its runtime.
	AssigneeGone,
	/// Nobody who may review the result is left.
	NoReviewer,
	/// Guidance was sent with `restart`, or the agent moved, was archived or lost its runtime. Or it belongs to the
	/// workspace, which has a new owner.
	Restart,
	Cancel,
	Reject,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

pub struct Transition {
	pub from: Status,
	pub cause: Cause,
	pub to: Status,
	pub by: &'static str,
}

const HOLDER: &str = "The holder, with the current fence";
const LAST_HOLDER: &str =
	"The holder of the latest run, if a stop of the workspace ended that run and the stop still lasts";
const GUILD: &str = "Guild";
const PLANNER: &str = "The originator, the department leader, an admin or the agent that holds the parent";
const DECIDER: &str = "The originator, the department leader, an admin or the agent that holds the parent. A signed-in person if a decision is open";
const REVIEWER: &str = "The reviewer, by answering the review ask";
const LOST_HOLDER: &str = "Guild when the holder can no longer continue work with `on_failure` set to `end`";

/// Who may take each step, in the order of the published table. `Cancel` and `Reject` are absent. They apply
/// to every status that is not terminal, so [`transitions`] adds them.
const WHO: &[(Status, Cause, &str)] = &[
	(Status::Backlog, Cause::Start, PLANNER),
	(Status::Backlog, Cause::PermanentFailure, LOST_HOLDER),
	(
		Status::Failed,
		Cause::Start,
		"The originator, the department leader or an admin, as a signed-in person, unless `on_failure` is `end`",
	),
	(Status::Queued, Cause::Shelve, "The originator, the department leader or an admin"),
	(Status::Queued, Cause::Claim, "The assignee, or a member of the assigned `open` department"),
	(
		Status::Queued,
		Cause::Reassign,
		"The originator, the department leader, an admin or the agent that holds the parent. Also the assignee who declines, or Guild, when it goes back to the leader",
	),
	(Status::Queued, Cause::BlockerFailed, GUILD),
	(Status::Queued, Cause::Declined, "The assignee, when no leader can route the work item again"),
	(Status::Queued, Cause::Unclaimed, "Guild, when no leader can route the work item again"),
	(Status::Queued, Cause::AssigneeGone, "Guild, when no leader can route the work item again"),
	(Status::Queued, Cause::LimitReached, GUILD),
	(Status::Queued, Cause::Submit, LAST_HOLDER),
	(Status::Queued, Cause::SubmitForReview, LAST_HOLDER),
	(
		Status::Queued,
		Cause::PermanentFailure,
		"The latest holder during a workspace stop, or Guild when started work with `on_failure` set to `end` cannot continue",
	),
	(Status::Working, Cause::Submit, HOLDER),
	(Status::Working, Cause::SubmitForReview, HOLDER),
	(Status::Working, Cause::Pause, HOLDER),
	(Status::Working, Cause::HandOff, HOLDER),
	(Status::Working, Cause::Release, HOLDER),
	(Status::Working, Cause::LeaseExpired, GUILD),
	(Status::Working, Cause::RetryableFailure, HOLDER),
	(
		Status::Working,
		Cause::PermanentFailure,
		"The holder with the current fence, or Guild when a run is lost with `on_failure` set to `end`",
	),
	(Status::Working, Cause::Reassign, PLANNER),
	(Status::Working, Cause::Restart, "Whoever may send guidance, move the agent or remove it"),
	(Status::Working, Cause::LimitReached, GUILD),
	(
		Status::Waiting,
		Cause::Resume,
		"Guild when the wait ends, the runtime that paused, or a signed-in person. For a time pause, the originator, the department leader, an admin or the agent holding the parent can also send guidance with `restart`",
	),
	(Status::Waiting, Cause::Reassign, DECIDER),
	(Status::Waiting, Cause::PermanentFailure, LOST_HOLDER),
	(Status::Waiting, Cause::Approve, "The person who accepts the last result when Guild stopped"),
	(Status::InReview, Cause::Approve, REVIEWER),
	(Status::InReview, Cause::RequestChanges, REVIEWER),
	(Status::InReview, Cause::LimitReached, GUILD),
	(Status::InReview, Cause::NoReviewer, GUILD),
];

/// The published table. Where a step leads comes from [`next`], and a test says that none is missing.
pub fn transitions() -> impl Iterator<Item = Transition> {
	let closes = Status::ALL.into_iter().flat_map(|from| {
		let who = if from == Status::Waiting { DECIDER } else { PLANNER };
		let cancel = match from {
			Status::Waiting => {
				"The originator, also with a member key. Other planners need a signed-in person if a decision is open"
			}
			Status::Queued => "A planner, or Guild when a blocker fails and `blocker_failed` is `cancel`",
			_ => who,
		};
		[(from, Cause::Cancel, cancel), (from, Cause::Reject, who)]
	});
	let rows = WHO.iter().copied().chain(closes);
	rows.filter_map(|(from, cause, by)| next(from, cause).ok().map(|to| Transition { from, cause, to, by }))
}

/// `guild_rules::next`, which is proved. The service takes its steps there too.
pub fn next(from: Status, cause: Cause) -> Result<Status, ErrorCode> {
	let to = from.rule().zip(cause.rule()).and_then(|(from, cause)| guild_rules::next(from, cause));
	to.map(Status::from).ok_or(ErrorCode::InvalidState)
}

#[cfg(test)]
mod tests {
	use std::collections::HashSet;

	use super::*;

	#[test]
	fn a_status_and_cause_lead_to_one_place() {
		let mut seen = HashSet::new();
		for t in transitions() {
			assert!(seen.insert((t.from, t.cause)), "{:?} on {:?} is listed twice", t.from, t.cause);
		}
	}

	#[test]
	fn the_table_has_every_step_that_the_rules_allow_and_no_other() {
		let allowed = Status::ALL.into_iter().flat_map(|from| Cause::ALL.map(|cause| (from, cause)));
		let allowed: HashSet<_> = allowed.filter(|(from, cause)| next(*from, *cause).is_ok()).collect();
		let listed: HashSet<_> = transitions().map(|t| (t.from, t.cause)).collect();
		assert_eq!(listed, allowed);
		// A row that the rules refuse would only disappear.
		assert!(WHO.iter().all(|(from, cause, _)| allowed.contains(&(*from, *cause))));
	}

	#[test]
	fn closed_work_stays_closed_unless_a_person_starts_failed_work_again() {
		let moves: Vec<_> = transitions().filter(|t| t.from.is_terminal()).map(|t| (t.from, t.cause, t.to)).collect();
		assert_eq!(moves, [(Status::Failed, Cause::Start, Status::Queued)]);
	}

	#[test]
	fn every_open_status_can_reach_completion_and_is_reachable() {
		let reaches = |start: Status| {
			let mut seen = HashSet::from([start]);
			let mut open = vec![start];
			while let Some(at) = open.pop() {
				for t in transitions().filter(|t| t.from == at) {
					if seen.insert(t.to) {
						open.push(t.to);
					}
				}
			}
			seen
		};
		for status in Status::ALL {
			assert!(reaches(Status::Backlog).contains(&status), "{status:?} is unreachable");
			assert!(status.is_terminal() || reaches(status).contains(&Status::Completed), "{status:?} is a dead end");
		}
	}
}
