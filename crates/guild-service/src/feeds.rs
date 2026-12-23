//! New events of a workspace, read once for all streams of this process that follow it. The database
//! decides what exists. This only saves reads: whoever finds a gap here reads from there.

use std::{
	collections::{HashMap, VecDeque},
	sync::{
		Arc, Mutex, Weak,
		atomic::{AtomicU64, Ordering},
	},
};

use crate::{app::Shared, docs::EventDoc, events::events_gone, fault::Fault, store::Query, wakes::Wakes};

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
}

#[derive(Default)]
pub struct Feed {
	/// Rises when there may be something new.
	signals: AtomicU64,
	tail: tokio::sync::Mutex<Tail>,
}

#[derive(Default)]
struct Tail {
	/// Without a gap. The last one is at `end`.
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

	pub fn tell(&self, name: &str) {
		if let Some(followed) = self.0.lock().expect("no holder panics").get(name) {
			followed.ring(name);
		}
	}

	/// In case a signal was lost. Also forgets what nobody follows any more.
	pub fn tell_all(&self) {
		self.0.lock().expect("no holder panics").retain(|name, followed| {
			followed.streams.retain(|bell| bell.strong_count() > 0);
			followed.ring(name);
			!followed.streams.is_empty()
		});
	}
}

impl Followed {
	fn ring(&self, name: &str) {
		self.feed.signals.fetch_add(1, Ordering::SeqCst);
		self.streams.iter().filter_map(Weak::upgrade).for_each(|bell| bell.add(name));
	}
}

impl Feed {
	/// The next events after this position, at most [`AT_ONCE`]. If there are fewer, there were no more.
	pub async fn after(&self, app: &Shared, workspace: &str, position: u64) -> Result<Vec<Arc<EventDoc>>, Fault> {
		let mut tail = self.tail.lock().await;
		if position > tail.end {
			*tail = Tail { end: position, ..Default::default() };
		}
		let first = tail.events.front().map_or(tail.end + 1, |doc| doc.event.sequence.get());
		if first > position + 1 {
			drop(tail);
			return read(app, workspace, position).await;
		}
		let signal = self.signals.load(Ordering::SeqCst);
		if tail.complete_at != Some(signal) && tail.end - position < AT_ONCE as u64 {
			let found = read(app, workspace, tail.end).await?;
			tail.end = found.last().map_or(tail.end, |doc| doc.event.sequence.get());
			tail.complete_at = (found.len() < AT_ONCE).then_some(signal);
			tail.events.extend(found);
			let surplus = tail.events.len().saturating_sub(KEPT);
			tail.events.drain(..surplus);
		}
		let next = tail.events.iter().skip_while(|doc| doc.event.sequence.get() <= position);
		Ok(next.take(AT_ONCE).cloned().collect())
	}
}

async fn read(app: &Shared, workspace: &str, position: u64) -> Result<Vec<Arc<EventDoc>>, Fault> {
	crate::background::in_time(async {
		let mut tx = app.store.begin().await?;
		let after = Some(format!("{workspace}/{position:019}"));
		let found: Vec<EventDoc> =
			tx.find(Query::default().is("workspace", workspace).after(after).limit(AT_ONCE)).await?;
		// It waits until most of the database has them. A new primary could otherwise lose one and give its
		// number to another event.
		tx.commit().await?;
		// The database has every event of a workspace, so the first one can only be missing if it was deleted.
		if found.first().is_some_and(|doc| doc.event.sequence.get() != position + 1) {
			return Err(events_gone());
		}
		Ok(found.into_iter().map(Arc::new).collect())
	})
	.await
}
