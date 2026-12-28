//! A store that forgets everything on exit. It serves the local mock and fast tests.

use std::{
	collections::BTreeMap,
	sync::{
		Arc,
		atomic::{AtomicI64, Ordering},
	},
};

use tokio::sync::{Mutex, OwnedMutexGuard};

use super::{Query, Row, Tables};

#[derive(Clone, Default)]
pub struct Memory {
	stored: Arc<Mutex<Stored>>,
	clock: Clock,
}

/// A test can move it forward, so that it does not have to wait.
#[derive(Clone, Default)]
struct Clock(Arc<AtomicI64>);

impl Clock {
	fn now(&self) -> jiff::Timestamp {
		jiff::Timestamp::now() + jiff::SignedDuration::from_millis(self.0.load(Ordering::SeqCst))
	}
}

type Stored = BTreeMap<&'static str, BTreeMap<String, Row>>;

/// Holds the only lock on the data, so transactions run one after another.
pub struct MemoryTx(OwnedMutexGuard<Stored>, Clock);

impl Memory {
	pub async fn begin(&self) -> MemoryTx {
		MemoryTx(self.stored.clone().lock_owned().await, self.clock.clone())
	}

	pub fn now(&self) -> jiff::Timestamp {
		self.clock.now()
	}
}

impl MemoryTx {
	pub fn now(&self) -> jiff::Timestamp {
		self.1.now()
	}

	/// Nobody else begins before this transaction ends.
	pub fn forward(&self, by_ms: i64) {
		self.1.0.fetch_add(by_ms, Ordering::SeqCst);
	}

	pub fn get(&self, name: &str, key: &str) -> Option<String> {
		Some(self.0.get(name)?.get(key)?.body.clone())
	}

	pub fn find(&self, name: &str, query: &Query) -> Vec<(String, String)> {
		let rows = self.0.get(name).into_iter().flatten().filter(|(key, row)| query.fits(key, row));
		let copy = |(key, row): (&String, &Row)| (key.clone(), row.body.clone());
		let limit = query.limit.unwrap_or(usize::MAX);
		if query.newest { rows.rev().take(limit).map(copy).collect() } else { rows.take(limit).map(copy).collect() }
	}

	pub fn first_by(&self, name: &str, field: &'static str, query: &Query) -> Vec<(String, i64)> {
		let rows = self.0.get(name).into_iter().flatten().filter(|(key, row)| query.fits(key, row));
		let mut found: Vec<_> = rows.filter_map(|(key, row)| Some((key.clone(), row.number(field)?))).collect();
		found.sort_by_key(|(_, number)| *number);
		found.truncate(query.limit.unwrap_or(usize::MAX));
		found
	}

	pub(super) fn commit(mut self, written: Tables) {
		for (name, rows) in written {
			let table = self.0.entry(name).or_default();
			for (key, row) in rows {
				match row {
					Some(row) => table.insert(key, row),
					None => table.remove(&key),
				};
			}
		}
	}
}
