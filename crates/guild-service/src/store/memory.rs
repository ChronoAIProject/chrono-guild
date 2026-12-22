//! A store that forgets everything on exit. It serves the local mock and fast tests.

use std::{collections::BTreeMap, sync::Arc};

use tokio::sync::{Mutex, OwnedMutexGuard};

use super::{Query, Scalar, Term};

#[derive(Clone)]
struct Row {
	index: Vec<(&'static str, Scalar)>,
	body: String,
}

type Table = BTreeMap<String, Row>;

#[derive(Clone, Default)]
pub struct Memory(Arc<Mutex<BTreeMap<&'static str, Table>>>);

/// Holds the only lock on the data, so transactions run one after another.
pub struct MemoryTx {
	data: OwnedMutexGuard<BTreeMap<&'static str, Table>>,
	written: BTreeMap<&'static str, Table>,
}

impl Memory {
	pub async fn begin(&self) -> MemoryTx {
		MemoryTx { data: self.0.clone().lock_owned().await, written: BTreeMap::new() }
	}
}

impl MemoryTx {
	pub fn get(&self, name: &'static str, key: &str) -> Option<String> {
		let row = |tables: &BTreeMap<&'static str, Table>| tables.get(name)?.get(key).map(|r| r.body.clone());
		row(&self.written).or_else(|| row(&self.data))
	}

	pub fn find(&self, name: &'static str, query: &Query) -> Vec<String> {
		let mut found: BTreeMap<&String, &Row> = BTreeMap::new();
		for tables in [&*self.data, &self.written] {
			found.extend(tables.get(name).into_iter().flatten());
		}
		found
			.into_iter()
			.filter(|(key, _)| query.after_key.as_ref().is_none_or(|after| *key > after))
			.filter(|(_, row)| query.terms.iter().all(|term| matches(term, row)))
			.take(query.limit.unwrap_or(usize::MAX))
			.map(|(_, row)| row.body.clone())
			.collect()
	}

	pub fn put(&mut self, name: &'static str, key: String, index: Vec<(&'static str, Scalar)>, body: String) {
		self.written.entry(name).or_default().insert(key, Row { index, body });
	}

	pub fn commit(mut self) {
		for (name, rows) in std::mem::take(&mut self.written) {
			self.data.entry(name).or_default().extend(rows);
		}
	}
}

fn matches(term: &Term, row: &Row) -> bool {
	let values = |field: &'static str| row.index.iter().filter(move |(name, _)| *name == field).map(|(_, v)| v);
	match term {
		Term::Is(field, wanted) => values(field).any(|v| v == wanted),
		Term::AtMost(field, most) => values(field).any(|v| matches!(v, Scalar::Int(i) if i <= most)),
	}
}
