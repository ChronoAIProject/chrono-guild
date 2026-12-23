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

impl Status {
	pub const ALL: [Self; 9] = [
		Self::Backlog,
		Self::Queued,
		Self::Working,
		Self::Waiting,
		Self::InReview,
		Self::Completed,
		Self::Failed,
		Self::Canceled,
		Self::Rejected,
	];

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
	/// Guidance was sent with `restart`, or the agent moved, was archived or lost its runtime.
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
const GUILD: &str = "Guild";
const PLANNER: &str = "The originator, the department leader or an admin";
const DECIDER: &str = "The originator, the department leader or an admin. A signed-in person if a decision is open";
const REVIEWER: &str = "The reviewer, by answering the review ask";

const fn go(from: Status, cause: Cause, to: Status, by: &'static str) -> Transition {
	Transition { from, cause, to, by }
}

/// `Cancel` and `Reject` are absent. They apply to every status that is not terminal, so
/// [`transitions`] generates them.
const MOVES: &[Transition] = &[
	go(Status::Backlog, Cause::Start, Status::Queued, PLANNER),
	go(
		Status::Failed,
		Cause::Start,
		Status::Queued,
		"The originator, the department leader or an admin, as a signed-in person",
	),
	go(Status::Queued, Cause::Shelve, Status::Backlog, PLANNER),
	go(Status::Queued, Cause::Claim, Status::Working, "The assignee, or a member of the assigned `open` department"),
	go(
		Status::Queued,
		Cause::Reassign,
		Status::Queued,
		"The originator, the department leader or an admin. Also the assignee who declines, or Guild, when it goes back to the leader",
	),
	go(Status::Queued, Cause::BlockerFailed, Status::Waiting, GUILD),
	go(Status::Queued, Cause::Declined, Status::Waiting, "The assignee, when no leader can route the work item again"),
	go(Status::Queued, Cause::Unclaimed, Status::Waiting, "Guild, when no leader can route the work item again"),
	go(Status::Queued, Cause::AssigneeGone, Status::Waiting, "Guild, when no leader can route the work item again"),
	go(Status::Queued, Cause::LimitReached, Status::Waiting, GUILD),
	go(Status::Working, Cause::Submit, Status::Completed, HOLDER),
	go(Status::Working, Cause::SubmitForReview, Status::InReview, HOLDER),
	go(Status::Working, Cause::Pause, Status::Waiting, HOLDER),
	go(Status::Working, Cause::HandOff, Status::Queued, HOLDER),
	go(Status::Working, Cause::Release, Status::Queued, HOLDER),
	go(Status::Working, Cause::LeaseExpired, Status::Queued, GUILD),
	go(Status::Working, Cause::RetryableFailure, Status::Queued, HOLDER),
	go(Status::Working, Cause::PermanentFailure, Status::Failed, HOLDER),
	go(Status::Working, Cause::Reassign, Status::Queued, PLANNER),
	go(Status::Working, Cause::Restart, Status::Queued, "Whoever may send guidance, move the agent or remove it"),
	go(Status::Working, Cause::LimitReached, Status::Waiting, GUILD),
	go(
		Status::Waiting,
		Cause::Resume,
		Status::Queued,
		"Guild when the wait ends, the runtime that paused, or a signed-in person",
	),
	go(Status::Waiting, Cause::Reassign, Status::Queued, DECIDER),
	go(Status::Waiting, Cause::Approve, Status::Completed, "The person who accepts the last result when Guild stopped"),
	go(Status::InReview, Cause::Approve, Status::Completed, REVIEWER),
	go(Status::InReview, Cause::RequestChanges, Status::Queued, REVIEWER),
	go(Status::InReview, Cause::LimitReached, Status::Waiting, GUILD),
	go(Status::InReview, Cause::NoReviewer, Status::Waiting, GUILD),
];

pub fn transitions() -> impl Iterator<Item = Transition> {
	let closes = Status::ALL.into_iter().filter(|s| !s.is_terminal()).flat_map(|from| {
		[go(from, Cause::Cancel, Status::Canceled, PLANNER), go(from, Cause::Reject, Status::Rejected, PLANNER)]
	});
	MOVES.iter().map(|t| go(t.from, t.cause, t.to, t.by)).chain(closes)
}

pub fn next(from: Status, cause: Cause) -> Result<Status, ErrorCode> {
	transitions().find(|t| t.from == from && t.cause == cause).map(|t| t.to).ok_or(ErrorCode::InvalidState)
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
