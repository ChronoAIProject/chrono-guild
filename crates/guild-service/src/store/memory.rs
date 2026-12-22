//! A store that forgets everything on exit. It serves the local mock and fast tests.

use std::sync::Arc;

use tokio::sync::{Mutex, OwnedMutexGuard};

use super::{Query, Row, Tables};

#[derive(Clone, Default)]
pub struct Memory(Arc<Mutex<Tables>>);

/// Holds the only lock on the data, so transactions run one after another.
pub struct MemoryTx(OwnedMutexGuard<Tables>);

impl Memory {
	pub async fn begin(&self) -> MemoryTx {
		MemoryTx(self.0.clone().lock_owned().await)
	}
}

impl MemoryTx {
	pub fn get(&self, name: &str, key: &str) -> Option<String> {
		Some(self.0.get(name)?.get(key)?.body.clone())
	}

	pub fn find(&self, name: &str, query: &Query) -> Vec<(String, String)> {
		let rows = self.0.get(name).into_iter().flatten().filter(|(key, row)| query.fits(key, row));
		let copy = |(key, row): (&String, &Row)| (key.clone(), row.body.clone());
		let limit = query.limit.unwrap_or(usize::MAX);
		if query.newest { rows.rev().take(limit).map(copy).collect() } else { rows.take(limit).map(copy).collect() }
	}

	pub(super) fn commit(mut self, written: Tables) {
		for (name, rows) in written {
			self.0.entry(name).or_default().extend(rows);
		}
	}
}
