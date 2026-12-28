//! Review 5. Whether a replica can go on using an old answer of NyxID past the promised time.

mod support;

use std::time::{Duration, Instant};

use guild_client::{
	Client,
	contract::{common::*, error::ErrorCode, ids::WorkspaceId, org::*},
};
use reqwest::StatusCode;
use serde_json::json;
use support::{nyxid::NyxId, *};
use tokio::task::JoinSet;

fn wanted() -> CreateWorkspace {
	CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Person("alice".into()),
		name: "Test".into(),
		key_prefix: format!("T{}", &random().to_uppercase()[..8]),
		spend_unit: None,
		limits: WorkspaceLimits::default(),
		external_id: None,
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

/// Alice through each replica, with a new sign-in.
fn signed_in(nyxid: &NyxId, guild: &Guild) -> [Client; 2] {
	let token = nyxid.person("alice");
	[0, 1].map(|n| client(&guild.replicas[n].url, &token))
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
		let alice = signed_in(&nyxid, &guild);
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

	/// The same with a second sign-in. A replica remembers a no for its token, so only a token that no replica
	/// has refused yet shows whether an old yes comes back. Returns that one.
	async fn warm_twice(&mut self) -> [Client; 2] {
		self.warm().await;
		let first = std::mem::replace(&mut self.alice, signed_in(&self.nyxid, &self.guild));
		self.warm().await;
		first
	}

	/// Reads through each replica in turn for this long. Returns when the last read that each replica
	/// accepted was sent, in seconds after `since`. Its answer can take longer, and says nothing about that.
	async fn watch(&self, since: Instant, seconds: f64) -> [Option<f64>; 2] {
		let (started, mut last_yes) = (Instant::now(), [None, None]);
		while started.elapsed().as_secs_f64() < seconds {
			for replica in [0, 1] {
				let sent = since.elapsed().as_secs_f64();
				if self.read(replica).await.is_ok() {
					last_yes[replica] = Some(sent);
				}
			}
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
		last_yes
	}

	async fn clears(&self) -> Outcome<(usize, usize)> {
		let clears = self.guild.all("identity_clears").await?;
		Ok((clears.len(), clears.iter().filter(|clear| clear["done"] == true).count()))
	}

	/// Every key that holds an answer or a generation, with its value and the milliseconds it has left.
	async fn entries(&self) -> Outcome<String> {
		let list = "local all = {} for _, key in ipairs(redis.call('KEYS', '*answers*')) do \
			all[#all + 1] = string.sub(key, -24) .. ' = ' .. redis.call('GET', key) .. ' for ' .. redis.call('PTTL', key) \
			end return table.concat(all, '; ')";
		self.valkey.cli(&["eval", list, "0"]).await
	}

	async fn metric(&self, replica: usize, start: &str) -> Outcome<String> {
		let page = reqwest::get(&self.guild.replicas[replica].metrics).await?.text().await?;
		Ok(page.lines().find(|line| line.starts_with(start)).unwrap_or_default().to_owned())
	}
}

/// The promise: without an event, a yes of NyxID counts for at most 30 seconds from the moment Guild
/// asked, on every replica, and the time does not grow when the shared cache has trouble.
///
/// Here the second replica's connection for commands stalls for 20 seconds, as a network path does
/// that drops packets and then delivers them. Its request to store the yes arrives when the stall ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_that_is_stored_late_still_ends_thirty_seconds_after_the_question() -> Outcome {
	stored_late(port(), false).await
}

/// The same, while someone else uses the second replica twice a second. Its failed calls make it
/// distrust Valkey, so it starts a new generation for everything on its first use after the stall.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_that_is_stored_late_ends_in_time_on_a_replica_that_is_in_use() -> Outcome {
	stored_late(port(), true).await
}

async fn stored_late(port: u16, in_use: bool) -> Outcome {
	let setup = Setup::new(port).await?;
	// Someone else was remembered before, as on any day after the first. So Valkey knows the script
	// that stores an answer.
	let bob = client(&setup.guild.replicas[0].url, &setup.nyxid.person("bob"));
	assert_eq!(bob.get_workspace(&setup.workspace).await.unwrap_err().code(), Some(ErrorCode::NotFound));
	setup.nyxid.slow(Duration::from_millis(1500));
	let asked = Instant::now();
	let slow = {
		let (alice, workspace) = (setup.alice[1].clone(), setup.workspace.clone());
		tokio::spawn(async move { alice.get_workspace(&workspace).await.map(drop).map_err(|error| error.code()) })
	};
	tokio::time::sleep(Duration::from_millis(700)).await;
	// Connection 0 is the one for commands. Connection 1 listens for wake-ups and stays healthy.
	setup.line.hold(Stall::Connection(0));
	assert_eq!(slow.await?, Ok(()), "the second replica asked NyxID and got a yes");
	setup.nyxid.slow(Duration::ZERO);
	setup.nyxid.revoke("alice");
	assert_eq!(setup.read(0).await, Err(Some(ErrorCode::Unauthenticated)), "the yes is not in the cache yet");
	let others = in_use.then(|| {
		let (bob, workspace) =
			(client(&setup.guild.replicas[1].url, &setup.nyxid.person("bob")), setup.workspace.clone());
		tokio::spawn(async move {
			loop {
				let _ = bob.get_workspace(&workspace).await;
				tokio::time::sleep(Duration::from_millis(500)).await;
			}
		})
	});

	tokio::time::sleep(Duration::from_secs(20).saturating_sub(asked.elapsed())).await;
	assert_eq!(setup.read(0).await, Err(Some(ErrorCode::Unauthenticated)), "still not, 20 s after the question");
	println!("second replica during the stall: {}", setup.metric(1, "guild_valkey_up").await?);
	println!("entries before the stall ends: {}", setup.entries().await?);
	setup.line.hold(Stall::Nothing);
	tokio::time::sleep(Duration::from_millis(500)).await;
	println!("entries after the stall ended: {}", setup.entries().await?);

	let mut last_yes = [None, None];
	while asked.elapsed() < Duration::from_secs(50) {
		for replica in [0, 1] {
			let sent = asked.elapsed().as_secs_f64();
			if setup.read(replica).await.is_ok() {
				last_yes[replica] = Some(sent);
			}
		}
		tokio::time::sleep(Duration::from_millis(500)).await;
	}
	println!("seconds after the question at which each replica last accepted the revoked token: {last_yes:?}");
	println!("second replica after the stall: {}", setup.metric(1, "guild_valkey_up").await?);
	if let Some(others) = others {
		others.abort();
	}
	assert!(
		last_yes.iter().flatten().all(|at| *at <= 30.0),
		"a token that NyxID had revoked was accepted {last_yes:?} s after Guild last asked about it"
	);
	setup.guild.clean().await
}

/// One replica's connection for commands goes silent and stays open, as when a network path drops
/// packets and sends no reset. A new connection would work at once, and Valkey itself is healthy.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_whose_connection_went_silent_opens_a_new_one() -> Outcome {
	let setup = Setup::new(port()).await?;
	setup.warm().await;
	let (stalled, mut asked) = (Instant::now(), setup.nyxid.questions());
	setup.line.hold(Stall::Connection(0));
	let mut up_again = None;
	println!("seconds into the stall, the second replica's gauge, its reads, questions to NyxID in that time");
	for window in 0..9 {
		let mut reads = 0;
		while stalled.elapsed() < Duration::from_secs(5 * (window + 1)) {
			assert_eq!(setup.read(1).await, Ok(()), "the fallback asks NyxID");
			reads += 1;
			tokio::time::sleep(Duration::from_millis(200)).await;
		}
		let (up, now) = (setup.metric(1, "guild_valkey_up").await?, setup.nyxid.questions());
		println!("  {:>2} s: {up}, {reads} reads, {} questions", 5 * (window + 1), now - asked);
		asked = now;
		if window > 0 && up.ends_with(" 1") {
			up_again.get_or_insert(stalled.elapsed().as_secs());
		}
	}
	println!("  {}", setup.metric(1, "guild_valkey_errors_total").await?);
	setup.line.hold(Stall::Nothing);
	let released = Instant::now();
	let back = until("the second replica uses Valkey again", 30, async || {
		let _ = setup.read(1).await;
		Ok(setup.metric(1, "guild_valkey_up").await?.ends_with(" 1").then(|| released.elapsed().as_secs_f64()))
	})
	.await?;
	println!("the stall lasted 45 s. After it ended, the replica used Valkey again within {back:.1} s.");
	assert!(up_again.is_some(), "for 45 s the replica never opened a new connection to a Valkey that was healthy");
	setup.guild.clean().await
}

/// The promise: within 5 seconds after Guild receives the event, on every replica.
///
/// NyxID sends many events at once, as it does when it repeats what Guild did not answer, or when an
/// administrator signs a whole organization out. Alice's event is accepted last.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_that_arrives_in_a_burst_is_still_done_within_five_seconds() -> Outcome {
	let setup = Setup::new(port()).await?;
	let burst: usize = std::env::var("REVIEW5_BURST").ok().and_then(|n| n.parse().ok()).unwrap_or(1500);
	setup.warm().await;
	setup.nyxid.revoke("alice");
	let started = Instant::now();
	let mut sent = JoinSet::new();
	for n in 0..burst {
		let (nyxid, url) = (setup.nyxid.clone(), setup.guild.replicas[n % 2].url.clone());
		sent.spawn(async move {
			let data = json!({ "user_id": format!("user-{n}") });
			nyxid.tell_as(&url, &format!("a-{n:06}"), "user.tokens_revoked", data).await
		});
		if sent.len() >= 48 {
			assert_eq!(sent.join_next().await.unwrap()??, StatusCode::NO_CONTENT);
		}
	}
	while let Some(answer) = sent.join_next().await {
		assert_eq!(answer??, StatusCode::NO_CONTENT);
	}
	let burst_took = started.elapsed().as_secs_f64();
	let before = setup.clears().await?;
	let data = json!({ "user_id": "alice" });
	let accepted = setup.nyxid.tell_as(&setup.guild.replicas[0].url, "z-alice", "user.disabled", data).await?;
	assert_eq!(accepted, StatusCode::NO_CONTENT);
	let received = Instant::now();
	let last_yes = setup.watch(received, 20.0).await;
	let after_six = setup.clears().await?;
	let all_done = until("every clear is done", 120, async || {
		let (stored, done) = setup.clears().await?;
		Ok((stored == done).then(|| received.elapsed().as_secs_f64()))
	})
	.await?;
	println!("{burst} events were accepted in {burst_took:.1} s. Then (stored, done) was {before:?}.");
	println!("seconds after Alice's event was accepted at which each replica last accepted her: {last_yes:?}");
	println!("20 s after her event (stored, done) was {after_six:?}. Every clear was done after {all_done:.1} s.");
	assert!(
		last_yes.iter().flatten().all(|at| *at <= 5.0),
		"Alice was accepted {last_yes:?} s after Guild had received the event that disabled her"
	);
	setup.guild.clean().await
}

/// Valkey freezes for 12 seconds and loses nothing. The event arrives while it is frozen.
#[tokio::test(flavor = "multi_thread")]
async fn a_frozen_valkey_brings_no_old_yes_back() -> Outcome {
	let mut setup = Setup::new(port()).await?;
	let unused = setup.warm_twice().await;
	setup.valkey.pause().await?;
	setup.nyxid.revoke("alice");
	let accepted =
		setup.nyxid.tell(&setup.guild.replicas[0].url, "user.disabled", json!({ "user_id": "alice" })).await?;
	let received = Instant::now();
	assert_eq!(accepted, StatusCode::NO_CONTENT);
	let during = setup.watch(received, 11.0).await;
	setup.valkey.resume().await?;
	setup.alice = unused;
	let after = setup.watch(received, 20.0).await;
	println!("frozen Valkey: last yes during the freeze {during:?}, after it {after:?}");
	assert_eq!((during, after), ([None, None], [None, None]), "an old yes counted after the event was received");
	// It works again afterwards.
	setup.nyxid.allow("alice");
	setup.alice = signed_in(&setup.nyxid, &setup.guild);
	setup.warm().await;
	until("both replicas use Valkey again", 20, async || {
		Ok((setup.metric(0, "guild_valkey_up").await? == "guild_valkey_up 1"
			&& setup.metric(1, "guild_valkey_up").await? == "guild_valkey_up 1")
			.then_some(()))
	})
	.await?;
	setup.guild.clean().await
}

/// Valkey dies and comes back with what it held before the clear, so it has lost a clear that it had
/// confirmed. The rules allow the old yes until 30 seconds after the question.
#[tokio::test(flavor = "multi_thread")]
async fn a_valkey_that_comes_back_with_old_data_brings_no_old_yes_back() -> Outcome {
	let mut setup = Setup::new(port()).await?;
	let asked = Instant::now();
	let unused = setup.warm_twice().await;
	setup.valkey.cli(&["save"]).await?;
	setup.nyxid.revoke("alice");
	setup.nyxid.tell(&setup.guild.replicas[0].url, "user.disabled", json!({ "user_id": "alice" })).await?;
	until("both replicas refuse Alice", 5, async || {
		Ok((setup.read(0).await.is_err() && setup.read(1).await.is_err()).then_some(()))
	})
	.await?;
	println!("before the crash: {}", setup.entries().await?);
	setup.valkey.crash_and_start().await?;
	println!("after the crash: {}", setup.entries().await?);
	setup.alice = unused;
	let last_yes = setup.watch(asked, 32.0).await;
	println!("Valkey came back with the old yes. Seconds after the question of each replica's last yes: {last_yes:?}");
	assert!(last_yes.iter().flatten().all(|at| *at <= 30.0), "{last_yes:?}");
	// The empty kind of loss.
	setup.nyxid.allow("alice");
	setup.alice = signed_in(&setup.nyxid, &setup.guild);
	setup.warm().await;
	setup.nyxid.revoke("alice");
	setup.valkey.cli(&["flushall"]).await?;
	assert_eq!(setup.watch(Instant::now(), 3.0).await, [None, None], "an emptied Valkey gave a yes");
	setup.guild.clean().await
}

/// The replica that stored the event cannot reach Valkey and dies before anyone did the clear.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_between_storing_and_doing_a_clear_loses_nothing() -> Outcome {
	let mut setup = Setup::new(port()).await?;
	setup.warm().await;
	setup.line.set(false);
	setup.nyxid.revoke("alice");
	let accepted =
		setup.nyxid.tell(&setup.guild.replicas[1].url, "user.disabled", json!({ "user_id": "alice" })).await?;
	let received = Instant::now();
	setup.guild.replicas[1].kill().await;
	assert_eq!(accepted, StatusCode::NO_CONTENT);
	let mut last_yes = None;
	while received.elapsed() < Duration::from_secs(8) {
		let sent = received.elapsed().as_secs_f64();
		if setup.read(0).await.is_ok() {
			last_yes = Some(sent);
		}
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
	println!(
		"the replica that stored the event died at once. The other one's last yes: {last_yes:?} s after the event"
	);
	assert!(last_yes.is_none_or(|at| at <= 5.0), "{last_yes:?}");
	setup.guild.clean().await
}

/// Events that are wrongly signed, old, altered, repeated or of an unknown shape.
#[tokio::test(flavor = "multi_thread")]
async fn only_events_that_nyxid_signed_just_now_clear_anything() -> Outcome {
	let setup = Setup::new(port()).await?;
	let (nyxid, url) = (&setup.nyxid, setup.guild.replicas[0].url.clone());
	let event = |id: &str, kind: &str, data: serde_json::Value| {
		json!({ "event_id": id, "occurred_at": "2026-12-22T00:00:00Z", "event_type": kind, "data": data }).to_string()
	};
	let now = || jiff::Timestamp::now().as_second();
	let sign = |at: i64, body: &str| NyxId::event_signature(nyxid::EVENT_SECRET, &at.to_string(), body);
	let body = event("e-1", "user.disabled", json!({ "user_id": "alice" }));
	let mut answers = vec![];
	let mut send = async |what: &'static str, delivery: &str, at: i64, signature: String, body: &str| -> Outcome {
		let status = nyxid.send_event(&url, delivery, &at.to_string(), &signature, body.to_owned()).await?;
		answers.push((what, status.as_u16(), setup.clears().await?.0));
		Ok(())
	};
	let at = now();
	let wrong_secret = NyxId::event_signature("another-secret", &at.to_string(), &body);
	send("signed with another secret", "e-1", at, wrong_secret, &body).await?;
	send("signed for another time", "e-1", at, sign(at - 1, &body), &body).await?;
	send("signed for another body", "e-1", at, sign(at, &body.replace("alice", "bob")), &body).await?;
	send("no signature", "e-1", at, String::new(), &body).await?;
	// Time passes between a signature and its check. These stay 10 s away from the limit of 300 s.
	let (old, ahead) = (now() - 310, now() + 310);
	send("310 s old", "e-1", old, sign(old, &body), &body).await?;
	send("310 s ahead", "e-1", ahead, sign(ahead, &body), &body).await?;
	send("another delivery id", "e-2", at, sign(at, &body), &body).await?;
	let unknown = event("e-3", "user.renamed", json!({ "user_id": "alice" }));
	send("a kind that Guild does not know", "e-3", at, sign(at, &unknown), &unknown).await?;
	let more = event("e-4", "user.disabled", json!({ "user_id": "alice", "reason": "left" }));
	send("a known kind with one more field", "e-4", at, sign(at, &more), &more).await?;
	send("in capital letters", "e-1", at, sign(at, &body).to_uppercase(), &body).await?;
	let (recent, other) = (now() - 290, body.replace("e-1", "e-5"));
	send("290 s old", "e-5", recent, sign(recent, &other), &other).await?;
	send("the first one once more", "e-1", now(), sign(now(), &body), &body).await?;
	println!("\nEvents: what, status, clears stored after it");
	for answer in &answers {
		println!("  {answer:?}");
	}
	// A kind that Guild does not know clears everything, and a field that it does not know changes nothing.
	// The same event a second time is accepted and stores nothing.
	let expected = [
		(401, 0),
		(401, 0),
		(401, 0),
		(401, 0),
		(401, 0),
		(401, 0),
		(400, 0),
		(204, 1),
		(204, 2),
		(204, 3),
		(204, 4),
		(204, 4),
	];
	let got: Vec<(u16, usize)> = answers.iter().map(|(_, status, stored)| (*status, *stored)).collect();
	assert_eq!(got, expected);
	setup.guild.clean().await
}

/// NyxID withdraws its signing key. One replica has no Valkey, and its keys are in its own memory.
/// An assertion is never asked about, so only the key stands between it and Guild.
#[tokio::test(flavor = "multi_thread")]
async fn an_assertion_under_a_withdrawn_key_stops_counting_on_both_replicas() -> Outcome {
	let setup = Setup::new(port()).await?;
	let long = |nyxid: &NyxId| {
		let mut claims = NyxId::assertion_claims("alice");
		claims["exp"] = (jiff::Timestamp::now().as_second() + 600).into();
		nyxid.sign(&claims)
	};
	let says = async |replica: usize, assertion: &str| -> Outcome<u16> {
		let url = format!("{}/v1/workspaces/{}", setup.guild.replicas[replica].url, setup.workspace);
		Ok(reqwest::Client::new().get(url).header("x-nyxid-identity-token", assertion).send().await?.status().as_u16())
	};
	let old = long(&setup.nyxid);
	assert_eq!((says(0, &old).await?, says(1, &old).await?), (200, 200));
	setup.nyxid.replace_key().await?;
	setup.line.set(false);
	// With an event.
	let accepted = setup.nyxid.tell(&setup.guild.replicas[0].url, "signing_keys.changed", json!({})).await?;
	let received = Instant::now();
	assert_eq!(accepted, StatusCode::NO_CONTENT);
	let mut last_yes = [None, None];
	while received.elapsed() < Duration::from_secs(8) {
		for replica in [0, 1] {
			let sent = received.elapsed().as_secs_f64();
			if says(replica, &old).await? == 200 {
				last_yes[replica] = Some(sent);
			}
		}
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
	let new = long(&setup.nyxid);
	println!("old key withdrawn with an event: last yes under it {last_yes:?} s after the event");
	assert!(last_yes.iter().flatten().all(|at| *at <= 5.0), "{last_yes:?}");
	assert_eq!((says(0, &new).await?, says(1, &new).await?), (200, 200), "the new key does not count");

	// Without an event, and with nobody who brings a token under the new key.
	let fetched = Instant::now();
	setup.nyxid.replace_key().await?;
	let mut last_yes = [None, None];
	while fetched.elapsed() < Duration::from_secs(66) {
		for replica in [0, 1] {
			let sent = fetched.elapsed().as_secs_f64();
			if says(replica, &new).await? == 200 {
				last_yes[replica] = Some(sent);
			}
		}
		tokio::time::sleep(Duration::from_millis(200)).await;
	}
	println!("old key withdrawn without an event: last yes under it {last_yes:?} s after the keys were fetched");
	assert!(last_yes.iter().flatten().all(|at| *at <= 60.0), "{last_yes:?}");
	setup.guild.clean().await
}
