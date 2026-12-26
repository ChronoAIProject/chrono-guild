//! The script in Valkey and the proven rule for a replica alone decide the same. Needs the Valkey of `compose.yaml`.

use std::{collections::HashMap, time::Instant};

use guild_rules::rates::{self, Share};
use support::{AUTHORITY, environment, port};

#[allow(dead_code)]
mod support;

const HOUR_US: u64 = 3_600_000_000;

/// Good enough to choose cases, and the same on every run.
struct Dice(u64);

impl Dice {
	fn up_to(&mut self, most: u64) -> u64 {
		self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
		(self.0 >> 33) % (most + 1)
	}
}

#[tokio::test]
async fn the_script_decides_as_the_proven_rule() {
	let text = include_str!("../src/rate.lua");
	let clock = "redis.call('TIME')";
	assert_eq!(text.matches(clock).count(), 1);
	let script = redis::Script::new(&text.replace(clock, "{ ARGV[#ARGV - 1], ARGV[#ARGV] }"));
	let authority = std::fs::read(AUTHORITY).unwrap();
	let certificates = redis::TlsCertificates { client_tls: None, root_cert: Some(authority) };
	let address = format!("rediss://guild:development@localhost:{}", port());
	let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
	let client = redis::Client::build_with_tls(address, certificates).unwrap();
	let mut valkey = client.get_multiplexed_async_connection().await.unwrap();
	let environment = environment();
	let mut dice = Dice(1);
	// The keys live by the server's own clock, so the shortest interval is a minute and none ends during the test.
	let limits: Vec<_> = (0..8)
		.map(|n| {
			let share = Share { every_us: HOUR_US / 60 + dice.up_to(HOUR_US), burst: 1 + dice.up_to(5) };
			(format!("guild:{environment}:rate:{n}"), share)
		})
		.collect();
	let mut kept: HashMap<&str, u64> = HashMap::new();
	let mut now = 1_798_000_000_000_000;
	let (mut let_in, mut refused) = (0, 0);
	for case in 0..5_000 {
		now += [0, 1, dice.up_to(HOUR_US / 10), dice.up_to(2 * HOUR_US)][dice.up_to(3) as usize];
		let first = dice.up_to(7) as usize;
		let asked: Vec<_> = (0..=dice.up_to(3) as usize).map(|n| &limits[(first + n) % limits.len()]).collect();
		let found: Vec<_> =
			asked.iter().map(|(key, share)| rates::find(kept.get(key.as_str()).copied(), now, *share)).collect();
		let expected = match rates::refusing(&found) {
			Some(which) => (which + 1, found[which].wait_us),
			None => (0, 0),
		};
		let mut call = script.prepare_invoke();
		for (key, share) in &asked {
			call.key(key).arg(share.every_us).arg(share.burst);
		}
		let sent = Instant::now();
		let answer: (usize, u64) =
			call.arg(now / 1_000_000).arg(now % 1_000_000).invoke_async(&mut valkey).await.unwrap();
		assert_eq!(answer, expected, "case {case}: {asked:?} at {now}");
		if answer.0 > 0 {
			refused += 1;
			continue;
		}
		let_in += 1;
		for ((key, _), found) in asked.iter().zip(&found) {
			kept.insert(key, found.full_us);
		}
		let (key, full) = (&asked[0].0, found[0].full_us);
		let (stored, left_ms): (u64, u64) = redis::pipe().get(key).pttl(key).query_async(&mut valkey).await.unwrap();
		assert_eq!(stored, full);
		// Valkey may forget a limit only when its allowance is full again.
		assert!(u128::from(left_ms) * 1000 + sent.elapsed().as_micros() >= u128::from(full - now), "case {case}");
	}
	assert!(let_in > 1_000 && refused > 1_000, "{let_in} let in, {refused} refused");
}
