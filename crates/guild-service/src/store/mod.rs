//! Transactions over typed documents. A document is stored as JSON beside the few fields that queries
//! use, so the database never has to understand a product's own data.

mod memory;
mod mongo;

use std::{
	collections::{BTreeMap, BTreeSet},
	ops::{Deref, DerefMut},
	sync::Arc,
};

use guild_contract::operation::EventOrder;
use serde::{Serialize, de::DeserializeOwned};

use crate::{fault::Fault, ring::Ring};

pub trait Doc: Serialize + DeserializeOwned + Send + Sync {
	const NAME: &'static str;
	/// Rules about one document of this kind depend on others in the same workspace. A transaction that
	/// writes one must also write the workspace document, or two could each miss what the other did.
	const TOGETHER: bool;
	/// It holds no text of people or agents, or only sealed text. Its body stays readable in the database.
	const PLAIN: bool;

	fn key(&self) -> String;

	/// The fields that queries use. A repeated name holds several values and matches any of them.
	fn index(&self) -> Vec<(&'static str, Scalar)>;
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scalar {
	Int(i64),
	Text(String),
	/// Milliseconds since 1970. The database deletes what is past its `expires`.
	Time(i64),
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

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Term {
	Is(&'static str, Scalar),
	AtMost(&'static str, i64),
	OneOf(&'static str, Vec<Scalar>),
	/// At least one of these fields has its value.
	Either(Vec<(&'static str, Scalar)>),
	/// Has no such field, or a number below this one.
	Before(&'static str, i64),
	/// Has no such field.
	Without(&'static str),
}

/// Results come in key order.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Query {
	pub terms: Vec<Term>,
	pub after_key: Option<String>,
	/// Only these keys.
	pub keys: Option<BTreeSet<String>>,
	/// Only keys that start with this.
	pub prefix: Option<String>,
	pub limit: Option<usize>,
	/// Stops after the document with which they have so many bytes together. So it finds at least one.
	pub bytes: Option<usize>,
	/// Goes from the last key down. The limit keeps the last keys, and `after_key` is the one above them.
	pub newest: bool,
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

	pub fn one_of(mut self, field: &'static str, values: impl IntoIterator<Item = impl Into<Scalar>>) -> Self {
		self.terms.push(Term::OneOf(field, values.into_iter().map(Into::into).collect()));
		self
	}

	pub fn either(mut self, fields: impl IntoIterator<Item = (&'static str, impl Into<Scalar>)>) -> Self {
		self.terms.push(Term::Either(fields.into_iter().map(|(field, value)| (field, value.into())).collect()));
		self
	}

	pub fn before(mut self, field: &'static str, value: i64) -> Self {
		self.terms.push(Term::Before(field, value));
		self
	}

	pub fn without(mut self, field: &'static str) -> Self {
		self.terms.push(Term::Without(field));
		self
	}

	pub fn starting(mut self, prefix: impl Into<String>) -> Self {
		self.prefix = Some(prefix.into());
		self
	}

	pub fn among(mut self, keys: BTreeSet<String>) -> Self {
		self.keys = Some(keys);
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

	pub fn newest_first(self) -> Self {
		self.in_order(Some(EventOrder::Newest))
	}

	pub fn in_order(mut self, wanted: Option<EventOrder>) -> Self {
		self.newest = wanted == Some(EventOrder::Newest);
		self
	}

	/// The last ones by key, still in key order.
	pub fn newest(mut self, limit: usize) -> Self {
		self.newest = true;
		self.limit(limit)
	}
}

#[derive(Clone)]
pub enum Store {
	Memory(memory::Memory),
	Mongo(mongo::Mongo),
}

/// Writes stay here until the commit, which sends them all at once. So the database locks a document
/// for one round trip only, and a replica that dies halfway almost never leaves one locked.
pub struct Tx {
	backend: Backend,
	written: Tables,
	/// What was read before. A transaction sees one snapshot, so reading it again would find the same.
	read: BTreeMap<&'static str, BTreeMap<String, Option<String>>>,
	/// What was searched before, without its limit. The documents are in `read`.
	searched: BTreeMap<(&'static str, Query), Searched>,
	/// It wrote a document whose kind is [`Doc::TOGETHER`].
	pub wrote_together: bool,
}

/// What [`Tx::find_part`] found.
pub struct Part<D> {
	pub docs: Vec<D>,
	pub bytes: usize,
	/// There can be more.
	pub more: bool,
}

struct Searched {
	keys: Vec<String>,
	/// Nothing else that is stored fits.
	all: bool,
}

enum Backend {
	Memory(memory::MemoryTx),
	Mongo(Box<mongo::MongoTx>),
}

struct Row {
	plain: bool,
	index: Vec<(&'static str, Scalar)>,
	body: String,
}

/// Reads alone, without a transaction, so none has to be ended. It sees only what most of the database has.
/// Whoever acts on it checks it again in the transaction that acts.
pub struct Look(Tx);

impl Deref for Look {
	type Target = Tx;

	fn deref(&self) -> &Tx {
		&self.0
	}
}

/// It cannot commit, because that takes the [`Tx`] itself.
impl DerefMut for Look {
	fn deref_mut(&mut self) -> &mut Tx {
		&mut self.0
	}
}

/// The kind and the key of a document.
pub type Key = (&'static str, String);

/// None deletes the document.
type Table = BTreeMap<String, Option<Row>>;
type Tables = BTreeMap<&'static str, Table>;

impl Row {
	fn matches(&self, term: &Term) -> bool {
		let values = |field: &'static str| self.index.iter().filter(move |(name, _)| *name == field).map(|(_, v)| v);
		match term {
			Term::Is(field, wanted) => values(field).any(|v| v == wanted),
			Term::AtMost(field, most) => values(field).any(|v| matches!(v, Scalar::Int(i) if i <= most)),
			Term::OneOf(field, wanted) => values(field).any(|v| wanted.contains(v)),
			Term::Either(fields) => fields.iter().any(|(field, wanted)| values(field).any(|v| v == wanted)),
			Term::Without(field) => values(field).next().is_none(),
			Term::Before(field, first) => !values(field).any(|v| matches!(v, Scalar::Int(i) if i >= first)),
		}
	}

	fn number(&self, field: &'static str) -> Option<i64> {
		let numbers = self.index.iter().filter_map(|(name, value)| match value {
			Scalar::Int(number) if *name == field => Some(*number),
			_ => None,
		});
		numbers.min()
	}
}

impl Query {
	fn fits(&self, key: &str, row: &Row) -> bool {
		self.after_key.as_deref().is_none_or(|after| if self.newest { key < after } else { key > after })
			&& self.keys.as_ref().is_none_or(|keys| keys.contains(key))
			&& self.prefix.as_deref().is_none_or(|prefix| key.starts_with(prefix))
			&& self.terms.iter().all(|term| row.matches(term))
	}
}

impl Store {
	pub fn memory() -> Self {
		Self::Memory(memory::Memory::default())
	}

	/// It seals and opens with the keys in the ring. A store in memory does neither.
	pub async fn mongodb(url: &str, database: Option<&str>, ring: Arc<Ring>) -> Result<Self, String> {
		Ok(Self::Mongo(mongo::Mongo::connect(url, database, ring).await?))
	}

	/// After this time, no transaction that began before can commit any more. A commit can reach MongoDB long
	/// after its replica gave up. MongoDB ends transactions after 60 seconds unless it is told otherwise, and
	/// looks for them only every 30. The rest is for clocks that differ.
	pub fn longest_transaction_ms(&self) -> i64 {
		match self {
			Self::Mongo(_) => 120_000,
			Self::Memory(_) => 15_000,
		}
	}

	/// How many transactions can talk to the database at the same moment. In memory they wait for each other.
	pub fn connections(&self) -> usize {
		match self {
			Self::Mongo(store) => store.connections,
			Self::Memory(_) => 1000,
		}
	}

	/// Waits until every transaction has ended, also those that were given up. MongoDB keeps what an open one
	/// wrote locked for up to a minute and a half, and nobody else can write it then. Nothing works after this.
	pub async fn close(&self) {
		if let Self::Mongo(store) = self {
			store.close().await;
		}
	}

	pub async fn begin(&self) -> Result<Tx, Fault> {
		Ok(Tx::on(match self {
			Self::Memory(store) => Backend::Memory(store.begin().await),
			Self::Mongo(store) => Backend::Mongo(Box::new(store.begin().await?)),
		}))
	}

	pub async fn look(&self) -> Result<Look, Fault> {
		Ok(Look(Tx::on(match self {
			Self::Memory(store) => Backend::Memory(store.begin().await),
			Self::Mongo(store) => Backend::Mongo(Box::new(store.look().await?)),
		})))
	}

	/// Takes stored documents before anything else. Everyone who writes one then has to wait, so a
	/// transaction that lost once can go first.
	pub async fn begin_holding(&self, held: &[Key]) -> Result<Tx, Fault> {
		Ok(Tx::on(match self {
			Self::Memory(store) => Backend::Memory(store.begin().await),
			Self::Mongo(store) => Backend::Mongo(Box::new(store.begin_holding(held).await?)),
		}))
	}
}

impl Tx {
	fn on(backend: Backend) -> Self {
		let (read, searched) = (BTreeMap::new(), BTreeMap::new());
		Self { backend, written: Tables::new(), read, searched, wrote_together: false }
	}

	pub async fn get<D: Doc>(&mut self, key: &str) -> Result<Option<D>, Fault> {
		if let Some(row) = self.written.get(D::NAME).and_then(|table| table.get(key)) {
			return row.as_ref().map(|row| decode(&row.body)).transpose();
		}
		let read = self.read.entry(D::NAME).or_default();
		if !read.contains_key(key) {
			let body = match &mut self.backend {
				Backend::Memory(tx) => tx.get(D::NAME, key),
				Backend::Mongo(tx) => tx.get(D::NAME, key).await?,
			};
			read.insert(key.to_owned(), body);
		}
		read[key].as_deref().map(decode).transpose()
	}

	/// Reads all of these at once. After that, `get` knows each of them, also one that is not there.
	pub async fn load<D: Doc>(&mut self, keys: impl IntoIterator<Item = String>) -> Result<(), Fault> {
		let (read, written) = (self.read.entry(D::NAME).or_default(), self.written.get(D::NAME));
		let known = |key: &String| read.contains_key(key) || written.is_some_and(|table| table.contains_key(key));
		let keys: BTreeSet<String> = keys.into_iter().filter(|key| !known(key)).collect();
		if keys.is_empty() {
			return Ok(());
		}
		let query = Query::default().among(keys);
		let stored = match &mut self.backend {
			Backend::Memory(tx) => tx.find(D::NAME, &query),
			Backend::Mongo(tx) => tx.find(D::NAME, &query).await?,
		};
		read.extend(query.keys.into_iter().flatten().map(|key| (key, None)));
		read.extend(stored.into_iter().map(|(key, body)| (key, Some(body))));
		Ok(())
	}

	/// What `pick` takes from each of these documents. They can be large, so it holds few of them at a time and keeps none.
	pub async fn glance<D: Doc, T>(
		&mut self,
		keys: impl IntoIterator<Item = String>,
		bytes: usize,
		mut pick: impl FnMut(D) -> T,
	) -> Result<Vec<T>, Fault> {
		let (read, written) = (self.read.get(D::NAME), self.written.get(D::NAME));
		let is_here = |key: &String| {
			read.is_some_and(|table| table.contains_key(key)) || written.is_some_and(|table| table.contains_key(key))
		};
		let (here, mut rest): (BTreeSet<_>, BTreeSet<_>) = keys.into_iter().partition(is_here);
		let mut picked = vec![];
		for key in here {
			picked.extend(self.get(&key).await?.map(&mut pick));
		}
		while !rest.is_empty() {
			let query = Query { bytes: Some(bytes), ..Query::default().among(rest.clone()) };
			let stored = match &mut self.backend {
				Backend::Memory(tx) => tx.find(D::NAME, &query),
				Backend::Mongo(tx) => tx.find(D::NAME, &query).await?,
			};
			let ended_early = stored.iter().map(|(_, body)| body.len()).sum::<usize>() >= bytes;
			let next = stored.last().filter(|_| ended_early).map(|(key, _)| format!("{key}\0"));
			rest = next.map(|next| rest.split_off(&next)).unwrap_or_default();
			for (_, body) in stored {
				picked.push(pick(decode(&body)?));
			}
		}
		Ok(picked)
	}

	/// What is stored, not what this transaction wrote, and the time by the database's clock.
	pub async fn get_dated<D: Doc>(&mut self, key: &str) -> Result<Option<(D, i64)>, Fault> {
		let found = match &mut self.backend {
			Backend::Memory(tx) => tx.get(D::NAME, key).map(|body| (body, jiff::Timestamp::now().as_millisecond())),
			Backend::Mongo(tx) => tx.get_dated(D::NAME, key).await?,
		};
		found.map(|(body, now)| Ok((decode(&body)?, now))).transpose()
	}

	/// The same search again asks the database only if it needs more than the first one brought.
	pub async fn find<D: Doc>(&mut self, mut query: Query) -> Result<Vec<D>, Fault> {
		let empty = Table::new();
		let written = self.written.get(D::NAME).unwrap_or(&empty);
		// A stored document may no longer fit after a write here, so ask for as many more.
		let (limit, most) = (query.limit, query.limit.take().map(|limit| limit + written.len()));
		let read = self.read.entry(D::NAME).or_default();
		let search = (D::NAME, query);
		let enough = |found: &Searched| found.all || most.is_some_and(|most| found.keys.len() >= most);
		if !self.searched.get(&search).is_some_and(enough) {
			let query = Query { limit: most, ..search.1.clone() };
			let stored = match &mut self.backend {
				Backend::Memory(tx) => tx.find(D::NAME, &query),
				Backend::Mongo(tx) => tx.find(D::NAME, &query).await?,
			};
			let bytes: usize = stored.iter().map(|(_, body)| body.len()).sum();
			let all = most.is_none_or(|most| stored.len() < most) && query.bytes.is_none_or(|most| bytes < most);
			let keys = stored.iter().map(|(key, _)| key.clone()).collect();
			self.searched.insert(search.clone(), Searched { keys, all });
			read.extend(stored.into_iter().map(|(key, body)| (key, Some(body))));
		}
		let (query, limit) = (&search.1, limit.unwrap_or(usize::MAX));
		let body = |key: &'_ String| read.get(key)?.as_deref();
		let stored = self.searched[&search].keys.iter();
		let mut found: BTreeMap<&str, &str> = stored.filter_map(|key| Some((&**key, body(key)?))).collect();
		for (key, row) in written {
			match row.as_ref().filter(|row| query.fits(key, row)) {
				Some(row) => found.insert(key, &row.body),
				None => found.remove(&**key),
			};
		}
		let skipped = if query.newest { found.len().saturating_sub(limit) } else { 0 };
		found.into_values().skip(skipped).take(limit).map(decode).collect()
	}

	/// The same, and it stops when there is enough. Only for a transaction that wrote none of this kind.
	pub async fn find_part<D: Doc>(&mut self, query: Query, bytes: usize) -> Result<Part<D>, Fault> {
		let query = Query { bytes: Some(bytes), ..query };
		let docs = self.find(query.clone()).await?;
		let found = &self.searched[&(D::NAME, Query { limit: None, ..query })];
		let size = |key| self.read[D::NAME].get(key).and_then(Option::as_ref).map_or(0, String::len);
		Ok(Part { docs, bytes: found.keys.iter().map(size).sum(), more: !found.all })
	}

	/// Lets go of what was read of this kind, so that it takes no memory any more. Another read finds the same.
	pub fn forget<D: Doc>(&mut self) {
		self.read.remove(D::NAME);
		self.searched.retain(|(kind, _), _| *kind != D::NAME);
	}

	/// The keys alone, of stored documents. It opens none, so it also finds one that cannot be opened.
	pub async fn keys(&mut self, kind: &str, query: &Query) -> Result<Vec<String>, Fault> {
		match &mut self.backend {
			Backend::Memory(tx) => Ok(tx.find(kind, query).into_iter().map(|(key, _)| key).collect()),
			Backend::Mongo(tx) => tx.keys(kind, query).await,
		}
	}

	/// The stored documents with the smallest numbers in this field, as many as the query allows. Returns their
	/// keys and those numbers in order.
	pub async fn first_by(
		&mut self,
		kind: &str,
		field: &'static str,
		query: &Query,
	) -> Result<Vec<(String, i64)>, Fault> {
		match &mut self.backend {
			Backend::Memory(tx) => Ok(tx.first_by(kind, field, query)),
			Backend::Mongo(tx) => tx.first_by(kind, field, query).await,
		}
	}

	/// The numbers in this field of what this transaction wrote, each with its key.
	pub fn written(&self, kind: &str, field: &'static str) -> impl Iterator<Item = (&str, i64)> {
		let rows = self.written.get(kind).into_iter().flatten();
		rows.filter_map(move |(key, row)| Some((&**key, row.as_ref()?.number(field)?)))
	}

	/// How many are stored, without what this transaction wrote.
	pub async fn count<D: Doc>(&mut self, query: Query) -> Result<u64, Fault> {
		match &mut self.backend {
			Backend::Memory(tx) => Ok(tx.find(D::NAME, &query).len() as u64),
			Backend::Mongo(tx) => tx.count(D::NAME, &query).await,
		}
	}

	pub async fn put<D: Doc>(&mut self, doc: &D) -> Result<(), Fault> {
		let body = serde_json::to_string(doc).map_err(Fault::internal)?;
		self.wrote_together |= D::TOGETHER;
		let row = Row { plain: D::PLAIN, index: doc.index(), body };
		self.written.entry(D::NAME).or_default().insert(doc.key(), Some(row));
		Ok(())
	}

	pub fn delete<D: Doc>(&mut self, key: &str) {
		self.wrote_together |= D::TOGETHER;
		self.written.entry(D::NAME).or_default().insert(key.to_owned(), None);
	}

	/// Deletes a document of any kind. This is for a workspace that is gone already.
	pub fn remove(&mut self, kind: &'static str, key: String) {
		self.written.entry(kind).or_default().insert(key, None);
	}

	/// The JSON of any document, for a person who has to look at one.
	pub async fn text(&mut self, kind: &str, key: &str) -> Result<Option<String>, Fault> {
		match &mut self.backend {
			Backend::Memory(tx) => Ok(tx.get(kind, key)),
			Backend::Mongo(tx) => tx.get(kind, key).await,
		}
	}

	/// Looks at the next `limit` documents and names those that none of these data keys sealed. Also
	/// returns the last one it looked at, if there can be more.
	pub async fn sealed_otherwise(
		&mut self,
		kind: &str,
		keys: &[String],
		after: Option<&str>,
		limit: usize,
	) -> Result<(Vec<String>, Option<String>), Fault> {
		match &mut self.backend {
			Backend::Memory(_) => Ok((vec![], None)),
			Backend::Mongo(tx) => tx.sealed_otherwise(kind, keys, after, limit).await,
		}
	}

	pub fn wrote(&self) -> bool {
		!self.written.is_empty()
	}

	/// Nothing is visible to anyone else before this returns. Dropping a transaction discards it.
	pub async fn commit(self) -> Result<(), Fault> {
		match self.backend {
			Backend::Memory(tx) => tx.commit(self.written),
			Backend::Mongo(tx) => tx.commit(self.written).await?,
		}
		Ok(())
	}
}

fn decode<D: Doc>(text: &str) -> Result<D, Fault> {
	serde_json::from_str(text).map_err(Fault::internal)
}

#[cfg(test)]
mod tests {
	use serde::Deserialize;

	use super::*;

	#[derive(Serialize, Deserialize, PartialEq, Debug)]
	struct Note(String, i64);

	impl Doc for Note {
		const NAME: &'static str = "notes";
		const TOGETHER: bool = false;
		const PLAIN: bool = false;

		fn key(&self) -> String {
			self.0.clone()
		}

		fn index(&self) -> Vec<(&'static str, Scalar)> {
			vec![("rank", self.1.into())]
		}
	}

	fn note(key: &str, rank: i64) -> Note {
		Note(key.into(), rank)
	}

	#[tokio::test]
	async fn a_transaction_sees_its_own_writes_in_order_and_within_the_limit() {
		let store = Store::memory();
		let mut tx = store.begin().await.unwrap();
		for (key, rank) in [("a", 1), ("c", 1), ("d", 1), ("e", 2)] {
			tx.put(&note(key, rank)).await.unwrap();
		}
		tx.commit().await.unwrap();
		let mut tx = store.begin().await.unwrap();
		tx.put(&note("a", 2)).await.unwrap();
		tx.put(&note("b", 1)).await.unwrap();
		let first = Query::default().is("rank", 1).limit(2);
		assert_eq!(tx.find::<Note>(first.clone()).await.unwrap(), [note("b", 1), note("c", 1)]);
		assert_eq!(tx.find::<Note>(first.after(Some("c".into()))).await.unwrap(), [note("d", 1)]);
		assert_eq!(tx.get::<Note>("a").await.unwrap(), Some(note("a", 2)));
		let last = Query::default().is("rank", 1).newest(2);
		assert_eq!(tx.find::<Note>(last.clone()).await.unwrap(), [note("c", 1), note("d", 1)]);
		assert_eq!(tx.find::<Note>(last.after(Some("d".into()))).await.unwrap(), [note("b", 1), note("c", 1)]);
	}

	#[tokio::test]
	async fn the_same_search_again_finds_all_that_its_own_limit_allows() {
		let store = Store::memory();
		let mut tx = store.begin().await.unwrap();
		for key in ["a", "b", "c", "d"] {
			tx.put(&note(key, 1)).await.unwrap();
		}
		tx.commit().await.unwrap();
		let found = |notes: Vec<Note>| notes.into_iter().map(|note| note.0).collect::<Vec<_>>();
		let (first, last) = (Query::default().is("rank", 1), Query::default().is("rank", 1).newest_first());
		let mut tx = store.begin().await.unwrap();
		assert!(tx.find::<Note>(first.clone().limit(0)).await.unwrap().is_empty());
		assert_eq!(found(tx.find(first.clone().limit(2)).await.unwrap()), ["a", "b"]);
		assert_eq!(found(tx.find(first.clone().limit(1)).await.unwrap()), ["a"]);
		assert_eq!(found(tx.find(last.clone().limit(1)).await.unwrap()), ["d"]);
		// One of the two that it knows fits no more, so it needs the next ones.
		tx.put(&note("a", 2)).await.unwrap();
		tx.put(&note("e", 1)).await.unwrap();
		assert_eq!(found(tx.find(first.clone().limit(2)).await.unwrap()), ["b", "c"]);
		assert_eq!(found(tx.find(last.clone().limit(2)).await.unwrap()), ["d", "e"]);
		assert_eq!(found(tx.find(first.clone()).await.unwrap()), ["b", "c", "d", "e"]);
		tx.delete::<Note>("c");
		assert_eq!(found(tx.find(first.clone()).await.unwrap()), ["b", "d", "e"]);
		assert_eq!(found(tx.find(first.limit(2)).await.unwrap()), ["b", "d"]);
		assert_eq!(found(tx.find(last.limit(2)).await.unwrap()), ["d", "e"]);
	}

	#[tokio::test]
	async fn what_is_loaded_is_known_as_it_is_stored_or_was_written_here() {
		let store = Store::memory();
		let mut tx = store.begin().await.unwrap();
		for key in ["a", "b", "c"] {
			tx.put(&note(key, 1)).await.unwrap();
		}
		tx.commit().await.unwrap();
		let mut tx = store.begin().await.unwrap();
		tx.put(&note("a", 2)).await.unwrap();
		tx.delete::<Note>("b");
		tx.load::<Note>(["a", "b", "c", "d"].map(String::from)).await.unwrap();
		assert_eq!(tx.get("a").await.unwrap(), Some(note("a", 2)));
		assert_eq!(tx.get("c").await.unwrap(), Some(note("c", 1)));
		for gone in ["b", "d"] {
			assert_eq!(tx.get::<Note>(gone).await.unwrap(), None);
		}
	}

	#[tokio::test]
	async fn a_deleted_document_is_gone_for_its_transaction_and_then_for_all() {
		let store = Store::memory();
		let mut tx = store.begin().await.unwrap();
		for key in ["a/1", "a/2", "a/3", "b/1"] {
			tx.put(&note(key, 1)).await.unwrap();
		}
		tx.commit().await.unwrap();
		let mut tx = store.begin().await.unwrap();
		tx.delete::<Note>("a/1");
		let first = Query::default().starting("a/").limit(1);
		assert_eq!(tx.find::<Note>(first.clone()).await.unwrap(), [note("a/2", 1)]);
		assert_eq!(tx.get::<Note>("a/1").await.unwrap(), None);
		assert!(tx.wrote());
		tx.commit().await.unwrap();
		let mut tx = store.begin().await.unwrap();
		assert_eq!(tx.find::<Note>(first).await.unwrap(), [note("a/2", 1)]);
		assert_eq!(tx.find::<Note>(Query::default().starting("a/")).await.unwrap().len(), 2);
	}
}
