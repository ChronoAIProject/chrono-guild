//! Review 5, the rerun on 356bd5a. Attempts to break the fixes for findings 1 and 3 and the check of
//! shard holders.

mod support;

use std::time::{Duration, Instant};

use guild_client::{
	Client,
	contract::{common::*, error::ErrorCode, ids::WorkspaceId, org::*},
};
use reqwest::StatusCode;
use serde_json::json;
use sha2::{Digest, Sha256};
use support::{nyxid::NyxId, *};
use tokio::{
	io::{AsyncReadExt, AsyncWriteExt},
	task::JoinSet,
};

fn wanted() -> CreateWorkspace {
	CreateWorkspace {
		owner: Owner::Person("alice".into()),
		name: "Test".into(),
		key_prefix: format!("T{}", &random().to_uppercase()[..8]),
		spend_unit: None,
		limits: WorkspaceLimits::default(),
		extensions: Default::default(),
	}
}

/// Two replicas of the deployed command on a Valkey of their own. The second one reaches it through a
/// line that can be cut or held.
struct Setup {
	nyxid: NyxId,
	guild: Guild,
	valkey: OwnValkey,
	workspace: WorkspaceId,
	alice: [Client; 2],
	line: Line,
}

impl Setup {
	async fn new(port: u16) -> Outcome<Self> {
		let valkey = OwnValkey::on(port).await?;
		let nyxid = NyxId::start().await?;
		let line = Line::to(port).await?;
		let mut guild = Guild::serve(&nyxid).await?;
		guild.settings.push(("GUILD_VALKEY_URL", valkey.url.clone()));
		guild.add().await?;
		guild.settings.push(("GUILD_VALKEY_URL", format!("rediss://localhost:{}", line.port)));
		guild.add().await?;
		let token = nyxid.person("alice");
		let alice = [0, 1].map(|n| client(&guild.replicas[n].url, &token));
		let workspace = alice[0].create_workspace(&wanted(), &random()).await?.id;
		Ok(Self { nyxid, guild, valkey, workspace, alice, line })
	}

	async fn read(&self, replica: usize) -> Result<(), Option<ErrorCode>> {
		self.alice[replica].get_workspace(&self.workspace).await.map(drop).map_err(|error| error.code())
	}

	/// Both replicas read once, so that both use what is remembered.
	async fn warm(&self) {
		assert_eq!((self.read(0).await, self.read(1).await), (Ok(()), Ok(())));
	}

	/// Reads through each replica in turn for this long. Returns the seconds after `since` at which
	/// each replica last accepted Alice, if it did.
	async fn watch(&self, since: Instant, seconds: f64) -> [Option<f64>; 2] {
		let (started, mut last_yes) = (Instant::now(), [None, None]);
		while started.elapsed().as_secs_f64() < seconds {
			for replica in [0, 1] {
				if self.read(replica).await.is_ok() {
					last_yes[replica] = Some(since.elapsed().as_secs_f64());
				}
			}
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
		last_yes
	}

	/// How many clears are stored, and how many of them are done.
	async fn clears(&self) -> Outcome<(usize, usize)> {
		let clears = self.guild.all("identity_clears").await?;
		Ok((clears.len(), clears.iter().filter(|clear| clear["done"] == true).count()))
	}

	async fn done(&self, key: &str) -> Outcome<bool> {
		let clears = self.guild.all("identity_clears").await?;
		Ok(clears.iter().any(|clear| clear["key"] == key && clear["done"] == true))
	}

	/// Every key that holds an answer or a generation, with its value and the milliseconds it has left.
	async fn entries(&self) -> Outcome<String> {
		let list = "local all = {} for _, key in ipairs(redis.call('KEYS', '*answers*')) do \
			all[#all + 1] = string.sub(key, -24) .. ' = ' .. redis.call('GET', key) .. ' for ' .. redis.call('PTTL', key) \
			end return table.concat(all, '; ')";
		Ok(self.valkey.cli(&["eval", list, "0"]).await?.trim().to_owned())
	}

	/// The milliseconds that each remembered yes has left.
	async fn lives(&self) -> Outcome<Vec<i64>> {
		let list = "local all = {} for _, key in ipairs(redis.call('KEYS', '*answers*')) do \
			local value = redis.call('GET', key) \
			if value and string.sub(value, -7) == ' active' then all[#all + 1] = redis.call('PTTL', key) end \
			end return table.concat(all, ' ')";
		let left = self.valkey.cli(&["eval", list, "0"]).await?;
		Ok(left.split_whitespace().filter_map(|ms| ms.parse().ok()).collect())
	}

	/// How many users have a generation in Valkey.
	async fn generations(&self) -> Outcome<usize> {
		let count = "return #redis.call('KEYS', '*:answers:*:generation')";
		Ok(self.valkey.cli(&["eval", count, "0"]).await?.trim().parse()?)
	}

	/// How often Valkey has run a script, in its own words.
	async fn scripts(&self) -> Outcome<String> {
		let stats = self.valkey.cli(&["info", "commandstats"]).await?;
		let line = stats.lines().find(|line| line.starts_with("cmdstat_evalsha")).unwrap_or_default();
		Ok(line.split(',').next().unwrap_or_default().trim().to_owned())
	}

	async fn metric(&self, replica: usize, start: &str) -> Outcome<String> {
		let page = reqwest::get(&self.guild.replicas[replica].metrics).await?.text().await?;
		Ok(page.lines().find(|line| line.starts_with(start)).unwrap_or_default().to_owned())
	}

	/// What both replicas say about Valkey.
	async fn health(&self) -> Outcome<String> {
		let mut said = vec![];
		for replica in [0, 1] {
			for start in ["guild_valkey_up", "guild_valkey_errors_total"] {
				said.push(format!("replica {replica} {}", self.metric(replica, start).await?));
			}
		}
		Ok(said.join(", "))
	}
}

#[derive(Clone, Copy)]
enum Cleared {
	User,
	Everything,
}

/// Finding 1. The second replica's request to store a yes is held on the way. Meanwhile NyxID
/// withdraws Alice and says so, and the first replica clears her. Then the held request arrives, well
/// inside its 25 seconds. Only the generations stand between it and a yes for someone revoked.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_that_arrives_after_its_user_was_cleared_is_not_stored() -> Outcome {
	stored_after_a_clear(28221, Cleared::User).await
}

/// The same with a clear of everything, which the script that stores cannot see.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_that_arrives_after_everything_was_cleared_counts_for_nobody() -> Outcome {
	stored_after_a_clear(28222, Cleared::Everything).await
}

async fn stored_after_a_clear(port: u16, cleared: Cleared) -> Outcome {
	let setup = Setup::new(port).await?;
	// Someone else was remembered before, so Valkey knows the script that stores an answer.
	let bob = client(&setup.guild.replicas[0].url, &setup.nyxid.person("bob"));
	assert_eq!(bob.get_workspace(&setup.workspace).await.unwrap_err().code(), Some(ErrorCode::NotFound));
	setup.nyxid.slow(Duration::from_millis(1500));
	let asked = Instant::now();
	let slow = {
		let (alice, workspace) = (setup.alice[1].clone(), setup.workspace.clone());
		tokio::spawn(async move { alice.get_workspace(&workspace).await.map(drop).map_err(|error| error.code()) })
	};
	tokio::time::sleep(Duration::from_millis(700)).await;
	// Connection 0 is the one for commands.
	setup.line.hold(Stall::Connection(0));
	assert_eq!(slow.await?, Ok(()), "the second replica asked NyxID and got a yes");
	setup.nyxid.slow(Duration::ZERO);
	setup.nyxid.revoke("alice");
	let (kind, data) = match cleared {
		Cleared::User => ("user.disabled", json!({ "user_id": "alice" })),
		Cleared::Everything => ("signing_keys.changed", json!({})),
	};
	let accepted = setup.nyxid.tell(&setup.guild.replicas[0].url, kind, data).await?;
	let received = Instant::now();
	assert_eq!(accepted, StatusCode::NO_CONTENT);
	// Nobody uses the second replica during the stall, so it keeps its silent connection.
	let mut last_yes = [None, None];
	while asked.elapsed() < Duration::from_secs(12) {
		if setup.read(0).await.is_ok() {
			last_yes[0] = Some(received.elapsed().as_secs_f64());
		}
		tokio::time::sleep(Duration::from_millis(100)).await;
	}
	println!("clears (stored, done) before the stall ends: {:?}", setup.clears().await?);
	println!("before the stall ends: {}. {}", setup.scripts().await?, setup.health().await?);
	println!("entries before the stall ends: {}", setup.entries().await?);
	setup.line.hold(Stall::Nothing);
	tokio::time::sleep(Duration::from_millis(500)).await;
	println!("after the stall ended: {}. {}", setup.scripts().await?, setup.health().await?);
	println!("entries after the stall ended: {}", setup.entries().await?);
	println!("of them a yes, with the milliseconds left: {:?}", setup.lives().await?);
	while asked.elapsed() < Duration::from_secs(40) {
		for replica in [0, 1] {
			if setup.read(replica).await.is_ok() {
				last_yes[replica] = Some(received.elapsed().as_secs_f64());
			}
		}
		tokio::time::sleep(Duration::from_millis(250)).await;
	}
	println!("seconds after the event at which each replica last accepted the revoked token: {last_yes:?}");
	assert_eq!(last_yes, [None, None], "a yes from before the clear counted after it");
	setup.guild.clean().await
}

/// Finding 1, with the token's expiry near. The promise: "Nothing is remembered past the token's own
/// expiry".
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_remembered_past_the_tokens_expiry() -> Outcome {
	let setup = Setup::new(28223).await?;
	let short = |seconds: i64| {
		let mut claims = NyxId::claims(Some("board"), "alice");
		let exp = jiff::Timestamp::now().as_second() + seconds;
		claims["exp"] = exp.into();
		(setup.nyxid.sign(&claims), exp)
	};
	let now_ms = || jiff::Timestamp::now().as_millisecond();

	// Without any trouble.
	let (token, exp) = short(6);
	let readers = [0, 1].map(|n| client(&setup.guild.replicas[n].url, &token));
	assert!(readers[1].get_workspace(&setup.workspace).await.is_ok(), "a token with 6 s to live did not count");
	// The look at Valkey takes a moment, so the token's time is taken before it and after it.
	let to_expiry = exp * 1000 - now_ms();
	let left = setup.lives().await?;
	let then = exp * 1000 - now_ms();
	println!("a token with between {then} and {to_expiry} ms to its expiry is remembered for {left:?} ms");
	assert_eq!(left.len(), 1, "one yes is remembered");
	let mut last_yes = [None, None];
	while now_ms() < (exp + 3) * 1000 {
		for replica in [0, 1] {
			// The moment at which the request was sent counts, not the moment at which the answer came.
			let sent = now_ms();
			if readers[replica].get_workspace(&setup.workspace).await.is_ok() {
				last_yes[replica] = Some((sent - exp * 1000) as f64 / 1000.0);
			}
		}
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
	println!("seconds after its expiry at which the last request that each replica accepted was sent: {last_yes:?}");
	assert!(last_yes.iter().flatten().all(|at| *at < 0.0), "a token counted after its expiry: {last_yes:?}");
	assert!(left[0] - to_expiry < 1000, "the yes was remembered for {} ms past the expiry", left[0] - to_expiry);
	assert_eq!(setup.lives().await?, Vec::<i64>::new(), "a yes is still remembered 3 s after the expiry");

	// The request to store the yes arrives 2 s after the token's expiry.
	let (token, exp) = short(8);
	let reader = client(&setup.guild.replicas[1].url, &token);
	setup.nyxid.slow(Duration::from_millis(1500));
	let slow = {
		let workspace = setup.workspace.clone();
		tokio::spawn(async move { reader.get_workspace(&workspace).await.map(drop).map_err(|error| error.code()) })
	};
	tokio::time::sleep(Duration::from_millis(700)).await;
	setup.line.hold(Stall::Connection(0));
	assert_eq!(slow.await?, Ok(()), "the second replica asked NyxID and got a yes");
	setup.nyxid.slow(Duration::ZERO);
	while now_ms() < (exp + 2) * 1000 {
		tokio::time::sleep(Duration::from_millis(100)).await;
	}
	let before = (setup.scripts().await?, setup.lives().await?);
	setup.line.hold(Stall::Nothing);
	tokio::time::sleep(Duration::from_millis(500)).await;
	let after = (setup.scripts().await?, setup.lives().await?);
	println!("before the stall ended: {before:?}. After it, 2.5 s after the expiry: {after:?}");
	assert!(after.1.is_empty(), "a yes was stored after its token had expired: {:?} ms left", after.1);
	setup.guild.clean().await
}

/// The part of a user's keys that names the user, as `guild-valkey` makes it.
fn slot_of(user: &str) -> String {
	let mut hash = Sha256::new();
	hash.update((user.len() as u64).to_be_bytes());
	hash.update(user);
	hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Finding 3. One clear fails every time, in the middle of each batch. Valkey refuses the keys of one
/// user and of nobody else. That user's event is the first in the order of the ids, and Alice's event
/// is the last, behind a burst.
#[tokio::test(flavor = "multi_thread")]
async fn a_clear_that_always_fails_holds_up_no_other() -> Outcome {
	let setup = Setup::new(28224).await?;
	let burst: usize = std::env::var("REVIEW5_BURST").ok().and_then(|n| n.parse().ok()).unwrap_or(600);
	setup.warm().await;
	let slot = slot_of("poison");
	let mut rule: Vec<String> = ["acl", "setuser", "guild", "resetkeys", "~guild:*:v1:rate:*", "~guild:*:v1:shards:*"]
		.map(String::from)
		.to_vec();
	// Every key of the answers but those whose user part starts like this one.
	rule.extend((0..8).map(|n| format!("~guild:*:v1:answers:{{{}[^{}]*", &slot[..n], &slot[n..n + 1])));
	let rule: Vec<&str> = rule.iter().map(String::as_str).collect();
	setup.valkey.cli(&rule).await?;
	let key = |user: &str| format!("guild:{}:v1:answers:{{{}}}:generation", setup.guild.database, slot_of(user));
	let may = async |user: &str| -> Outcome<bool> {
		Ok(setup.valkey.cli(&["acl", "dryrun", "guild", "set", &key(user), "x"]).await?.trim() == "OK")
	};
	assert_eq!((may("poison").await?, may("alice").await?, may("user-1").await?), (false, true, true));

	setup.nyxid.revoke("alice");
	let started = Instant::now();
	let mut sent = JoinSet::new();
	for n in 0..burst {
		let (nyxid, url) = (setup.nyxid.clone(), setup.guild.replicas[n % 2].url.clone());
		sent.spawn(async move {
			let (id, user) = match n {
				0 => ("0-poison".to_owned(), "poison".to_owned()),
				_ => (format!("a-{n:06}"), format!("user-{n}")),
			};
			nyxid.tell_as(&url, &id, "user.tokens_revoked", json!({ "user_id": user })).await
		});
		if sent.len() >= 48 {
			assert_eq!(sent.join_next().await.unwrap()??, StatusCode::NO_CONTENT);
		}
	}
	while let Some(answer) = sent.join_next().await {
		assert_eq!(answer??, StatusCode::NO_CONTENT);
	}
	let data = json!({ "user_id": "alice" });
	let accepted = setup.nyxid.tell_as(&setup.guild.replicas[0].url, "z-alice", "user.disabled", data).await?;
	assert_eq!(accepted, StatusCode::NO_CONTENT);
	let received = Instant::now();
	let burst_took = started.elapsed().as_secs_f64();
	let before = setup.clears().await?;
	let last_yes = setup.watch(received, 9.0).await;
	let (after, poison_done) = (setup.clears().await?, setup.done("event/0-poison").await?);
	println!("{burst} events were accepted in {burst_took:.1} s. Then (stored, done) was {before:?}.");
	println!("seconds after Alice's event was accepted at which each replica last accepted her: {last_yes:?}");
	println!("9 s after her event (stored, done) was {after:?}. {}", setup.health().await?);

	// Valkey takes that user's keys again.
	setup.valkey.cli(&["acl", "setuser", "guild", "resetkeys", "~guild:*"]).await?;
	let healed = Instant::now();
	let all_done = until("every clear is done", 60, async || {
		let (stored, done) = setup.clears().await?;
		Ok((stored == done).then(|| healed.elapsed().as_secs_f64()))
	})
	.await?;
	println!("after Valkey took the key again, every clear was done within {all_done:.1} s");
	assert!(!poison_done, "a clear that Valkey refused was marked as done");
	assert_eq!(setup.generations().await?, burst + 2, "each cleared user, Alice and everything have a generation");
	assert!(
		last_yes.iter().flatten().all(|at| *at <= 5.0),
		"Alice was accepted {last_yes:?} s after Guild had received the event that disabled her"
	);
	setup.guild.clean().await
}

#[derive(Clone, Copy)]
enum Trouble {
	/// The second replica loses its way to Valkey.
	Cut,
	/// Valkey freezes for everyone.
	Frozen,
}

/// Finding 3. Events come for three seconds. After one second the trouble begins and lasts 1.2
/// seconds, so every replica looks for clears at least once during it.
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_line_in_the_middle_of_a_burst_loses_no_clear() -> Outcome {
	trouble_during_a_burst(28225, Trouble::Cut).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frozen_valkey_in_the_middle_of_a_burst_loses_no_clear() -> Outcome {
	trouble_during_a_burst(28226, Trouble::Frozen).await
}

async fn trouble_during_a_burst(port: u16, trouble: Trouble) -> Outcome {
	const BURST: usize = 1200;
	let setup = Setup::new(port).await?;
	setup.warm().await;
	setup.nyxid.revoke("alice");
	let sending = {
		let (nyxid, urls) = (setup.nyxid.clone(), [0, 1].map(|n| setup.guild.replicas[n].url.clone()));
		tokio::spawn(async move {
			let mut sent = JoinSet::new();
			for n in 0..BURST {
				let (nyxid, url) = (nyxid.clone(), urls[n % 2].clone());
				sent.spawn(async move {
					let data = json!({ "user_id": format!("user-{n}") });
					nyxid.tell_as(&url, &format!("a-{n:06}"), "user.tokens_revoked", data).await
				});
				tokio::time::sleep(Duration::from_micros(2500)).await;
			}
			let mut refused = 0;
			while let Some(answer) = sent.join_next().await {
				if answer.ok().and_then(|sent| sent.ok()) != Some(StatusCode::NO_CONTENT) {
					refused += 1;
				}
			}
			refused
		})
	};
	tokio::time::sleep(Duration::from_secs(1)).await;
	let at_start = setup.clears().await?;
	match trouble {
		Trouble::Cut => setup.line.set(false),
		Trouble::Frozen => setup.valkey.pause().await?,
	}
	tokio::time::sleep(Duration::from_millis(1200)).await;
	let at_end = setup.clears().await?;
	match trouble {
		Trouble::Cut => setup.line.set(true),
		Trouble::Frozen => setup.valkey.resume().await?,
	}
	let refused: usize = sending.await?;
	let data = json!({ "user_id": "alice" });
	let accepted = setup.nyxid.tell_as(&setup.guild.replicas[0].url, "z-alice", "user.disabled", data).await?;
	let received = Instant::now();
	assert_eq!((refused, accepted), (0, StatusCode::NO_CONTENT), "an event was not accepted");
	let health = setup.health().await?;
	let last_yes = setup.watch(received, 8.0).await;
	let all_done = until("every clear is done", 60, async || {
		let (stored, done) = setup.clears().await?;
		Ok((stored == done).then(|| received.elapsed().as_secs_f64()))
	})
	.await?;
	println!("(stored, done) when the trouble began {at_start:?}, when it ended {at_end:?}");
	println!("when the last event was accepted: {health}");
	println!("seconds after Alice's event was accepted at which each replica last accepted her: {last_yes:?}");
	println!("every clear was done when I looked {all_done:.1} s after her event. {}", setup.health().await?);
	assert_eq!(setup.clears().await?, (BURST + 1, BURST + 1));
	assert_eq!(setup.generations().await?, BURST + 2, "each cleared user, Alice and everything have a generation");
	assert!(
		last_yes.iter().flatten().all(|at| *at <= 5.0),
		"Alice was accepted {last_yes:?} s after Guild had received the event that disabled her"
	);
	setup.guild.clean().await
}

/// Replicas of the mock on a Valkey of their own, with one runtime that gets pushes.
struct Shared {
	valkey: OwnValkey,
	guild: Guild,
	receiver: Receiver,
	office: Office,
	/// The name that each replica gave itself in Valkey, in the order of `guild.replicas`.
	names: Vec<String>,
	prefix: String,
}

impl Shared {
	async fn new(port: u16, replicas: usize) -> Outcome<Self> {
		let valkey = OwnValkey::on(port).await?;
		let mut guild = Guild::with(0, vec![("GUILD_VALKEY_URL", valkey.url.clone())]).await?;
		let prefix = format!("guild:{}:v1", guild.database);
		let listed = format!("{prefix}:shards:{{shards}}:replicas");
		let mut names: Vec<String> = vec![];
		for _ in 0..replicas {
			guild.add().await?;
			// The name that is new in the list belongs to the replica that just started.
			let name = until("the new replica is listed", 10, async || {
				let all = valkey.cli(&["zrange", &listed, "0", "-1"]).await?;
				let mut all = all.lines().map(|name| name.trim().to_owned());
				Ok(all.find(|name| !name.is_empty() && !names.contains(name)))
			})
			.await?;
			names.push(name);
		}
		let receiver = Receiver::start().await?;
		let office = Office::open(&guild, &receiver, 1, 4).await?;
		settled(&guild, &office).await?;
		// Longer than the 5 seconds after which each replica renews its share.
		tokio::time::sleep(Duration::from_secs(6)).await;
		Ok(Self { valkey, guild, receiver, office, names, prefix })
	}

	/// The replica that Valkey names as the holder of the workspace's shard.
	async fn holder(&self) -> Outcome<Option<usize>> {
		let shard = Sha256::digest(self.office.workspace.id.as_str())[0] % 64;
		let name = self.valkey.cli(&["get", &format!("{}:shards:{{shards}}:{shard}", self.prefix)]).await?;
		Ok(self.names.iter().position(|known| known.as_str() == name.trim()))
	}

	/// How many connections listen for wake-ups.
	async fn listeners(&self) -> Outcome<String> {
		let said = self.valkey.cli(&["pubsub", "numsub", &format!("{}:wake", self.prefix)]).await?;
		Ok(said.lines().last().unwrap_or_default().trim().to_owned())
	}

	/// Writes one work item through this replica. Returns the seconds until the runtime has every event.
	async fn sent_after(&self, writer: usize) -> Outcome<f64> {
		let person = client(&self.guild.replicas[writer].url, "dev-person-alice");
		person.create_work_item(&self.office.workspace.id, &self.office.task(0), &random()).await?;
		let written = Instant::now();
		settled(&self.guild, &self.office).await?;
		Ok(written.elapsed().as_secs_f64())
	}
}

/// The check of shard holders. The replica that holds the workspace's shard dies without a word. Right
/// after that, another replica stores an event. The documents say: "After a crash, the others take over
/// within 20 seconds."
#[tokio::test(flavor = "multi_thread")]
async fn with_three_replicas_an_event_for_a_dead_holder_is_sent_within_the_takeover_time() -> Outcome {
	the_holder_dies(28227, 3).await
}

/// With two replicas nobody else hears the wake-up, so the replica that wrote sends at once.
#[tokio::test(flavor = "multi_thread")]
async fn with_two_replicas_an_event_for_a_dead_holder_is_sent_within_the_takeover_time() -> Outcome {
	the_holder_dies(28228, 2).await
}

async fn the_holder_dies(port: u16, replicas: usize) -> Outcome {
	let mut shared = Shared::new(port, replicas).await?;
	let holder = shared.holder().await?.ok_or("nobody known holds the shard")?;
	let writer = (0..replicas).find(|n| *n != holder).ok_or("too few replicas")?;
	let mut usual = vec![];
	for _ in 0..3 {
		usual.push(shared.sent_after(writer).await?);
	}
	shared.guild.replicas[holder].kill().await;
	let killed = Instant::now();
	let (named, listeners) = (shared.holder().await?, shared.listeners().await?);
	let waited = shared.sent_after(writer).await?;
	let taken = killed.elapsed().as_secs_f64();
	let (after, later) = (shared.holder().await?, shared.sent_after(writer).await?);
	println!("{replicas} replicas. Replica {holder} held the shard and replica {writer} wrote.");
	println!("seconds from the write to the last event at the runtime, while all lived: {usual:.2?}");
	println!("right after the holder died, Valkey named replica {named:?} as holder, with {listeners} listeners");
	println!("the event that was written then reached the runtime after {waited:.2} s, {taken:.2} s after the death");
	println!("then replica {after:?} held the shard, and the next event took {later:.2} s");
	println!("the receiver got {} pushes", shared.receiver.arrivals().len());
	assert!(waited <= 21.0, "an event waited {waited:.1} s, longer than the takeover may take");
	shared.guild.clean().await
}

/// Asks a replica to stop, as a platform does before it removes it.
fn ask_to_stop(replica: &Replica) -> Outcome {
	let address = replica.url.trim_start_matches("http://");
	let found = std::process::Command::new("pgrep").args(["-f", &format!("listen {address} ")]).output()?;
	let id = String::from_utf8(found.stdout)?.trim().to_owned();
	if id.is_empty() || id.contains('\n') {
		return Err(format!("which process listens on {address}? {id:?}").into());
	}
	std::process::Command::new("kill").args(["-TERM", &id]).status()?;
	Ok(())
}

/// A request is under way when its replica is asked to stop. The replica finishes it, as it must. The
/// event that it stores then has to reach the runtime like any other. The target in `spec/delivery.md`
/// is 1 second, and the check every 15 seconds is "a safety net and not the normal path".
#[tokio::test(flavor = "multi_thread")]
async fn an_event_that_a_stopping_replica_stores_is_sent_soon() -> Outcome {
	let shared = Shared::new(28229, 2).await?;
	let holder = shared.holder().await?.ok_or("nobody known holds the shard")?;
	let writer = 1 - holder;
	let usual = shared.sent_after(writer).await?;
	// The request comes in two parts, as from a slow client. The replica is asked to stop in between.
	let address = shared.guild.replicas[writer].url.trim_start_matches("http://").to_owned();
	let body = serde_json::to_string(&shared.office.task(0))?;
	let head = format!(
		"POST /v1/workspaces/{}/work-items HTTP/1.1\r\nhost: {address}\r\nauthorization: Bearer dev-person-alice\r\n\
		content-type: application/json\r\nidempotency-key: {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
		shared.office.workspace.id,
		random(),
		body.len()
	);
	let mut connection = tokio::net::TcpStream::connect(&address).await?;
	let (first, rest) = body.split_at(body.len() / 2);
	connection.write_all(format!("{head}{first}").as_bytes()).await?;
	tokio::time::sleep(Duration::from_millis(300)).await;
	ask_to_stop(&shared.guild.replicas[writer])?;
	tokio::time::sleep(Duration::from_secs(2)).await;
	connection.write_all(rest.as_bytes()).await?;
	let mut answer = String::new();
	connection.read_to_string(&mut answer).await?;
	let written = Instant::now();
	let status = answer.lines().next().unwrap_or_default().to_owned();
	assert!(status.contains(" 201"), "the stopping replica did not finish the request: {status:?}");
	settled(&shared.guild, &shared.office).await?;
	let waited = written.elapsed().as_secs_f64();
	println!("replica {holder} held the shard. Replica {writer} wrote and was asked to stop during the request.");
	println!("it answered {status:?}. While all lived, an event reached the runtime after {usual:.2} s.");
	println!("the event of the stopping replica reached the runtime after {waited:.2} s");
	assert!(waited <= 5.0, "an event that a stopping replica stored waited {waited:.1} s for the 15 s check");
	shared.guild.clean().await
}
