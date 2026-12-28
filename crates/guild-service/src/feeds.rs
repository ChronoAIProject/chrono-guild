//! New events of a workspace, read once for all streams of this process that follow it. The database
//! decides what exists. This only saves reads: whoever finds a gap here reads from there. What this process
//! has stored itself is not read again.

use std::{
	collections::{HashMap, VecDeque},
	sync::{
		Arc, Mutex, Weak,
		atomic::{AtomicU64, Ordering},
	},
};

use crate::{
	app::Shared,
	docs::{EventDoc, KeptDoc},
	events::events_gone,
	fault::Fault,
	store::Query,
	wakes::Wakes,
};

/// How many recent events of one workspace stay in memory.
const KEPT: usize = 256;
pub const AT_ONCE: usize = 100;

/// By the id of a workspace, or of a runtime whose streams or connections changed.
#[derive(Default)]
pub struct Feeds(Mutex<HashMap<String, Followed>>);

#[derive(Default)]
struct Followed {
	feed: Arc<Feed>,
	streams: Vec<Weak<Wakes>>,
	/// Signals of this process that have not come back from Valkey. They say nothing new.
	expected: usize,
}

#[derive(Default)]
pub struct Feed {
	/// Rises when there may be something new.
	signals: AtomicU64,
	tail: tokio::sync::Mutex<Tail>,
}

#[derive(Default)]
struct Tail {
	/// All that the database has from the first one here up to `end`.
	events: VecDeque<Arc<EventDoc>>,
	end: u64,
	/// The signal after which a read found nothing beyond `end`.
	complete_at: Option<u64>,
}

impl Feeds {
	/// From now on, `bell` gets this name whenever there may be something new.
	pub fn follow(&self, name: &str, bell: &Arc<Wakes>) -> Arc<Feed> {
		let mut all = self.0.lock().expect("no holder panics");
		let followed = all.entry(name.to_owned()).or_default();
		followed.streams.push(Arc::downgrade(bell));
		// The first read of a new stream asks the database, whatever the others believe.
		followed.feed.signals.fetch_add(1, Ordering::SeqCst);
		followed.feed.clone()
	}

	/// Takes the events of one transaction right after its commit.
	pub fn stored(&self, docs: Vec<EventDoc>) {
		let Some(first) = docs.first() else { return };
		let feed =
			self.0.lock().expect("no holder panics").get(first.event.workspaceid.as_str()).map(|f| f.feed.clone());
		if let Some(feed) = feed {
			feed.stored(docs);
		}
	}

	/// This process has committed something, and [`Self::stored`] has its events.
	pub fn wake(&self, name: &str) {
		if let Some(followed) = self.0.lock().expect("no holder panics").get(name) {
			followed.wake(name);
		}
	}

	/// The next signal with this name is the one that this process has just sent. If one of another replica
	/// comes before it, the streams look when this one comes.
	pub fn expect(&self, name: &str) {
		if let Some(followed) = self.0.lock().expect("no holder panics").get_mut(name) {
			followed.expected += 1;
		}
	}

	pub fn heard(&self, name: &str) {
		if let Some(followed) = self.0.lock().expect("no holder panics").get_mut(name) {
			match followed.expected {
				0 => followed.ring(name),
				_ => followed.expected -= 1,
			}
		}
	}

	/// Whether a stream with this name is open in this process.
	#[cfg(feature = "mock")]
	pub fn is_open(&self, name: &str) -> bool {
		let feeds = self.0.lock().expect("no holder panics");
		feeds.get(name).is_some_and(|followed| followed.streams.iter().any(|bell| bell.strong_count() > 0))
	}

	/// In case a signal was lost. Also forgets what nobody follows any more.
	pub fn tell_all(&self) {
		self.0.lock().expect("no holder panics").retain(|name, followed| {
			followed.streams.retain(|bell| bell.strong_count() > 0);
			// One that is still on its way costs a read. One that was lost must not hide another one.
			followed.expected = 0;
			followed.ring(name);
			!followed.streams.is_empty()
		});
	}
}

impl Followed {
	fn ring(&self, name: &str) {
		self.feed.signals.fetch_add(1, Ordering::SeqCst);
		self.wake(name);
	}

	fn wake(&self, name: &str) {
		self.streams.iter().filter_map(Weak::upgrade).for_each(|bell| bell.add(name));
	}
}

impl Tail {
	/// How many events here are after this position. Its distance from `end` can be more, because old progress is gone.
	fn ahead(&self, position: u64) -> usize {
		self.events.len() - self.events.partition_point(|doc| doc.event.sequence.get() <= position)
	}

	fn add(&mut self, docs: impl IntoIterator<Item = EventDoc>) {
		self.events.extend(docs.into_iter().map(Arc::new));
		self.end = self.events.back().map_or(self.end, |doc| doc.event.sequence.get());
		let surplus = self.events.len().saturating_sub(KEPT);
		self.events.drain(..surplus);
	}
}

impl Feed {
	/// If they do not follow the last one here, or someone is reading, the next reader asks the database.
	fn stored(&self, docs: Vec<EventDoc>) {
		match self.tail.try_lock() {
			Ok(mut tail) if docs[0].event.sequence.get() == tail.end + 1 => tail.add(docs),
			_ => drop(self.signals.fetch_add(1, Ordering::SeqCst)),
		}
	}

	/// The next events after this position, at most [`AT_ONCE`]. If there are fewer, there were no more.
	pub async fn after(&self, app: &Shared, workspace: &str, position: u64) -> Result<Vec<Arc<EventDoc>>, Fault> {
		let mut tail = self.tail.lock().await;
		if position > tail.end {
			*tail = Tail { end: position, ..Default::default() };
		}
		let first = tail.events.front().map_or(tail.end + 1, |doc| doc.event.sequence.get());
		if first > position + 1 {
			drop(tail);
			return Ok(read(app, workspace, position).await?.into_iter().map(Arc::new).collect());
		}
		let signal = self.signals.load(Ordering::SeqCst);
		if tail.complete_at != Some(signal) && tail.ahead(position) < AT_ONCE {
			let found = read(app, workspace, tail.end).await?;
			tail.complete_at = (found.len() < AT_ONCE).then_some(signal);
			tail.add(found);
		}
		let passed = tail.events.len() - tail.ahead(position);
		Ok(tail.events.iter().skip(passed).take(AT_ONCE).cloned().collect())
	}
}

async fn read(app: &Shared, workspace: &str, position: u64) -> Result<Vec<EventDoc>, Fault> {
	crate::background::in_time(async {
		let mut tx = app.store.begin().await?;
		let after = Some(format!("{workspace}/{position:019}"));
		let found: Vec<EventDoc> =
			tx.find(Query::default().is("workspace", workspace).after(after).limit(AT_ONCE)).await?;
		// It waits until most of the database has them. A new primary could otherwise lose one and give its
		// number to another event.
		tx.commit().await?;
		// The next one can only be missing if it was deleted. That is fine for old progress.
		if found.first().is_some_and(|doc| doc.event.sequence.get() != position + 1) {
			let kept: Option<KeptDoc> = app.store.begin().await?.get(workspace).await?;
			if kept.is_some_and(|kept| kept.gone.get() > position) {
				return Err(events_gone());
			}
		}
		Ok(found)
	})
	.await
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_the_own_signal_is_passed_over() {
		let (feeds, bell) = (Feeds::default(), Arc::default());
		let _feed = feeds.follow("w", &bell);
		let rung = |what: &dyn Fn()| {
			what();
			!bell.now().is_empty()
		};
		assert!(rung(&|| feeds.wake("w")));
		feeds.expect("w");
		assert!(!rung(&|| feeds.heard("w")));
		assert!(rung(&|| feeds.heard("w")));
		// The own signal was lost.
		feeds.expect("w");
		assert!(rung(&|| feeds.tell_all()));
		assert!(rung(&|| feeds.heard("w")));
	}
	fn doc(sequence: u64) -> EventDoc {
		let event = serde_json::json!({
			"specversion": "1.0", "id": "evt_01kd2yq6v8w3x5z7a9b1c2d3e5", "source": "/", "subject": "w",
			"time": "2026-12-23T00:00:00Z", "datacontenttype": "application/json", "dataschema": "/",
			"workspaceid": "wsp_01kd2yq6v8w3x5z7a9b1c2d3e4", "sequence": format!("{sequence:019}"),
			"actortype": "system", "type": "workspace.updated",
			"data": { "id": "wsp_01kd2yq6v8w3x5z7a9b1c2d3e4", "revision": 1, "fields": [], "state": "active" },
		});
		serde_json::from_value(serde_json::json!({ "event": event, "visible_to": [] })).unwrap()
	}

	#[test]
	fn a_hole_does_not_look_like_enough_events() {
		let mut tail = Tail::default();
		tail.add([1, 2, 250, 251].map(doc));
		assert_eq!([0, 1, 2, 100, 250, 251].map(|position| tail.ahead(position)), [4, 3, 2, 2, 1, 0]);
	}

	#[test]
	fn own_events_stay_in_memory_only_if_nothing_is_missing_before_them() {
		let feed = Feed::default();
		// What a reader leaves that has just seen everything.
		*feed.tail.try_lock().unwrap() = Tail { end: 2, complete_at: Some(0), ..Default::default() };
		let state = || {
			let tail = feed.tail.try_lock().unwrap();
			(tail.end, tail.complete_at == Some(feed.signals.load(Ordering::SeqCst)))
		};
		feed.stored(vec![doc(3), doc(4)]);
		assert_eq!(state(), (4, true));
		// Another replica stored the fifth one.
		feed.stored(vec![doc(6)]);
		assert_eq!(state(), (4, false), "the next reader asks the database");

		let feed = Feed::default();
		let reading = feed.tail.try_lock().unwrap();
		feed.stored(vec![doc(1)]);
		assert_ne!(feed.signals.load(Ordering::SeqCst), 0, "a reader may have asked before the commit");
		drop(reading);
	}
}
