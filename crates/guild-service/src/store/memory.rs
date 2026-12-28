//! A store that forgets everything on exit. It serves the local mock and fast tests.

use std::{collections::BTreeMap, sync::Arc};

use tokio::sync::{Mutex, OwnedMutexGuard};

use super::{Query, Row, Tables};

#[derive(Clone, Default)]
pub struct Memory(Arc<Mutex<Stored>>);

type Stored = BTreeMap<&'static str, BTreeMap<String, Row>>;

/// Holds the only lock on the data, so transactions run one after another.
pub struct MemoryTx(OwnedMutexGuard<Stored>);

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
		let limit = query.limit.unwrap_or(usize::MAX);
		let mut bytes = 0;
		let mut copy = |(key, row): (&String, &Row)| {
			let room = query.bytes.is_none_or(|most| bytes < most);
			bytes += row.body.len();
			room.then(|| (key.clone(), row.body.clone()))
		};
		if query.newest {
			rows.rev().take(limit).map_while(&mut copy).collect()
		} else {
			rows.take(limit).map_while(&mut copy).collect()
		}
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
