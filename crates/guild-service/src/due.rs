//! When this replica must next look for each kind of timed work, so that it need not ask the database all the
//! time.
//!
//! A look finds what is due and what will be within [`AHEAD_MS`]. Until the next one, only a commit can bring
//! something earlier. This replica knows the times in its own commits, and hears a signal after those of the
//! others. A signal that gets lost delays work until the next look and loses none.

use std::sync::Mutex;

use crate::docs::*;
use crate::store::Doc;

/// The longest time between two looks.
pub const AHEAD_MS: i64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timed {
	Lease,
	Wake,
	/// Work that waits for one that was closed.
	Telling,
	LateAsk,
	Overdue,
	Sweep,
	Queue,
	Schedule,
	Retry,
}

impl Timed {
	pub const ALL: [Self; 9] = [
		Self::Lease,
		Self::Wake,
		Self::Telling,
		Self::LateAsk,
		Self::Overdue,
		Self::Sweep,
		Self::Queue,
		Self::Schedule,
		Self::Retry,
	];

	/// The kind of document, and its search field with the time. Work that is due at once has a 1 there.
	pub fn field(self) -> (&'static str, &'static str) {
		match self {
			Self::Lease => (RunDoc::NAME, "lease"),
			Self::Wake => (ItemDoc::NAME, "wake"),
			Self::Telling => (ItemDoc::NAME, "telling"),
			Self::LateAsk => (AskDoc::NAME, "late"),
			Self::Overdue => (ItemDoc::NAME, "due"),
			Self::Sweep => (crate::meters::MeterDoc::NAME, "sweep"),
			Self::Queue => (crate::queues::QueueDoc::NAME, "due"),
			Self::Schedule => (TriggerDoc::NAME, "fire"),
			Self::Retry => (ConnectionDoc::NAME, "retry"),
		}
	}

	/// For the log.
	pub fn name(self) -> &'static str {
		match self {
			Self::Lease => "lease",
			Self::Wake => "wake",
			Self::Telling => "blocker",
			Self::LateAsk => "ask",
			Self::Overdue => "overdue",
			Self::Sweep => "sweep",
			Self::Queue => "queue",
			Self::Schedule => "schedule",
			Self::Retry => "retry",
		}
	}
}

/// The next look for each kind, in milliseconds since 1970.
#[derive(Default)]
pub struct Due(Mutex<[i64; Timed::ALL.len()]>);

impl Due {
	/// Whether it is time to look. If so, whoever asks must look now, and say with `expect` what comes next.
	pub fn take(&self, timed: Timed, now_ms: i64) -> bool {
		let mut next = self.0.lock().expect("no holder panics");
		let next = &mut next[timed as usize];
		// It is never later than that, unless the clock was set back.
		let due = *next <= now_ms || *next > now_ms + AHEAD_MS;
		if due {
			// Before the look, so that a commit which the look does not see any more can bring it forward.
			*next = now_ms + AHEAD_MS;
		}
		due
	}

	/// Something will be due at this time.
	pub fn expect(&self, timed: Timed, at_ms: i64) {
		let mut next = self.0.lock().expect("no holder panics");
		let next = &mut next[timed as usize];
		*next = at_ms.min(*next);
	}

	/// Something new may be due, and nobody knows what.
	pub fn look_at_all(&self) {
		*self.0.lock().expect("no holder panics") = Default::default();
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_look_comes_at_the_first_time_that_someone_named() {
		let due = Due::default();
		let looks = |timed: Timed, now: i64| due.take(timed, now);
		assert!(looks(Timed::Lease, 1_000), "nobody has looked yet");
		assert!(!looks(Timed::Lease, 1_000) && !looks(Timed::Lease, 5_999));
		assert!(looks(Timed::Lease, 6_000), "in case a signal was lost");
		due.expect(Timed::Lease, 8_000);
		due.expect(Timed::Lease, 9_000);
		due.expect(Timed::Wake, 7_000);
		assert!(!looks(Timed::Lease, 7_999));
		assert!(looks(Timed::Lease, 8_000));
		// While a look goes on, a signal comes. The look itself found something later.
		due.look_at_all();
		due.expect(Timed::Lease, 12_000);
		assert!(looks(Timed::Lease, 8_250));
		assert!(looks(Timed::Lease, 1_000), "the clock was set back");
		assert!(!looks(Timed::Lease, 1_250));
	}
}
