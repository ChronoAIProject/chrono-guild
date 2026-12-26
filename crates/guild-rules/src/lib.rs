//! Decisions made inside the service. Verus checks the contracts on these same functions.

// For the promises about loops. Only Verus sees it.
#![cfg_attr(verus_only, feature(proc_macro_hygiene))]

pub mod leases;
pub mod limits;
pub mod members;
mod meters;
pub mod positions;
pub mod rates;
pub mod roles;
pub mod spend;
mod steps;
pub mod switches;

#[cfg(verus_only)]
use vstd::prelude::*;

pub use meters::{Kind, PARTS, Part, add, next_room_at, room_at, used};
pub use steps::{Cause, Status, Work, next, step};

/// A working item cannot be claimed, even by a previous candidate.
#[cfg_attr(verus_only, verus_spec(allowed =>
	ensures allowed == (queued && offered),
))]
pub fn may_claim(queued: bool, offered: bool) -> bool {
	queued && offered
}

/// Only the run log has a grace period. The fence still applies during it.
#[cfg_attr(verus_only, verus_spec(accepted =>
	requires 0 <= grace_seconds <= 60, ended_ms <= 253_402_300_799_999,
	ensures
		accepted == (supplied == current && (active || now_ms < ended_ms + grace_seconds * 1000)),
		supplied < current ==> !accepted,
))]
pub fn accepts_run(current: u64, supplied: u64, active: bool, ended_ms: i64, grace_seconds: i64, now_ms: i64) -> bool {
	let over = !active && ended_ms + grace_seconds * 1000 <= now_ms;
	!over && current == supplied
}

/// Whether the outcome of a run counts that a stop of the workspace has ended. The stop can end the run before
/// Guild hears that the work is finished. While the stop lasts, nobody can claim, and the same fence says that
/// nobody did.
#[cfg_attr(verus_only, verus_spec(accepted =>
	ensures
		accepted == (ended_by_this_stop && queued && supplied == of_run && of_run == latest),
		supplied < latest ==> !accepted,
))]
pub fn accepts_outcome(ended_by_this_stop: bool, queued: bool, latest: u64, of_run: u64, supplied: u64) -> bool {
	ended_by_this_stop && queued && supplied == of_run && of_run == latest
}
