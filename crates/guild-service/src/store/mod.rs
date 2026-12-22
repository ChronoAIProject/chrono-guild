//! Transactions over typed documents. A document is stored as JSON beside the few fields that queries
//! use, so the database never has to understand a product's own data.

mod memory;

use serde::{Serialize, de::DeserializeOwned};

use crate::fault::Fault;

pub trait Doc: Serialize + DeserializeOwned {
	const NAME: &'static str;

	fn key(&self) -> String;

	/// The fields that queries use. A repeated name holds several values and matches any of them.
	fn index(&self) -> Vec<(&'static str, Scalar)>;
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scalar {
	Int(i64),
	Text(String),
}

impl From<i64> for Scalar {
	fn from(value: i64) -> Self {
		Self::Int(value)
	}
}

impl From<&str> for Scalar {
	fn from(value: &str) -> Self {
		Self::Text(value.to_owned())
	}
}

impl From<String> for Scalar {
	fn from(value: String) -> Self {
		Self::Text(value)
	}
}

#[derive(Clone, Debug)]
pub enum Term {
	Is(&'static str, Scalar),
	AtMost(&'static str, i64),
}

/// Results come in key order.
#[derive(Clone, Debug, Default)]
pub struct Query {
	pub terms: Vec<Term>,
	pub after_key: Option<String>,
	pub limit: Option<usize>,
}

impl Query {
	pub fn is(mut self, field: &'static str, value: impl Into<Scalar>) -> Self {
		self.terms.push(Term::Is(field, value.into()));
		self
	}

	pub fn at_most(mut self, field: &'static str, value: i64) -> Self {
		self.terms.push(Term::AtMost(field, value));
		self
	}

	pub fn after(mut self, key: Option<String>) -> Self {
		self.after_key = key;
		self
	}

	pub fn limit(mut self, limit: usize) -> Self {
		self.limit = Some(limit);
		self
	}
}

#[derive(Clone)]
pub enum Store {
	Memory(memory::Memory),
}

pub enum Tx {
	Memory(memory::MemoryTx),
}

impl Store {
	pub fn memory() -> Self {
		Self::Memory(memory::Memory::default())
	}

	pub async fn begin(&self) -> Result<Tx, Fault> {
		match self {
			Self::Memory(store) => Ok(Tx::Memory(store.begin().await)),
		}
	}
}

impl Tx {
	pub async fn get<D: Doc>(&mut self, key: &str) -> Result<Option<D>, Fault> {
		let body = match self {
			Self::Memory(tx) => tx.get(D::NAME, key),
		};
		body.map(|text| decode(&text)).transpose()
	}

	pub async fn find<D: Doc>(&mut self, query: Query) -> Result<Vec<D>, Fault> {
		let bodies = match self {
			Self::Memory(tx) => tx.find(D::NAME, &query),
		};
		bodies.iter().map(|text| decode(text)).collect()
	}

	pub async fn put<D: Doc>(&mut self, doc: &D) -> Result<(), Fault> {
		let body = serde_json::to_string(doc).map_err(Fault::internal)?;
		match self {
			Self::Memory(tx) => tx.put(D::NAME, doc.key(), doc.index(), body),
		}
		Ok(())
	}

	/// Nothing is visible to anyone else before this returns. Dropping a transaction discards it.
	pub async fn commit(self) -> Result<(), Fault> {
		match self {
			Self::Memory(tx) => tx.commit(),
		}
		Ok(())
	}
}

fn decode<D: Doc>(text: &str) -> Result<D, Fault> {
	serde_json::from_str(text).map_err(Fault::internal)
}
