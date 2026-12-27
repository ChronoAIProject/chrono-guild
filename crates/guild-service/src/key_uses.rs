//! When each agent last came with a key of its own, in a call or with an open stream. A replica remembers it and
//! stores it about once a minute, so that every replica can tell which agents are away.

use std::{
	collections::{BTreeMap, HashMap},
	sync::Mutex,
	time::Duration,
};

use guild_contract::common::Timestamp;

use crate::{
	app::Shared,
	background::{drained, in_time, interval, report},
	docs::KeyUseDoc,
	fault::Fault,
};

const LOOK: Duration = Duration::from_secs(5);
/// How long a stored time may stay behind.
const BEHIND_MS: i64 = 60_000;

/// By the key of the document.
#[derive(Default)]
pub struct KeyUses(Mutex<HashMap<String, Use>>);

#[derive(Clone, Copy, Default)]
struct Use {
	at: i64,
	/// None before the first time.
	stored: Option<i64>,
}

impl KeyUses {
	pub fn note(&self, of: String, at: i64) {
		let mut uses = self.0.lock().expect("no holder panics");
		let last = uses.entry(of).or_default();
		last.at = last.at.max(at);
	}

	/// What is to be stored now. Forgets who has not come for a while.
	fn due(&self, now: i64) -> BTreeMap<String, i64> {
		let mut uses = self.0.lock().expect("no holder panics");
		let old = |time: i64| now - time >= BEHIND_MS;
		uses.retain(|_, last| last.stored != Some(last.at) || !old(last.at));
		let due = uses.iter().filter(|(_, last)| last.stored.is_none_or(|stored| stored < last.at && old(stored)));
		due.map(|(of, last)| (of.clone(), last.at)).collect()
	}

	fn stored(&self, all: BTreeMap<String, i64>) {
		let mut uses = self.0.lock().expect("no holder panics");
		for (of, at) in all {
			if let Some(last) = uses.get_mut(&of) {
				last.stored = Some(at);
			}
		}
	}
}

/// Until the replica drains.
pub async fn watch(app: Shared) {
	// Until a moment ago, a replica of an older version may have run, which stores nothing here. So the start of a
	// replica counts as a use by everyone.
	app.key_uses.note(KeyUseDoc::EVERYONE.to_owned(), now());
	let mut draining = app.draining.subscribe();
	let mut look = interval(LOOK);
	loop {
		tokio::select! {
			_ = look.tick() => report("uses of agent keys", in_time(store(&app)).await),
			() = drained(&mut draining) => return,
		}
	}
}

async fn store(app: &Shared) -> Result<(), Fault> {
	let due = app.key_uses.due(now());
	if due.is_empty() {
		return Ok(());
	}
	let mut tx = app.store.begin().await?;
	tx.load::<KeyUseDoc>(due.keys().cloned()).await?;
	for (of, at) in &due {
		let at = Timestamp(jiff::Timestamp::from_millisecond(*at).map_err(Fault::internal)?);
		// Another replica can have a later one.
		if tx.get::<KeyUseDoc>(of).await?.is_none_or(|doc| doc.at < at) {
			tx.put(&KeyUseDoc { of: of.clone(), at }).await?;
		}
	}
	tx.commit().await?;
	app.key_uses.stored(due);
	Ok(())
}

fn now() -> i64 {
	jiff::Timestamp::now().as_millisecond()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_time_is_stored_at_once_and_then_once_a_minute() {
		let uses = KeyUses::default();
		let due = |now: i64| {
			let due = uses.due(now);
			uses.stored(due.clone());
			due.into_values().collect::<Vec<_>>()
		};
		// An open stream comes every 15 seconds.
		let mut stored = vec![];
		for now in (0..300).map(|second| second * 1000) {
			if now % 15_000 == 0 {
				uses.note("agent".into(), now);
			}
			stored.extend(due(now));
		}
		assert_eq!(stored, [0, 60_000, 120_000, 180_000, 240_000]);
		// The last use is stored too, and then nothing is left.
		assert_eq!((due(299_999), due(300_000)), (vec![], vec![285_000]));
		assert!(!uses.0.lock().unwrap().is_empty());
		assert_eq!(due(345_000), vec![0; 0]);
		assert!(uses.0.lock().unwrap().is_empty());
	}
}
