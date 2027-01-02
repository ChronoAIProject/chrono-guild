//! A store that forgets everything on exit. It serves the local mock and fast tests.

use std::{collections::BTreeMap, sync::Arc};

use tokio::sync::{Mutex, OwnedMutexGuard};

use super::{Change, DeserializeOwned, Fault, Found, Query, Row, Tables, number, texts};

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

	pub(super) fn find(&self, name: &str, query: &Query) -> Found {
		let rows = self.0.get(name).into_iter().flatten().filter(|(key, row)| query.fits(key, row));
		let limit = query.limit.unwrap_or(usize::MAX);
		let mut bytes = 0;
		let mut copy = |(key, row): (&String, &Row)| {
			let room = query.bytes.is_none_or(|most| bytes < most);
			bytes += row.body.len();
			room.then(|| (key.clone(), row.body.clone()))
		};
		let rows: Vec<_> = if query.newest {
			rows.rev().take(limit).map_while(&mut copy).collect()
		} else {
			rows.take(limit).map_while(&mut copy).collect()
		};
		let is_enough = query.bytes.is_some_and(|most| bytes >= most);
		let end = rows.last().filter(|_| is_enough).map(|(key, _)| key.clone());
		Found { rows, end }
	}

	pub fn fields(&self, name: &str, field: &'static str, query: &Query) -> Vec<(String, Vec<String>)> {
		let rows = self.0.get(name).into_iter().flatten().filter(|(key, row)| query.fits(key, row));
		let found = rows.map(|(key, row)| (key.clone(), texts(&row.index, field)));
		found.take(query.limit.unwrap_or(usize::MAX)).collect()
	}

	pub fn project<T: DeserializeOwned>(
		&self,
		name: &str,
		query: &Query,
		fields: &[&str],
	) -> Result<Vec<(String, T)>, Fault> {
		let rows = self.0.get(name).into_iter().flatten().filter(|(key, row)| query.fits(key, row));
		let limit = query.limit.unwrap_or(usize::MAX);
		let project = |(key, row): (&String, &Row)| row.project(fields).map(|value| (key.clone(), value));
		if query.newest {
			let mut found = rows.rev().take(limit).map(project).collect::<Result<Vec<_>, _>>()?;
			found.reverse();
			Ok(found)
		} else {
			rows.take(limit).map(project).collect()
		}
	}

	pub(super) fn waiting(&self, name: &str, skip: Option<&str>) -> Result<Vec<super::Waiting>, Fault> {
		let mut groups = BTreeMap::new();
		for (key, row) in self.0.get(name).into_iter().flatten() {
			if Some(key.as_str()) == skip {
				continue;
			}
			let Some(workspace) = texts(&row.index, "waiting").pop() else { continue };
			let saved_ms = number(&row.index, "saved_ms").unwrap_or_default();
			let group = groups.entry(workspace.clone()).or_insert(super::Waiting {
				workspace: workspace.try_into().map_err(Fault::internal)?,
				version: key.clone(),
				saved_ms,
				count: 0,
			});
			group.count += 1;
			if saved_ms < group.saved_ms {
				group.version.clone_from(key);
				group.saved_ms = saved_ms;
			}
		}
		Ok(groups.into_values().collect())
	}

	pub fn first_by(&self, name: &str, field: &'static str, query: &Query) -> Vec<(String, i64)> {
		let rows = self.0.get(name).into_iter().flatten().filter(|(key, row)| query.fits(key, row));
		let mut found: Vec<_> = rows.filter_map(|(key, row)| Some((key.clone(), number(&row.index, field)?))).collect();
		found.sort_by_key(|(_, number)| *number);
		found.truncate(query.limit.unwrap_or(usize::MAX));
		found
	}

	pub(super) fn commit(mut self, written: Tables) {
		for (name, changes) in written {
			let table = self.0.entry(name).or_default();
			for (key, change) in changes {
				match change {
					Change::Put(row) => table.insert(key, row),
					Change::Delete => table.remove(&key),
					Change::Sent(_) => None,
				};
			}
		}
	}
}
