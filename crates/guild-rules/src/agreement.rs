//! When a replica may say that MongoDB is away, and when one may end runs.
//!
//! A confirmation without MongoDB counts for one numbered list of replicas and needs the word of everyone on it.

#[cfg(verus_only)]
use vstd::prelude::*;

/// A replica speaks without MongoDB for so long, from before it asked for the list it last read.
#[cfg_attr(verus_only, verus_verify)]
pub const SPEAKS_S: u64 = 3600;
/// The longest time from the question to Valkey until the answer leaves for the worker.
#[cfg_attr(verus_only, verus_verify)]
pub const ANSWER_S: u64 = 10;
/// A replica that was on the list for longer than this knows that every confirmation from before is over.
#[cfg_attr(verus_only, verus_verify)]
pub const FORGOTTEN_S: u64 = 80 * 60;

/// Whether a replica may say for this list that MongoDB is away, and ask whether everyone does.
/// It has had no answer from MongoDB for `silent_s`. `since_read_s` counts from before it asked for the list.
#[cfg_attr(verus_only, verus_verify(dual_spec(speaks)))]
#[cfg_attr(verus_only, verus_spec(may =>
	ensures
		may == speaks(list, silent_up_to, silent_s, since_read_s),
		may ==> list > silent_up_to && silent_s >= 11 && since_read_s < SPEAKS_S,
))]
pub fn may_speak(list: u64, silent_up_to: u64, silent_s: u64, since_read_s: u64) -> bool {
	list > silent_up_to && silent_s >= 11 && since_read_s < SPEAKS_S
}

/// Whether a confirmation may still leave for the worker. Ask right before that.
/// Both times are from the same clock, and `since_read_s` is from the read that counted when Valkey was asked.
#[cfg_attr(verus_only, verus_verify(dual_spec(answers)))]
#[cfg_attr(verus_only, verus_spec(may =>
	ensures
		may == answers(since_read_s, since_asked_s),
		may ==> since_read_s < SPEAKS_S + ANSWER_S,
))]
pub fn may_answer(since_read_s: u64, since_asked_s: u64) -> bool {
	since_asked_s < ANSWER_S && since_read_s < SPEAKS_S + ANSWER_S
}

/// A replica that knows of this list never speaks for an older one again.
#[cfg_attr(verus_only, verus_spec(up_to =>
	ensures
		up_to == silent_up_to || number > 0 && up_to == number - 1,
		up_to >= silent_up_to,
		number > 0 ==> up_to >= number - 1,
))]
pub fn after_read(silent_up_to: u64, number: u64) -> u64 {
	if number > 0 && number - 1 > silent_up_to { number - 1 } else { silent_up_to }
}

/// Whether a replica on the newest list may end runs. `since` is the first list that it is on, and `waited_s` counts
/// from when it knew that a majority of MongoDB had that list.
#[cfg_attr(verus_only, verus_verify(dual_spec(ends)))]
#[cfg_attr(verus_only, verus_spec(may =>
	ensures may == ends(dead_below, since, waited_s),
))]
pub fn may_end(dead_below: u64, since: u64, waited_s: Option<u64>) -> bool {
	dead_below >= since
		|| match waited_s {
			Some(waited) => waited > FORGOTTEN_S,
			None => false,
		}
}
