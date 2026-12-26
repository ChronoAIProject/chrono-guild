use std::{
	collections::HashMap,
	sync::{LazyLock, Mutex},
	time::{Duration, Instant},
};

use guild_rules::rates::{self, Share};
use redis::Script;

use crate::{Valkey, digest};

const LIMIT: Duration = Duration::from_millis(50);
/// Above this many counts, those whose allowance is full again are forgotten.
const REMEMBERED: usize = 10_000;

/// Each key holds the time at which an allowance is full again. The server's clock counts, so every
/// replica sees one limit. A request that any count refuses uses up none of them. Returns the count with
/// the longest wait and the microseconds to wait, or two zeros. A test compares it with the proven rule, which a
/// replica alone goes by.
static TAKE: LazyLock<Script> = LazyLock::new(|| Script::new(include_str!("rate.lua")));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
	pub per_second: u32,
	/// How many may come at once.
	pub burst: u32,
}

impl Rate {
	/// What each of this many replicas gives, and with 1 the whole limit.
	fn share(self, replicas: u32) -> Share {
		rates::share(self.per_second, self.burst, replicas)
	}
}

/// One limit that a request counts toward.
#[derive(Clone, Copy, Debug)]
pub struct Count<'a> {
	/// Part of the key in Valkey, so that two limits never share a count.
	pub name: &'static str,
	/// Whose allowance it is.
	pub of: &'a [&'a str],
	pub rate: Rate,
}

/// This place in the list of counts had no room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Full {
	pub which: usize,
	pub wait: Duration,
}

/// One limit for all replicas together. A replica that loses Valkey goes on with its share alone.
pub struct Limiter {
	valkey: Option<Valkey>,
	/// The most replicas that this deployment ever runs.
	replicas: u32,
	/// When each share is full again, in microseconds since `started`.
	alone: Mutex<HashMap<String, u64>>,
	started: Instant,
}

impl Limiter {
	pub fn new(valkey: Option<Valkey>, replicas: u32) -> Self {
		Self { valkey, replicas: replicas.max(1), alone: Mutex::default(), started: Instant::now() }
	}

	/// Counts one request toward all of these, or toward none of them if one is full.
	pub async fn take(&self, counts: &[Count<'_>]) -> Result<(), Full> {
		let Some(valkey) = &self.valkey else { return self.take_share(counts, 1) };
		let mut call = TAKE.prepare_invoke();
		for count in counts {
			call.key(valkey.key(count.name, &digest(count.of), ""));
			let whole = count.rate.share(1);
			call.arg(whole.every_us).arg(whole.burst);
		}
		match valkey.ask_count(LIMIT, async |c| call.invoke_async::<(usize, u64)>(c).await).await {
			Ok((0, _)) => Ok(()),
			Ok((which, wait)) => Err(Full { which: which - 1, wait: Duration::from_micros(wait) }),
			Err(_) => {
				metrics::counter!("guild_valkey_fallback_total", "use" => "rate").increment(1);
				let share = self.take_share(counts, self.replicas);
				if share.is_ok() {
					tracing::debug!("allowed from this replica's share of the limit");
				}
				share
			}
		}
	}

	fn take_share(&self, counts: &[Count<'_>], replicas: u32) -> Result<(), Full> {
		let keys: Vec<_> = counts.iter().map(|count| format!("{}/{}", count.name, digest(count.of))).collect();
		let mut alone = self.alone.lock().expect("no holder panics");
		// Read after the wait for the lock, so that no request comes before the one that got in ahead of it.
		let now = self.started.elapsed().as_micros() as u64;
		if alone.len() >= REMEMBERED {
			alone.retain(|_, full| *full > now);
		}
		let look =
			|(key, count): (_, &Count<'_>)| rates::find(alone.get(key).copied(), now, count.rate.share(replicas));
		let found: Vec<_> = keys.iter().zip(counts).map(look).collect();
		if let Some(which) = rates::refusing(&found) {
			return Err(Full { which, wait: Duration::from_micros(found[which].wait_us) });
		}
		alone.extend(keys.into_iter().zip(found.iter().map(|found| found.full_us)));
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const TEN: Rate = Rate { per_second: 1, burst: 10 };

	#[tokio::test]
	async fn a_replica_alone_gives_its_share() {
		for (replicas, expected) in [(1, 10), (3, 3), (50, 1)] {
			let limiter = Limiter::new(None, replicas);
			let take = |who| limiter.take_share(&[Count { name: "rate", of: &[who], rate: TEN }], replicas);
			assert_eq!((0..20).filter(|_| take("a").is_ok()).count(), expected, "{replicas} replicas");
			assert!(take("b").is_ok());
		}
	}

	#[tokio::test]
	async fn a_refused_request_uses_up_no_other_limit() {
		let limiter = Limiter::new(None, 1);
		let all = Rate { per_second: 1, burst: 15 };
		let take = |who: &'static str| {
			limiter.take_share(
				&[Count { name: "one", of: &[who], rate: TEN }, Count { name: "all", of: &[], rate: all }],
				1,
			)
		};
		assert_eq!((0..50).filter(|_| take("a").is_ok()).count(), 10);
		assert_eq!(take("a").unwrap_err().which, 0);
		assert_eq!((0..50).filter(|_| take("b").is_ok()).count(), 5);
		assert_eq!(take("b").unwrap_err().which, 1);
	}
}
