use std::{
	collections::HashMap,
	sync::{LazyLock, Mutex},
	time::{Duration, Instant},
};

use redis::Script;

use crate::{Valkey, digest};

const LIMIT: Duration = Duration::from_millis(50);
/// Above this many callers, those whose allowance is full again are forgotten.
const REMEMBERED: usize = 10_000;

/// Stores the time at which the caller's allowance is full again. The server's clock counts, so every
/// replica sees one limit. Returns 0, or the microseconds to wait.
static TAKE: LazyLock<Script> = LazyLock::new(|| {
	Script::new(
		r"
		local time = redis.call('TIME')
		local now = tonumber(time[1]) * 1000000 + tonumber(time[2])
		local every, burst = tonumber(ARGV[1]), tonumber(ARGV[2])
		local full = math.max(tonumber(redis.call('GET', KEYS[1]) or now), now) + every
		local wait = full - every * burst - now
		if wait > 0 then return wait end
		redis.call('SET', KEYS[1], string.format('%.0f', full), 'PX', math.ceil((full - now) / 1000) + 1)
		return 0
		",
	)
});

#[derive(Clone, Copy, Debug)]
pub struct Rate {
	pub per_second: u32,
	/// How many may come at once.
	pub burst: u32,
}

/// One limit for all replicas together. A replica that loses Valkey goes on with its share alone.
pub struct Limiter {
	valkey: Option<Valkey>,
	rate: Rate,
	/// The most replicas that this deployment ever runs.
	replicas: u32,
	/// When each caller's share is full again.
	alone: Mutex<HashMap<String, Instant>>,
}

impl Limiter {
	pub fn new(valkey: Option<Valkey>, rate: Rate, replicas: u32) -> Self {
		let rate = Rate { per_second: rate.per_second.max(1), burst: rate.burst.max(1) };
		Self { valkey, rate, replicas: replicas.max(1), alone: Mutex::default() }
	}

	/// Counts one request of this caller, or says how long to wait.
	pub async fn take(&self, caller: &[&str]) -> Result<(), Duration> {
		let caller = digest(caller);
		let Some(valkey) = &self.valkey else { return self.take_share(caller, 1) };
		let key = valkey.key("rate", &caller, "");
		let every = 1_000_000 / u64::from(self.rate.per_second);
		let mut call = TAKE.key(key);
		call.arg(every.max(1)).arg(self.rate.burst);
		match valkey.ask(LIMIT, async |c| call.invoke_async::<u64>(c).await).await {
			Ok(0) => Ok(()),
			Ok(wait) => Err(Duration::from_micros(wait)),
			Err(_) => {
				metrics::counter!("guild_valkey_fallback_total", "use" => "rate").increment(1);
				let share = self.take_share(caller, self.replicas);
				if share.is_ok() {
					tracing::debug!("allowed from this replica's share of the limit");
				}
				share
			}
		}
	}

	fn take_share(&self, caller: String, replicas: u32) -> Result<(), Duration> {
		let every = Duration::from_secs(1) * replicas / self.rate.per_second;
		let burst = (self.rate.burst / replicas).max(1);
		let now = Instant::now();
		let mut alone = self.alone.lock().expect("no holder panics");
		if alone.len() >= REMEMBERED {
			alone.retain(|_, full| *full > now);
		}
		let full = alone.get(&caller).copied().unwrap_or(now).max(now) + every;
		let wait = (full - now).saturating_sub(every * burst);
		if !wait.is_zero() {
			return Err(wait);
		}
		alone.insert(caller, full);
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn a_replica_alone_gives_its_share() {
		let rate = Rate { per_second: 1, burst: 10 };
		for (replicas, expected) in [(1, 10), (3, 3), (50, 1)] {
			let limiter = Limiter::new(None, rate, replicas);
			let given = (0..20).filter(|_| limiter.take_share("a".into(), replicas).is_ok()).count();
			assert_eq!(given, expected, "{replicas} replicas");
			assert!(limiter.take_share("b".into(), replicas).is_ok());
		}
	}
}
