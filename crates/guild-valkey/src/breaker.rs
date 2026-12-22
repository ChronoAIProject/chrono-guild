use std::{
	collections::VecDeque,
	sync::Mutex,
	time::{Duration, Instant},
};

const FAILURES: usize = 5;
const WITHIN: Duration = Duration::from_secs(10);
const TRY_EVERY: Duration = Duration::from_secs(2);

/// Stops calls to a server that fails, so that a request does not wait for it each time.
#[derive(Default)]
pub struct Breaker(Mutex<State>);

#[derive(Default)]
struct State {
	failures: VecDeque<Instant>,
	/// Set while it is open. One call may go through at this time.
	next_try: Option<Instant>,
}

impl Breaker {
	pub fn is_closed(&self) -> bool {
		self.state().next_try.is_none()
	}

	pub fn may_call(&self) -> bool {
		let mut state = self.state();
		match state.next_try {
			Some(at) if at > Instant::now() => false,
			Some(_) => {
				state.next_try = Some(Instant::now() + TRY_EVERY);
				true
			}
			None => true,
		}
	}

	/// Returns whether this closed it.
	pub fn worked(&self) -> bool {
		let mut state = self.state();
		let was_open = state.next_try.take().is_some();
		if was_open {
			state.failures.clear();
		}
		was_open
	}

	/// Returns whether this opened it.
	pub fn failed(&self) -> bool {
		let mut state = self.state();
		let now = Instant::now();
		state.failures.push_back(now);
		while state.failures.front().is_some_and(|at| now - *at > WITHIN) {
			state.failures.pop_front();
		}
		let opens = state.next_try.is_none() && state.failures.len() >= FAILURES;
		if opens {
			state.next_try = Some(now + TRY_EVERY);
		}
		opens
	}

	fn state(&self) -> std::sync::MutexGuard<'_, State> {
		self.0.lock().expect("no holder panics")
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn it_opens_after_five_failures_and_closes_after_one_success() {
		let breaker = Breaker::default();
		assert!((1..FAILURES).all(|_| !breaker.failed()));
		assert!(breaker.may_call() && breaker.failed());
		assert!(!breaker.may_call() && !breaker.is_closed());
		assert!(breaker.worked() && breaker.may_call() && breaker.is_closed());
	}
}
