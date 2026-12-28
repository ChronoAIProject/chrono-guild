//! What NyxID said counts no longer after an outage of Valkey. Needs the Valkey of `compose.yaml`.

use std::time::Duration;

use futures_util::future::join_all;
use guild_valkey::Answers;
use support::{environment, late::late};

#[allow(dead_code)]
mod support;

/// Each new generation makes every replica forget what it knows of NyxID, so one outage may start only one.
#[tokio::test]
async fn an_outage_starts_one_new_generation_for_all_who_ask() {
	// Only a new generation is a command of its own. Everything else here is in a script.
	let way = late("\r\nSET\r\n", Duration::ZERO, &environment()).await;
	let answers = Answers::new(way.valkey.clone());
	let before = answers.everything().await.unwrap();
	assert_eq!((answers.everything().await.as_ref(), way.came()), (Ok(&before), 0));

	way.slow(Duration::from_millis(120));
	while way.valkey.is_up() {
		assert!(answers.clear_user("alice").await.is_err());
	}
	way.slow(Duration::ZERO);
	way.valkey.connect(Duration::from_secs(10)).await.unwrap();
	let during = way.came();

	let after = join_all((0..50).map(|_| answers.everything())).await;
	assert_eq!(way.came() - during, 1);
	let new = after[0].as_ref().unwrap();
	assert!(*new != before && after.iter().all(|one| one.as_ref() == Ok(new)));
	assert_eq!((answers.everything().await.as_ref(), way.came() - during), (Ok(new), 1));
}
