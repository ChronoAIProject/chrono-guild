//! Everything that the service keeps in Valkey. No other code knows a key, a time limit or a script.
//!
//! Losing all of it loses no work and no event. Each use says what the service does without it. Every
//! key has a time limit, because the server may drop only such keys when its memory is full.

mod answers;
mod breaker;
mod rate;
mod shards;

use std::{
	fmt::Write,
	sync::{
		Arc, Mutex,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
	time::Duration,
};

use breaker::Breaker;
use futures_util::StreamExt;
use redis::{
	Client, ConnectionInfo, FromRedisValue, IntoConnectionInfo, RedisResult, TlsCertificates,
	aio::{ConnectionManager, ConnectionManagerConfig},
};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

pub use answers::{Answers, Everything, Place};
pub use rate::{Count, Full, Limiter, Rate};
pub use shards::{SHARDS, Shards, shard_of};

/// How long one command may take.
const LIMIT: Duration = Duration::from_millis(100);
/// How many commands in a row must fail before a health check says so.
const TRIES: usize = 3;

pub struct Settings {
	/// `rediss://host:port` with TLS, or `redis://host:port` for a test on this machine.
	pub address: String,
	/// None for the default user.
	pub user: Option<String>,
	pub password: Option<String>,
	/// The authority that signed the server's certificate, as PEM text. The system's own list counts
	/// if there is none.
	pub authority: Option<String>,
	/// Part of every key, so that two deployments never read each other's data.
	pub environment: String,
}

#[derive(Clone)]
pub struct Valkey(Arc<Inner>);

struct Inner {
	client: Client,
	config: ConnectionManagerConfig,
	connection: Mutex<ConnectionManager>,
	/// A new connection is being made.
	renewing: AtomicBool,
	prefix: String,
	breaker: Breaker,
	/// For the counts of requests alone. They get the least time, and one that is late must not stop the signals.
	/// Nor does a late signal stop the counts.
	counting: Breaker,
	/// Rises when the server may have lost something: after an outage and after a lost connection.
	epoch: AtomicU64,
	hears: AtomicBool,
}

/// It does not answer, or this replica has stopped asking for a moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Down;

enum Turned {
	Closed,
	/// With the reason.
	Opened(String),
}

pub enum Signal {
	/// Something was stored in this workspace.
	Workspace(String),
	/// Something was stored that only open streams need to hear of. It names a workspace or a runtime.
	Streams(String),
	/// A replica came, left or gave something back, so there may be shards to take.
	Shards,
	/// The connection is new. Earlier signals may be lost, so look at everything.
	Connected,
}

impl Valkey {
	/// Checks the settings and connects later, so that a service can start while Valkey is down.
	pub fn new(settings: Settings) -> Result<Self, String> {
		// Other crates bring a second TLS library, and then rustls wants to be told which one to use.
		let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
		// The library's own messages can repeat the address or the password.
		let info: ConnectionInfo =
			settings.address.as_str().into_connection_info().map_err(|_| "the Valkey address is not valid")?;
		let mut login = info.redis_settings().clone();
		if let Some(user) = settings.user {
			login = login.set_username(user);
		}
		if let Some(password) = settings.password {
			login = login.set_password(password);
		}
		let info = info.set_redis_settings(login);
		let secure = settings.address.starts_with("rediss://");
		let client = if secure {
			let root_cert = settings.authority.map(String::into_bytes);
			Client::build_with_tls(info, TlsCertificates { client_tls: None, root_cert })
		} else {
			Client::open(info)
		};
		let client = client.map_err(|_| "the Valkey address or certificate authority is not valid")?;
		let config = ConnectionManagerConfig::new()
			.set_connection_timeout(Some(Duration::from_secs(2)))
			.set_response_timeout(Some(Duration::from_secs(2)))
			.set_number_of_retries(0);
		let connection = ConnectionManager::new_lazy_with_config(client.clone(), config.clone());
		let connection = Mutex::new(connection.map_err(|_| "the Valkey settings are not valid")?);
		let prefix = format!("guild:{}:v1", settings.environment);
		Ok(Self(Arc::new(Inner {
			client,
			config,
			connection,
			renewing: AtomicBool::new(false),
			prefix,
			breaker: Breaker::default(),
			counting: Breaker::default(),
			epoch: AtomicU64::new(0),
			hears: AtomicBool::new(false),
		})))
	}

	/// Whether the last calls worked, apart from counts. A replica that never asked says yes.
	pub fn is_up(&self) -> bool {
		self.0.breaker.is_closed()
	}

	fn epoch(&self) -> u64 {
		self.0.epoch.load(Ordering::Relaxed)
	}

	/// Waits for the first answer, so that a new replica does not start with a slow connection.
	pub async fn connect(&self, limit: Duration) -> Result<(), Down> {
		let started = tokio::time::Instant::now();
		// Without a first value, a replica that never lost Valkey would not report it at all.
		let up = metrics::gauge!("guild_valkey_up");
		while self.ping().await.is_err() {
			if started.elapsed() > limit {
				up.set(0);
				return Err(Down);
			}
			tokio::time::sleep(Duration::from_millis(100)).await;
		}
		up.set(1);
		Ok(())
	}

	pub async fn ping(&self) -> Result<(), Down> {
		self.ask(LIMIT, async |c| redis::cmd("PING").query_async::<()>(c).await).await
	}

	/// Whether it works, for a health check. One late answer does not say that it does not, because the caller itself can
	/// have had no time to take it.
	pub async fn answers(&self) -> bool {
		for _ in 0..TRIES {
			if self.ping().await.is_ok() {
				return true;
			}
		}
		false
	}

	/// The part in braces picks the hash slot, so keys that one script touches share it.
	fn key(&self, usage: &str, slot: &str, rest: &str) -> String {
		format!("{}:{usage}:{{{slot}}}:{rest}", self.0.prefix)
	}

	fn channel(&self) -> String {
		format!("{}:wake", self.0.prefix)
	}

	/// Apart from the other channel, so that nobody looks for something to push.
	fn streams_channel(&self) -> String {
		format!("{}:streams", self.0.prefix)
	}

	/// Whether signals from other replicas arrive now.
	pub fn hears(&self) -> bool {
		self.0.hears.load(Ordering::Relaxed)
	}

	/// A connection can go silent while the server is well, and the library waits for it. So a breaker that opens
	/// asks for a new one, which replaces the old one once it answers.
	fn renew_connection(&self) {
		if self.0.renewing.swap(true, Ordering::Relaxed) {
			return;
		}
		let valkey = Arc::downgrade(&self.0);
		tokio::spawn(async move {
			let mut renewed = false;
			while let Some(inner) = valkey.upgrade() {
				// Counts can stay late on a good connection, and then another one does not help them.
				if renewed && inner.breaker.is_closed() {
					inner.renewing.store(false, Ordering::Relaxed);
					// It may have opened again just before that.
					if inner.breaker.is_closed() || inner.renewing.swap(true, Ordering::Relaxed) {
						return;
					}
				}
				let new = ConnectionManager::new_with_config(inner.client.clone(), inner.config.clone());
				if let Ok(Ok(new)) = tokio::time::timeout(Duration::from_secs(4), new).await {
					*inner.connection.lock().expect("no holder panics") = new;
					renewed = true;
				}
				drop(inner);
				tokio::time::sleep(Duration::from_secs(3)).await;
			}
		});
	}

	async fn ask<T: FromRedisValue>(
		&self,
		limit: Duration,
		call: impl AsyncFnOnce(&mut ConnectionManager) -> RedisResult<T>,
	) -> Result<T, Down> {
		let (answer, turned) = self.try_ask(&self.0.breaker, limit, call).await;
		match turned {
			Some(Turned::Closed) => {
				metrics::gauge!("guild_valkey_up").set(1);
				tracing::info!("Valkey answers again");
			}
			Some(Turned::Opened(why)) => {
				metrics::gauge!("guild_valkey_up").set(0);
				self.0.epoch.fetch_add(1, Ordering::Relaxed);
				tracing::warn!(why, "Valkey does not answer, so each use falls back");
			}
			None => {}
		}
		answer
	}

	/// For the counts of requests.
	async fn ask_count<T: FromRedisValue>(
		&self,
		limit: Duration,
		call: impl AsyncFnOnce(&mut ConnectionManager) -> RedisResult<T>,
	) -> Result<T, Down> {
		let (answer, turned) = self.try_ask(&self.0.counting, limit, call).await;
		match turned {
			Some(Turned::Closed) => tracing::info!("Valkey counts requests in time again"),
			// If the server lost something, the other calls and the lost connection show it.
			Some(Turned::Opened(why)) => {
				tracing::warn!(why, "Valkey does not count requests in time, so this replica counts them alone");
			}
			None => {}
		}
		answer
	}

	/// Says also whether this call opened or closed the breaker.
	async fn try_ask<T: FromRedisValue>(
		&self,
		breaker: &Breaker,
		limit: Duration,
		call: impl AsyncFnOnce(&mut ConnectionManager) -> RedisResult<T>,
	) -> (Result<T, Down>, Option<Turned>) {
		if !breaker.may_call() {
			return (Err(Down), None);
		}
		let mut connection = self.0.connection.lock().expect("no holder panics").clone();
		let why = match tokio::time::timeout(limit, call(&mut connection)).await {
			Ok(Ok(value)) => return (Ok(value), breaker.worked().then_some(Turned::Closed)),
			Ok(Err(error)) => format!("{:?}", error.kind()),
			Err(_) => "timeout".into(),
		};
		metrics::counter!("guild_valkey_errors_total").increment(1);
		let opened = breaker.failed();
		if opened {
			self.renew_connection();
		}
		(Err(Down), opened.then_some(Turned::Opened(why)))
	}

	/// Sends every signal to the receiver until it is dropped, and connects again after each loss.
	pub fn listen(&self) -> mpsc::UnboundedReceiver<Signal> {
		let (send, receive) = mpsc::unbounded_channel();
		let valkey = self.clone();
		tokio::spawn(async move {
			while !send.is_closed() {
				let _ = valkey.follow(&send).await;
				valkey.0.hears.store(false, Ordering::Relaxed);
				valkey.0.epoch.fetch_add(1, Ordering::Relaxed);
				tokio::select! {
					() = send.closed() => {}
					() = tokio::time::sleep(Duration::from_secs(1)) => {}
				}
			}
		});
		receive
	}

	async fn follow(&self, send: &mpsc::UnboundedSender<Signal>) -> RedisResult<()> {
		let timeout = |_| redis::RedisError::from(std::io::Error::from(std::io::ErrorKind::TimedOut));
		let connect = tokio::time::timeout(Duration::from_secs(2), self.0.client.get_async_pubsub());
		let mut connection = connect.await.map_err(timeout)??;
		connection.subscribe(self.channel()).await?;
		connection.subscribe(self.streams_channel()).await?;
		self.0.hears.store(true, Ordering::Relaxed);
		let _ = send.send(Signal::Connected);
		let (mut commands, mut messages) = connection.split();
		let mut check = tokio::time::interval(Duration::from_secs(5));
		loop {
			tokio::select! {
				message = messages.next() => {
					let Some(message) = message else { return Ok(()) };
					let name: String = message.get_payload()?;
					let _ = send.send(match name {
						name if message.get_channel_name() == self.streams_channel() => Signal::Streams(name),
						name if name.is_empty() => Signal::Shards,
						name => Signal::Workspace(name),
					});
				}
				// A connection that the network dropped without a word would otherwise look idle for ever.
				_ = check.tick() => {
					tokio::time::timeout(Duration::from_secs(2), commands.ping::<redis::Value>()).await.map_err(timeout)??;
				}
				() = send.closed() => return Ok(()),
			}
		}
	}
}

/// Names a caller or a token in a key without holding it.
fn digest(parts: &[&str]) -> String {
	let mut hash = Sha256::new();
	for part in parts {
		hash.update((part.len() as u64).to_be_bytes());
		hash.update(part);
	}
	hash.finalize().iter().fold(String::new(), |mut text, byte| {
		let _ = write!(text, "{byte:02x}");
		text
	})
}
