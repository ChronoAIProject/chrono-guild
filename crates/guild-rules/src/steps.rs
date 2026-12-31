//! The steps of a work item. The contract publishes this table, and the service takes every step here.

#[cfg(verus_only)]
use vstd::prelude::*;

/// As in the contract, which adds the wire format and the value for newer builds.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
	Backlog,
	Queued,
	Working,
	Waiting,
	InReview,
	Completed,
	Failed,
	Canceled,
	Rejected,
}

/// As in the contract.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
	Unclaimed,
	AssigneeGone,
	NoReviewer,
	Restart,
	Cancel,
	Reject,
}

/// What decides who may act on a work item.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Work {
	pub status: Status,
	/// Whether a run holds it.
	pub held: bool,
	/// Of the latest run. Zero stands for an item that nobody has claimed. Wire fences fit in 53 bits.
	pub fence: u64,
}

/// Where a cause leads, or nothing if it cannot happen in this status.
///
/// Closed work changes in one case only: someone starts failed work again. Only a claim makes an item
/// working, and only from the queue. Whatever is still open can be canceled or rejected. Queued work can get
/// the outcome of its latest run, if [`accepts_outcome`](crate::accepts_outcome) says so.
#[cfg_attr(verus_only, verus_verify(dual_spec(leads_to)))]
#[cfg_attr(verus_only, verus_spec(to =>
	ensures
		to == leads_to(from, cause),
		closed(from) && to is Some ==> from is Failed && cause is Start && to == Some(Status::Queued),
		to == Some(Status::Working) ==> from is Queued && cause is Claim,
		!closed(from) && cause is Cancel ==> to == Some(Status::Canceled),
		!closed(from) && cause is Reject ==> to == Some(Status::Rejected),
))]
pub fn next(from: Status, cause: Cause) -> Option<Status> {
	match (from, cause) {
		(Status::Completed | Status::Canceled | Status::Rejected, _) => None,
		(Status::Failed, Cause::Start) => Some(Status::Queued),
		(Status::Failed, _) => None,
		(_, Cause::Cancel) => Some(Status::Canceled),
		(_, Cause::Reject) => Some(Status::Rejected),
		(Status::Backlog, Cause::Start) => Some(Status::Queued),
		(Status::Backlog | Status::Waiting, Cause::PermanentFailure) => Some(Status::Failed),
		(Status::Queued, cause) => match cause {
			Cause::Shelve => Some(Status::Backlog),
			Cause::Claim => Some(Status::Working),
			Cause::Reassign => Some(Status::Queued),
			Cause::BlockerFailed | Cause::Declined | Cause::Unclaimed | Cause::AssigneeGone | Cause::LimitReached => {
				Some(Status::Waiting)
			}
			Cause::Submit => Some(Status::Completed),
			Cause::SubmitForReview => Some(Status::InReview),
			Cause::PermanentFailure => Some(Status::Failed),
			_ => None,
		},
		(Status::Working, cause) => match cause {
			Cause::Submit => Some(Status::Completed),
			Cause::SubmitForReview => Some(Status::InReview),
			Cause::PermanentFailure => Some(Status::Failed),
			Cause::Pause | Cause::LimitReached => Some(Status::Waiting),
			Cause::HandOff
			| Cause::Release
			| Cause::LeaseExpired
			| Cause::RetryableFailure
			| Cause::Reassign
			| Cause::Restart => Some(Status::Queued),
			_ => None,
		},
		(Status::Waiting, Cause::Resume | Cause::Reassign) => Some(Status::Queued),
		(Status::Waiting | Status::InReview, Cause::Approve) => Some(Status::Completed),
		(Status::InReview, Cause::RequestChanges) => Some(Status::Queued),
		(Status::InReview, Cause::LimitReached | Cause::NoReviewer) => Some(Status::Waiting),
		_ => None,
	}
}

/// The item after this step. There is none if the cause cannot happen now, or if no fence is left.
///
/// A run holds the item exactly while it is working, also if the item was wrong before. A new holder has a
/// higher fence than everyone before. No other step changes the fence.
#[cfg_attr(verus_only, verus_spec(to =>
	ensures
		to matches Some(to) ==> steps(work, cause, to),
		to is None ==> leads_to(work.status, cause) is None || (cause is Claim && work.fence == u64::MAX),
))]
pub fn step(work: Work, cause: Cause) -> Option<Work> {
	let status = next(work.status, cause)?;
	let held = matches!(status, Status::Working);
	let fence = if held { work.fence.checked_add(1)? } else { work.fence };
	Some(Work { status, held, fence })
}

#[cfg(verus_only)]
verus! {

pub open spec fn closed(status: Status) -> bool {
	status is Completed || status is Failed || status is Canceled || status is Rejected
}

/// A run holds the item exactly while it is working.
pub open spec fn sound(work: Work) -> bool {
	work.held == (work.status is Working)
}

/// Whether the item still belongs to the run that got this fence.
pub open spec fn belongs_to(work: Work, fence: u64) -> bool {
	work.held && work.fence == fence
}

/// What `step` promises about one step.
pub open spec fn steps(from: Work, cause: Cause, to: Work) -> bool {
	&&& leads_to(from.status, cause) == Some(to.status)
	&&& sound(to)
	&&& if to.held { to.fence > from.fence } else { to.fence == from.fence }
}

/// Any number of steps, one after the other.
pub open spec fn history(states: Seq<Work>, causes: Seq<Cause>) -> bool {
	&&& states.len() == causes.len() + 1
	&&& forall|i: int| 0 <= i < causes.len() ==> #[trigger] steps(states[i], causes[i], states[i + 1])
}

/// After any number of steps, a run holds the item exactly while it is working. Fences never went down.
/// Whoever had the item before, with this fence or an earlier one, has lost it for good.
proof fn a_lost_item_never_comes_back(states: Seq<Work>, causes: Seq<Cause>)
	requires
		history(states, causes),
		causes.len() > 0,
	ensures
		sound(states.last()),
		states.last().fence >= states[0].fence,
		forall|fence: u64| fence <= states[0].fence ==> !belongs_to(states.last(), fence),
	decreases causes.len(),
{
	let last = causes.len() - 1;
	assert(steps(states[last], causes[last], states[last + 1]));
	if last > 0 {
		let (before, why) = (states.drop_last(), causes.drop_last());
		assert forall|i: int| 0 <= i < last implies #[trigger] steps(before[i], why[i], before[i + 1]) by {
			assert(steps(states[i], causes[i], states[i + 1]));
		}
		a_lost_item_never_comes_back(before, why);
	}
}

/// If the fence is the same after any number of steps, nobody has had the item in between.
proof fn nobody_had_it_since(states: Seq<Work>, causes: Seq<Cause>)
	requires
		history(states, causes),
		states.last().fence == states[0].fence,
	ensures
		forall|i: int| 0 < i < states.len() ==> !(#[trigger] states[i]).held,
	decreases causes.len(),
{
	if causes.len() > 0 {
		let last = causes.len() - 1;
		assert(steps(states[last], causes[last], states[last + 1]));
		let (before, why) = (states.drop_last(), causes.drop_last());
		assert forall|i: int| 0 <= i < last implies #[trigger] steps(before[i], why[i], before[i + 1]) by {
			assert(steps(states[i], causes[i], states[i + 1]));
		}
		if last > 0 {
			a_lost_item_never_comes_back(before, why);
		}
		nobody_had_it_since(before, why);
		assert forall|i: int| 0 < i < states.len() implies !(#[trigger] states[i]).held by {
			if i < last + 1 {
				assert(states[i] == before[i]);
			}
		}
	}
}

/// Closed work has no history after it, except failed work that someone starts again.
proof fn closed_work_stays_closed(states: Seq<Work>, causes: Seq<Cause>)
	requires
		history(states, causes),
		closed(states[0].status),
	ensures
		causes.len() == 0 || (states[0].status is Failed && causes[0] is Start && states[1].status is Queued),
{
	if causes.len() > 0 {
		let first = 0int;
		assert(steps(states[first], causes[first], states[first + 1]));
	}
}

/// Where these causes lead, one after the other.
pub open spec fn follow(from: Status, causes: Seq<Cause>) -> Option<Status>
	decreases causes.len(),
{
	if causes.len() == 0 {
		Some(from)
	} else {
		match leads_to(from, causes[0]) {
			Some(to) => follow(to, causes.drop_first()),
			None => None,
		}
	}
}

/// New work can come to every status. So every line of the table can happen.
proof fn every_status_is_reached(to: Status)
	ensures
		exists|causes: Seq<Cause>| follow(Status::Backlog, causes) == Some(to),
{
	reveal_with_fuel(follow, 4);
	let claimed = seq![Cause::Start, Cause::Claim];
	let causes = match to {
		Status::Backlog => seq![],
		Status::Queued => seq![Cause::Start],
		Status::Working => claimed,
		Status::Waiting => claimed.push(Cause::Pause),
		Status::InReview => claimed.push(Cause::SubmitForReview),
		Status::Completed => claimed.push(Cause::Submit),
		Status::Failed => claimed.push(Cause::PermanentFailure),
		Status::Canceled => seq![Cause::Cancel],
		Status::Rejected => seq![Cause::Reject],
	};
	assert(follow(Status::Backlog, causes) == Some(to));
}

} // verus!
