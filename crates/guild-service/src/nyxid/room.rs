//! What keeps callers from using up the questions that Guild can ask NyxID. Each replica counts for itself.

use std::{
	collections::HashMap,
	net::IpAddr,
	sync::{Arc, Mutex, Weak},
	time::{Duration, Instant},
};

use guild_contract::ask::StopReason;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{NoAnswer, QUESTION};
use crate::fault::Fault;

/// An agent key counts again as soon as its owner allows it, so a no is not remembered for longer than a yes.
const REFUSAL_LIVES: Duration = Duration::from_secs(30);
/// How many questions about one person run at once, and as many about the agent keys of one owner. The library
/// has room for 32 of each kind, so one caller always leaves room for others.
pub(crate) const PLACES: usize = 8;

const REFUSED: usize = 10_000;

/// The sign-ins that NyxID refused, by their hash, and until when that counts. A no gives nobody anything, so each
/// replica remembers its own and no other one has to hear of it.
#[derive(Default)]
pub(super) struct Refusals(Mutex<HashMap<String, Instant>>);

impl Refusals {
	pub(super) fn holds(&self, hash: &str) -> bool {
		self.0.lock().expect("no holder panics").get(hash).is_some_and(|until| *until > Instant::now())
	}

	pub(super) fn note(&self, hash: String, asked: Instant) {
		let mut all = self.0.lock().expect("no holder panics");
		if all.len() >= REFUSED {
			let now = Instant::now();
			all.retain(|_, until| *until > now);
			if all.len() >= REFUSED {
				all.clear();
			}
		}
		all.insert(hash, asked + REFUSAL_LIVES);
	}

	pub(super) fn forget(&self) {
		self.0.lock().expect("no holder panics").clear();
	}
}

const CALLERS: usize = 10_000;

/// The places of each caller for questions to NyxID. A caller without open questions needs no memory.
#[derive(Default)]
pub(super) struct Places(Mutex<HashMap<String, Weak<Semaphore>>>);

impl Places {
	/// Waits for a place as long as one question may take.
	pub(super) async fn take(&self, who: &str) -> Result<OwnedSemaphorePermit, NoAnswer> {
		let own = self.of(who);
		if let Ok(Ok(place)) = tokio::time::timeout(QUESTION, own.acquire_owned()).await {
			return Ok(place);
		}
		Err(NoAnswer::crowded())
	}

	fn of(&self, who: &str) -> Arc<Semaphore> {
		let mut all = self.0.lock().expect("no holder panics");
		if let Some(own) = all.get(who).and_then(Weak::upgrade) {
			return own;
		}
		if all.len() >= CALLERS {
			all.retain(|_, own| own.strong_count() > 0);
		}
		let own = Arc::new(Semaphore::new(PLACES));
		all.insert(who.to_owned(), Arc::downgrade(&own));
		own
	}
}

/// How often one address may send a sign-in that does not count, and how many at once.
const GUESS_EVERY: Duration = Duration::from_secs(1);
const GUESSES: u32 = 60;
const ADDRESSES: usize = 10_000;

/// NyxID has to be asked about each sign-in that names nobody, so each address has room for only some that do not
/// count. It holds the time at which the room of an address is empty again. It is in memory, because the address of
/// a person belongs in no store.
pub struct Guesses {
	/// What the metric calls them.
	what: &'static str,
	empty_at: Mutex<HashMap<IpAddr, Instant>>,
}

impl Guesses {
	pub(super) fn of(what: &'static str) -> Self {
		Self { what, empty_at: Mutex::default() }
	}

	pub fn take(&self, from: IpAddr) -> Result<(), Fault> {
		let now = Instant::now();
		let mut all = self.empty_at.lock().expect("no holder panics");
		if all.len() >= ADDRESSES {
			all.retain(|_, empty| *empty > now);
		}
		let empty = all.entry(network(from)).or_insert(now);
		let next = (*empty).max(now) + GUESS_EVERY;
		let wait = (next - now).saturating_sub(GUESS_EVERY * GUESSES);
		if wait.is_zero() {
			*empty = next;
			return Ok(());
		}
		metrics::counter!("guild_limited_total", "limit" => self.what).increment(1);
		let why = "This address sent too many sign-ins that NyxID does not accept.";
		Err(Fault::Limited { limit: StopReason::RequestsPerCaller, wait, why })
	}

	/// It counted, or nobody knows.
	pub fn give_back(&self, from: IpAddr) {
		if let Some(empty) = self.empty_at.lock().expect("no holder panics").get_mut(&network(from)) {
			*empty = empty.checked_sub(GUESS_EVERY).unwrap_or(*empty);
		}
	}
}

/// One customer of a provider usually has a whole network of addresses with the same first half in IPv6.
fn network(address: IpAddr) -> IpAddr {
	match address.to_canonical() {
		IpAddr::V6(address) => IpAddr::V6((address.to_bits() >> 64 << 64).into()),
		address => address,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn callers_without_open_questions_need_no_memory() {
		let places = Places::default();
		let open = places.of("alice");
		for i in 0..2 * CALLERS {
			places.of(&i.to_string());
		}
		assert!(places.0.lock().unwrap().len() <= CALLERS);
		assert!(Arc::ptr_eq(&open, &places.of("alice")), "her places stay the same ones");
	}

	#[test]
	fn an_address_has_room_for_some_wrong_keys_and_right_ones_take_none() {
		let wrong = Guesses::of("wrong_agent_keys");
		let from = |text: &str| text.parse::<IpAddr>().unwrap();
		let fits = |text: &str| (0..200).filter(|_| wrong.take(from(text)).is_ok()).count();
		for _ in 0..200 {
			assert!(wrong.take(from("192.0.2.1")).is_ok());
			wrong.give_back(from("192.0.2.1"));
		}
		assert_eq!(fits("192.0.2.1"), 60);
		assert_eq!(fits("::ffff:192.0.2.1"), 0, "the same address");
		assert_eq!(fits("192.0.2.2"), 60);
		assert_eq!(fits("2001:db8::1"), 60);
		assert_eq!(fits("2001:db8::ffff:1"), 0, "the same network");
		assert_eq!(fits("2001:db8:0:1::1"), 60);
		let Err(Fault::Limited { wait, .. }) = wrong.take(from("192.0.2.1")) else { panic!("it was let in") };
		assert!(wait <= GUESS_EVERY);
	}
}
