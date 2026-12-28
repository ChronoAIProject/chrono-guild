//! Counts and signals share one connection. If only one of them is late, the other goes on. Needs the Valkey of
//! `compose.yaml`.

use std::time::{Duration, Instant};

use guild_valkey::{Count, Limiter, Rate, Shards};
use support::{connect, environment, late::late};

#[allow(dead_code)]
mod support;

/// A replica stops asking for 2 seconds. Whatever gets no answer for this long has stopped as well.
const LESS_THAN_A_PAUSE: Duration = Duration::from_millis(1500);

fn one<'a>(of: &'a [&'a str], burst: u32) -> [Count<'a>; 1] {
	[Count { name: "requests", of, rate: Rate { per_second: 1, burst } }]
}

#[tokio::test]
async fn late_counts_stop_no_signal() {
	let environment = environment();
	let way = late(":requests:", Duration::from_millis(60), &environment).await;
	let counts = Limiter::new(Some(way.valkey.clone()), 2);
	let signals = Shards::new(Some(way.valkey.clone()), "a".into());
	assert!(signals.tell_streams("wsp_1").await);
	for _ in 0..10 {
		counts.take(&one(&["alice"], 100)).await.unwrap();
	}
	let stopped = Instant::now();
	assert!(way.came() < 10, "it goes on asking for counts");
	while !signals.tell_streams("wsp_1").await {
		assert!(stopped.elapsed() < LESS_THAN_A_PAUSE, "late counts stopped the signals");
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
}

#[tokio::test]
async fn late_signals_stop_no_count() {
	let environment = environment();
	let way = late(":streams", Duration::from_millis(120), &environment).await;
	let counts = Limiter::new(Some(way.valkey.clone()), 2);
	let of_another = Limiter::new(Some(connect(&environment)), 2);
	let signals = Shards::new(Some(way.valkey.clone()), "a".into());
	for _ in 0..10 {
		assert!(!signals.tell_streams("wsp_1").await);
	}
	let stopped = Instant::now();
	assert!(way.came() < 10, "it goes on sending signals");
	// What this replica counts, the other one knows.
	for n in 0.. {
		let who = format!("person {n}");
		counts.take(&one(&[&who], 1)).await.unwrap();
		if of_another.take(&one(&[&who], 1)).await.is_err() {
			return;
		}
		assert!(stopped.elapsed() < LESS_THAN_A_PAUSE, "late signals stopped the counts");
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
}
