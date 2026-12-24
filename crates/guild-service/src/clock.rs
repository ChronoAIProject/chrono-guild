//! Time that also passes while the machine is suspended.

use rustix::time::{ClockId, clock_gettime};

/// On Linux, `std::time::Instant` stands still during a suspension.
#[cfg(target_os = "linux")]
const CLOCK: ClockId = ClockId::Boottime;
#[cfg(not(target_os = "linux"))]
const CLOCK: ClockId = ClockId::Monotonic;

const SECOND: i64 = 1_000_000_000;

/// In nanoseconds of that clock.
#[derive(Clone, Copy, Debug)]
pub struct Moment(i64);

impl Moment {
	pub fn now() -> Self {
		let now = clock_gettime(CLOCK);
		Self(now.tv_sec * SECOND + now.tv_nsec)
	}

	pub fn seconds_since(self) -> u64 {
		((Self::now().0 - self.0) / SECOND).unsigned_abs()
	}

	/// It can lie before the machine started, as on a new one that runs the tests.
	#[cfg(test)]
	pub fn before(self, seconds: i64) -> Self {
		Self(self.0 - seconds * SECOND)
	}
}
