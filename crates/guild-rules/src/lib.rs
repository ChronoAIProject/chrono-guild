//! Decisions made inside the service. Verus checks the contracts on these same functions.

#[cfg(verus_only)]
use vstd::prelude::*;

/// A working item cannot be claimed, even by a previous candidate.
#[cfg_attr(verus_only, verus_spec(allowed =>
	ensures allowed == (queued && offered),
))]
pub fn may_claim(queued: bool, offered: bool) -> bool {
	queued && offered
}

/// Zero stands for an item with no previous claim. Wire fences fit in 53 bits.
#[cfg_attr(verus_only, verus_spec(next =>
	requires previous < u64::MAX,
	ensures next == previous + 1, next > previous,
))]
pub fn next_fence(previous: u64) -> u64 {
	previous + 1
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

/// Wait longer than the gap that marks an outage. Stop at one hour of silence.
#[cfg_attr(verus_only, verus_spec(away =>
	ensures away == (11 <= silent_seconds < 3600),
))]
pub fn database_away(silent_seconds: u64) -> bool {
	(11..3600).contains(&silent_seconds)
}

/// The remaining time for an expired lease, measured from the end of a recorded outage.
/// The database clock supplies both timestamps. A possible confirmation counts as a heartbeat.
/// The proof covers timestamps from the Unix epoch through the last millisecond of year 9999.
#[cfg_attr(verus_only, verus_spec(left =>
	requires
		0 <= end_ms <= 253_402_300_799_999,
		0 <= now_ms <= 253_402_300_799_999,
	ensures
		left.is_some() == ((confirmed || !used_for_another) && now_ms < end_ms + seconds * 1000),
		left matches Some(ms) ==> ms > 0 && now_ms + ms == end_ms + seconds * 1000,
))]
pub fn extra_lease_ms(end_ms: i64, seconds: u32, now_ms: i64, used_for_another: bool, confirmed: bool) -> Option<i64> {
	if !confirmed && used_for_another {
		return None;
	}
	let left = end_ms + i64::from(seconds) * 1000 - now_ms;
	if left > 0 { Some(left) } else { None }
}
