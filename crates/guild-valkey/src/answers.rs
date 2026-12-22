use std::{
	sync::{
		LazyLock,
		atomic::{AtomicU64, Ordering},
	},
	time::Duration,
};

use redis::Script;

use crate::{Down, LIMIT, Valkey, digest};

/// Longer than any entry lives. An entry whose generation is gone does not count.
const GENERATION: Duration = Duration::from_secs(24 * 3600);

/// Reads a generation, and starts a new one if there is none. Reads an entry in the same slot, if one
/// is named.
static READ: LazyLock<Script> = LazyLock::new(|| {
	Script::new(
		r"
		local generation = redis.call('GET', KEYS[1])
		if not generation then
			generation = ARGV[1]
			redis.call('SET', KEYS[1], generation, 'PX', ARGV[2])
		end
		return { generation, KEYS[2] and redis.call('GET', KEYS[2]) or '' }
		",
	)
});

/// Stores an answer unless its user was cleared since the question.
static STORE: LazyLock<Script> = LazyLock::new(|| {
	Script::new(
		r"
		if redis.call('GET', KEYS[1]) ~= ARGV[1] then return 0 end
		redis.call('SET', KEYS[2], ARGV[2], 'PX', ARGV[3])
		return 1
		",
	)
});

/// What NyxID said about tokens. An entry counts only under the generations that it was stored with, so
/// a new generation clears every entry of a user, or all of them, on every replica at once.
pub struct Answers {
	valkey: Valkey,
	/// The epoch of the connection in which this replica last started a new generation for everything.
	trusted: AtomicU64,
}

/// The generation of everything. Read it before any question to NyxID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Everything(String);

/// Where the answer about one token belongs.
pub struct Place {
	generation_key: String,
	entry_key: String,
	/// Of everything and of the user.
	generations: String,
	user: String,
}

impl Place {
	/// Differs after each clear.
	pub fn generations(&self) -> &str {
		&self.generations
	}
}

impl Answers {
	pub fn new(valkey: Valkey) -> Self {
		let trusted = AtomicU64::new(valkey.epoch());
		Self { valkey, trusted }
	}

	/// After an outage, Valkey may hold what a clear had removed. So nothing from before counts.
	pub async fn everything(&self) -> Result<Everything, Down> {
		let epoch = self.valkey.epoch();
		if self.trusted.load(Ordering::Relaxed) != epoch {
			self.clear_everything().await?;
			self.trusted.store(epoch, Ordering::Relaxed);
		}
		let (generation, _) = self.read(&self.all(), None).await?;
		Ok(Everything(generation))
	}

	/// The place of a token's answer, and the answer if there is one that counts.
	pub async fn get(&self, all: &Everything, user: &str, token: &str) -> Result<(Place, Option<String>), Down> {
		let slot = digest(&[user]);
		let generation_key = self.valkey.key("answers", &slot, "generation");
		let entry_key = self.valkey.key("answers", &slot, &digest(&[token]));
		let (user, entry) = self.read(&generation_key, Some(&entry_key)).await?;
		let generations = format!("{}.{user}", all.0);
		let value = entry.strip_prefix(&generations).and_then(|rest| rest.strip_prefix(' ')).map(str::to_owned);
		Ok((Place { generation_key, entry_key, generations, user }, value))
	}

	/// Returns false if the user was cleared since [`Self::get`].
	pub async fn put(&self, place: &Place, value: &str, lives: Duration) -> Result<bool, Down> {
		let mut call = STORE.key(&place.generation_key);
		call.key(&place.entry_key).arg(&place.user).arg(format!("{} {value}", place.generations));
		call.arg((lives.as_millis() as u64).max(1));
		self.valkey.ask(LIMIT, async |c| call.invoke_async::<bool>(c).await).await
	}

	pub async fn clear_user(&self, user: &str) -> Result<(), Down> {
		self.renew(&self.valkey.key("answers", &digest(&[user]), "generation")).await
	}

	pub async fn clear_everything(&self) -> Result<(), Down> {
		self.renew(&self.all()).await
	}

	fn all(&self) -> String {
		self.valkey.key("answers", "all", "generation")
	}

	async fn read(&self, generation: &str, entry: Option<&str>) -> Result<(String, String), Down> {
		let mut call = READ.key(generation);
		if let Some(entry) = entry {
			call.key(entry);
		}
		call.arg(random()).arg(GENERATION.as_millis() as u64);
		self.valkey.ask(LIMIT, async |c| call.invoke_async(c).await).await
	}

	async fn renew(&self, key: &str) -> Result<(), Down> {
		let ttl = GENERATION.as_millis() as u64;
		self.valkey
			.ask(LIMIT, async |c| redis::cmd("SET").arg(key).arg(random()).arg("PX").arg(ttl).query_async(c).await)
			.await
	}
}

/// Never the same twice, so a generation that was lost cannot come back by chance.
fn random() -> String {
	let mut bytes = [0; 16];
	getrandom::fill(&mut bytes).expect("the system has a random source");
	bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
