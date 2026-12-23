//! Needs the Valkey of `compose.yaml`.

use std::time::{Duration, Instant};

use guild_valkey::{SHARDS, Settings, Shards, Signal, Valkey, shard_of};

fn connect(environment: &str) -> Valkey {
	let authority = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/dev-tls/ca.crt");
	let port = std::env::var("GUILD_TEST_VALKEY_PORT").unwrap_or_else(|_| "28201".into());
	let settings = Settings {
		address: format!("rediss://localhost:{port}"),
		user: Some("guild".into()),
		password: Some("development".into()),
		authority: Some(std::fs::read_to_string(authority).unwrap()),
		environment: environment.into(),
	};
	Valkey::new(settings).unwrap()
}

fn count(shards: &Shards) -> usize {
	shards.held().expect("Valkey is up").len()
}

#[tokio::test]
async fn replicas_split_the_shards_and_take_over() {
	let environment = format!("test-{}-{:?}", std::process::id(), std::time::SystemTime::now());
	let valkey = connect(&environment);
	let mut signals = valkey.listen();
	assert!(matches!(signals.recv().await, Some(Signal::Connected)));
	let [a, b, c] = ["a", "b", "c"].map(|name| Shards::new(Some(connect(&environment)), name.into()));
	let all = usize::from(SHARDS);
	assert!(a.held().is_none(), "a replica that never asked does everything");
	assert!(a.renew().await && !a.renew().await);
	assert_eq!(count(&a), all);
	assert!(matches!(signals.recv().await, Some(Signal::Shards)));

	let mut other = connect(&environment).listen();
	assert!(matches!(other.recv().await, Some(Signal::Connected)));
	b.renew().await;
	assert_eq!(count(&b), 0);
	a.renew().await;
	// Half of the shards belong to nobody now, and each of the two believes that the other has them.
	let kept = a.held().unwrap();
	let workspaces = (0..1000).map(|n| format!("wsp_{n}"));
	let (of_a, of_none): (Vec<_>, Vec<_>) = workspaces.partition(|w| kept.contains(&shard_of(w)));
	assert!(!a.tell(&of_none[0]).await.unwrap() && !b.tell(&of_none[0]).await.unwrap(), "nobody would do this work");
	assert!(b.tell(&of_a[0]).await.unwrap() && !a.tell(&of_a[0]).await.unwrap());
	assert!(b.renew().await);
	assert!(a.tell(&of_none[0]).await.unwrap());
	assert_eq!((count(&a), count(&b)), (all / 2, all / 2));
	assert!(a.held().unwrap().is_disjoint(&b.held().unwrap()));

	c.renew().await;
	a.renew().await;
	b.renew().await;
	c.renew().await;
	let held = [&a, &b, &c].map(|shards| shards.held().unwrap());
	assert_eq!(held.iter().flatten().collect::<std::collections::BTreeSet<_>>().len(), all, "{held:?}");
	assert!(held.iter().all(|held| held.len() >= 20), "{held:?}");

	// One leaves in good order, and what it had is free at once.
	c.leave().await;
	a.renew().await;
	b.renew().await;
	assert_eq!(count(&a) + count(&b), all);

	// One dies without a word, and what it had is free after the time limit.
	let died = Instant::now();
	while count(&a) < all {
		assert!(died.elapsed() < Duration::from_secs(20), "{} after 20 s", count(&a));
		tokio::time::sleep(Duration::from_secs(1)).await;
		a.renew().await;
	}
	assert!(died.elapsed() > Duration::from_secs(10));
	assert!(b.held().is_none(), "a replica that did not renew trusts nothing");
}
