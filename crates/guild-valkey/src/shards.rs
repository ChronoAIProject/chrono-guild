use std::{
	collections::BTreeSet,
	sync::{LazyLock, Mutex},
	time::{Duration, Instant},
};

use redis::Script;
use sha2::{Digest, Sha256};

use crate::{Down, Valkey};

pub const SHARDS: u8 = 64;
const HELD_FOR: Duration = Duration::from_secs(15);
/// Longer than any replica takes to stop.
const LEFT_FOR: Duration = Duration::from_secs(3600);
/// Nobody waits for these calls, so they get longer than others.
const LIMIT: Duration = Duration::from_secs(1);

/// Notes that this replica lives, renews what it holds up to its fair share, gives the rest back and
/// takes free shards. Returns what it holds.
static SHARE: LazyLock<Script> = LazyLock::new(|| {
	Script::new(
		r"
		local me, ttl, changed = ARGV[1], tonumber(ARGV[2]), false
		local time = redis.call('TIME')
		local now = tonumber(time[1]) * 1000 + math.floor(tonumber(time[2]) / 1000)
		redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', now)
		if redis.call('ZADD', KEYS[1], now + ttl, me) == 1 then changed = true end
		redis.call('PEXPIRE', KEYS[1], ttl)
		local fair = math.ceil((#KEYS - 1) / redis.call('ZCARD', KEYS[1]))
		local held, free = {}, {}
		for i = 2, #KEYS do
			local holder = redis.call('GET', KEYS[i])
			if holder == me then
				if #held < fair then
					redis.call('PEXPIRE', KEYS[i], ttl)
					held[#held + 1] = i - 2
				else
					redis.call('DEL', KEYS[i])
					changed = true
				end
			elseif not holder then
				free[#free + 1] = i
			end
		end
		for _, i in ipairs(free) do
			if #held >= fair then break end
			redis.call('SET', KEYS[i], me, 'PX', ttl)
			held[#held + 1] = i - 2
		end
		if changed then redis.call('PUBLISH', ARGV[3], '') end
		return held
		",
	)
});

static LEAVE: LazyLock<Script> = LazyLock::new(|| {
	Script::new(
		r"
		redis.call('ZREM', KEYS[1], ARGV[1])
		for i = 2, #KEYS do
			if redis.call('GET', KEYS[i]) == ARGV[1] then redis.call('DEL', KEYS[i]) end
		end
		redis.call('PUBLISH', ARGV[3], '')
		return 0
		",
	)
});

/// Tells every replica that a workspace has something new, and nothing about what. Returns how many heard
/// it, or 0 if no other replica holds the shard now.
static TELL: LazyLock<Script> = LazyLock::new(|| {
	Script::new(
		r"
		local heard = redis.call('PUBLISH', ARGV[2], ARGV[3])
		local holder = redis.call('GET', KEYS[1])
		if not holder or holder == ARGV[1] then return 0 end
		return heard
		",
	)
});

/// Which part of the background work a workspace belongs to.
pub fn shard_of(workspace: &str) -> u8 {
	Sha256::digest(workspace)[0] % SHARDS
}

/// The background work of this replica. It saves effort and makes no write correct, so two replicas may
/// hold one shard for a moment. Without Valkey, every replica does everything.
pub struct Shards {
	valkey: Option<Valkey>,
	replica: String,
	held: Mutex<Option<(BTreeSet<u8>, Instant)>>,
}

impl Shards {
	pub fn new(valkey: Option<Valkey>, replica: String) -> Self {
		Self { valkey, replica, held: Mutex::default() }
	}

	/// Call this every 5 seconds and on each signal about shards. Returns whether this replica got more.
	pub async fn renew(&self) -> bool {
		let Some(valkey) = &self.valkey else { return false };
		let asked = Instant::now();
		let call = self.call(valkey, &SHARE);
		let Ok(now) = valkey.ask(LIMIT, async |c| call.invoke_async::<Vec<u8>>(c).await).await else {
			// The script may have run all the same, so nobody knows what this replica holds now.
			tracing::debug!("the shards were not renewed");
			*self.held.lock().expect("no holder panics") = None;
			return false;
		};
		let now: BTreeSet<u8> = now.into_iter().collect();
		let mut held = self.held.lock().expect("no holder panics");
		let more = held.as_ref().is_none_or(|(before, _)| !now.is_subset(before));
		tracing::debug!(count = now.len(), more, ?now, "renewed the shards");
		metrics::gauge!("guild_shards_held").set(now.len() as f64);
		*held = Some((now, asked + HELD_FOR));
		more
	}

	/// None means everything.
	pub fn held(&self) -> Option<BTreeSet<u8>> {
		let valkey = self.valkey.as_ref()?;
		let held = self.held.lock().expect("no holder panics");
		held.as_ref().filter(|(_, until)| valkey.is_up() && *until > Instant::now()).map(|(held, _)| held.clone())
	}

	/// Tells the replica that holds the workspace's shard. False means that nobody may do the work. While
	/// shards change hands, each replica can believe that another one has them. A fault means that nobody
	/// knows whether the signal was sent.
	pub async fn tell(&self, workspace: &str) -> Result<bool, Down> {
		let valkey = self.valkey.as_ref().ok_or(Down)?;
		let mut call = TELL.key(valkey.key("shards", "shards", &shard_of(workspace).to_string()));
		call.arg(&self.replica).arg(valkey.channel()).arg(workspace);
		// This replica hears itself too.
		Ok(valkey.ask(crate::LIMIT, async |c| call.invoke_async::<usize>(c).await).await? > 1)
	}

	/// Tells the open streams on every replica, also on this one. A lost signal delays them until they look
	/// by themselves. Returns whether it was sent for certain.
	pub async fn tell_streams(&self, name: &str) -> bool {
		let Some(valkey) = &self.valkey else { return false };
		let channel = valkey.streams_channel();
		let publish = async |c: &mut _| redis::cmd("PUBLISH").arg(channel).arg(name).query_async::<i64>(c).await;
		valkey.ask(crate::LIMIT, publish).await.is_ok()
	}

	/// Lets the others take over at once instead of after the time limit. Do not renew after this.
	pub async fn leave(&self) {
		let Some(valkey) = &self.valkey else { return };
		*self.held.lock().expect("no holder panics") = Some((BTreeSet::new(), Instant::now() + LEFT_FOR));
		let call = self.call(valkey, &LEAVE);
		let _ = valkey.ask(LIMIT, async |c| call.invoke_async::<i64>(c).await).await;
	}

	fn call(&self, valkey: &Valkey, script: &'static Script) -> redis::ScriptInvocation<'static> {
		let mut call = script.key(valkey.key("shards", "shards", "replicas"));
		for shard in 0..SHARDS {
			call.key(valkey.key("shards", "shards", &shard.to_string()));
		}
		call.arg(&self.replica).arg(HELD_FOR.as_millis() as u64).arg(valkey.channel());
		call
	}
}
