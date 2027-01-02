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

use crate::{docs::WorkspaceDoc, fault::Fault, ring::Ring};

/// About so many bytes of what it read stay in the memory of a transaction, and as many of what it has to write. One
/// document can have hundreds of kilobytes, and a replica runs many transactions at once.
const MOST_KEPT: usize = 4 << 20;
/// Of a search that can find any number of documents, so many bytes come at a time.
const PART: usize = 2 << 20;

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
	Between(&'static str, i64, i64),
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
	/// How many documents to ask for at once, without limiting the result.
	pub batch_size: Option<u32>,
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

	pub fn between(mut self, field: &'static str, from: i64, to: i64) -> Self {
		self.terms.push(Term::Between(field, from, to));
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
/// for one round trip only, and a replica that dies halfway almost never leaves one locked. Only what is more than
/// [`MOST_KEPT`] goes earlier.
pub struct Tx {
	backend: Backend,
	written: Tables,
	/// The bytes in `written` that the database does not have yet.
	unsent: usize,
	/// What was read before. A transaction sees one snapshot, so reading it again would find the same.
	read: BTreeMap<&'static str, BTreeMap<String, Option<String>>>,
	/// The bytes in `read`.
	kept: usize,
	/// What was searched before, without its limit. The documents are in `read`.
	searched: BTreeMap<(&'static str, Query), Searched>,
	/// The same for searches that read only keys.
	listed: BTreeMap<(&'static str, Query), Searched>,
	/// It wrote a document whose kind is [`Doc::TOGETHER`].
	pub wrote_together: bool,
}

/// What [`Tx::find_part`] found.
pub struct Part<D> {
	pub docs: Vec<D>,
	pub bytes: usize,
	/// If there can be more, it comes after this key.
	pub next: Option<String>,
}

/// Stored documents with their keys.
struct Found {
	rows: Vec<(String, String)>,
	/// They have enough bytes together, so it stopped after this key.
	end: Option<String>,
}

struct Searched {
	keys: Vec<String>,
	/// Nothing else that is stored fits.
	all: bool,
	/// See [`Found::end`].
	end: Option<String>,
}

impl Searched {
	fn are_enough(&self, most: Option<usize>) -> bool {
		self.all || most.is_some_and(|most| self.keys.len() >= most)
	}
}

enum Backend {
	Memory(memory::MemoryTx),
	Mongo(Box<mongo::MongoTx>),
}

struct Row {
	plain: bool,
	index: Index,
	body: String,
}

type Index = Vec<(&'static str, Scalar)>;

enum Change {
	Put(Row),
	/// The database has it already, for this transaction alone. Only the search fields are still here.
	Sent(Index),
	Delete,
}

/// Reads alone, without a transaction, so none has to be ended. It sees only what most of the database has.
/// Whoever acts on it checks it again in the transaction that acts.
pub struct Look(Tx);

#[derive(serde::Deserialize)]
pub(crate) struct Waiting {
	#[serde(rename = "_id")]
	pub workspace: guild_contract::ids::WorkspaceId,
	pub version: String,
	pub saved_ms: i64,
	pub count: i64,
}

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

type Table = BTreeMap<String, Change>;
type Tables = BTreeMap<&'static str, Table>;

impl Row {
	fn project<T: DeserializeOwned>(&self, fields: &[&str]) -> Result<T, Fault> {
		let mut data = serde_json::json!({});
		if fields.contains(&"body_bytes") {
			data["body_bytes"] = self.body.len().into();
		}
		for (field, value) in &self.index {
			if fields.contains(field) {
				data[*field] = match value {
					Scalar::Int(i) | Scalar::Time(i) => (*i).into(),
					Scalar::Text(s) => s.clone().into(),
				};
			}
		}
		serde_json::from_value(data).map_err(Fault::internal)
	}

	fn matches(&self, term: &Term) -> bool {
		let values = |field: &'static str| self.index.iter().filter(move |(name, _)| *name == field).map(|(_, v)| v);
		match term {
			Term::Is(field, wanted) => values(field).any(|v| v == wanted),
			Term::AtMost(field, most) => values(field).any(|v| matches!(v, Scalar::Int(i) if i <= most)),
			Term::Between(field, from, to) => {
				values(field).any(|v| matches!(v, Scalar::Int(i) if from <= i && i <= to))
			}
			Term::OneOf(field, wanted) => values(field).any(|v| wanted.contains(v)),
			Term::Either(fields) => fields.iter().any(|(field, wanted)| values(field).any(|v| v == wanted)),
			Term::Without(field) => values(field).next().is_none(),
			Term::Before(field, first) => !values(field).any(|v| matches!(v, Scalar::Int(i) if i >= first)),
		}
	}
}

fn texts(index: &Index, field: &'static str) -> Vec<String> {
	let texts = index.iter().filter_map(|(name, value)| match value {
		Scalar::Text(text) if *name == field => Some(text.clone()),
		_ => None,
	});
	texts.collect()
}

impl Change {
	/// The bytes that still have to go to the database.
	fn unsent(&self) -> usize {
		if let Self::Put(row) = self { row.body.len() } else { 0 }
	}
}

fn number(index: &Index, field: &'static str) -> Option<i64> {
	let numbers = index.iter().filter_map(|(name, value)| match value {
		Scalar::Int(number) if *name == field => Some(*number),
		_ => None,
	});
	numbers.min()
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
		let (written, read, searched, listed) = Default::default();
		Self { backend, written, unsent: 0, read, kept: 0, searched, listed, wrote_together: false }
	}

	pub async fn get<D: Doc>(&mut self, key: &str) -> Result<Option<D>, Fault> {
		match self.written.get(D::NAME).and_then(|table| table.get(key)) {
			Some(Change::Put(row)) => return decode(&row.body).map(Some),
			Some(Change::Delete) => return Ok(None),
			Some(Change::Sent(_)) | None => {}
		}
		if !self.read.get(D::NAME).is_some_and(|table| table.contains_key(key)) {
			self.make_room();
			let body = match &mut self.backend {
				Backend::Memory(tx) => tx.get(D::NAME, key),
				Backend::Mongo(tx) => tx.get(D::NAME, key).await?,
			};
			self.keep(D::NAME, [(key.to_owned(), body)]);
		}
		self.read[D::NAME][key].as_deref().map(decode).transpose()
	}

	fn keep(&mut self, kind: &'static str, stored: impl IntoIterator<Item = (String, Option<String>)>) {
		let table = self.read.entry(kind).or_default();
		for (key, body) in stored {
			self.kept += body.as_ref().map_or(0, String::len);
			self.kept -= table.insert(key, body).flatten().map_or(0, |old| old.len());
		}
	}

	/// Comes before every read. Whoever needs again what goes here asks the database again.
	fn make_room(&mut self) {
		if self.kept > MOST_KEPT {
			(self.read, self.searched, self.kept) = Default::default();
		}
	}

	/// Reads all of these at once. After that, `get` knows each of them, also one that is not there. If they are large,
	/// it reads only the first ones, and `get` asks for each of the others.
	pub async fn load<D: Doc>(&mut self, keys: impl IntoIterator<Item = String>) -> Result<(), Fault> {
		let (read, written) = (self.read.get(D::NAME), self.written.get(D::NAME));
		let known = |key: &String| {
			read.is_some_and(|table| table.contains_key(key)) || written.is_some_and(|table| table.contains_key(key))
		};
		let mut keys: BTreeSet<String> = keys.into_iter().filter(|key| !known(key)).collect();
		if keys.is_empty() {
			return Ok(());
		}
		self.make_room();
		let query = Query { bytes: Some(PART), ..Query::default().among(keys.clone()) };
		let Found { rows, end } = self.stored(D::NAME, &query).await?;
		if let Some(end) = end {
			keys.split_off(&end);
		}
		self.keep(D::NAME, keys.into_iter().map(|key| (key, None)));
		self.keep(D::NAME, rows.into_iter().map(|(key, body)| (key, Some(body))));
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
			let Found { rows, end } = self.stored(D::NAME, &query).await?;
			rest = end.map(|end| rest.split_off(&format!("{end}\0"))).unwrap_or_default();
			for (_, body) in rows {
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
	pub async fn find<D: Doc>(&mut self, query: Query) -> Result<Vec<D>, Fault> {
		Ok(self.search(query).await?.docs)
	}

	/// The same, and it stops when there is enough.
	pub async fn find_part<D: Doc>(&mut self, query: Query, bytes: usize) -> Result<Part<D>, Fault> {
		self.search(Query { bytes: Some(bytes), ..query }).await
	}

	/// What `pick` takes from each document that fits, in the order of their keys. There can be many and they can be
	/// large, so it holds few of them at a time.
	pub async fn sift<D: Doc, T>(
		&mut self,
		mut query: Query,
		mut pick: impl FnMut(D) -> Option<T>,
	) -> Result<Vec<T>, Fault> {
		let mut picked = vec![];
		loop {
			let part = self.find_part(query.clone(), PART).await?;
			picked.extend(part.docs.into_iter().filter_map(&mut pick));
			match part.next {
				Some(next) => query.after_key = Some(next),
				None => return Ok(picked),
			}
		}
	}

	/// The keys of all that fits, like [`Tx::find`]. It reads no document, however large they are.
	pub async fn keys_of<D: Doc>(&mut self, query: Query) -> Result<Vec<String>, Fault> {
		let most = self.and_more::<D>(query.clone());
		let search = (D::NAME, Query { limit: None, ..query.clone() });
		if !self.listed.get(&search).is_some_and(|found| found.are_enough(most.limit)) {
			let keys = self.keys(D::NAME, &most).await?;
			let all = most.limit.is_none_or(|most| keys.len() < most);
			self.listed.insert(search.clone(), Searched { keys, all, end: None });
		}
		let stored = self.listed[&search].keys.iter().map(|key| (key.clone(), ()));
		let found = self.with_written::<D, _>(&query, stored, |_| ());
		Ok(found.into_keys().take(query.limit.unwrap_or(usize::MAX)).collect())
	}

	/// The same, and the texts in this search field of each.
	pub async fn fields_of<D: Doc>(
		&mut self,
		query: Query,
		field: &'static str,
	) -> Result<BTreeMap<String, Vec<String>>, Fault> {
		let limit = query.limit;
		let most = self.and_more::<D>(query.clone());
		let stored = match &mut self.backend {
			Backend::Memory(tx) => tx.fields(D::NAME, field, &most),
			Backend::Mongo(tx) => tx.fields(D::NAME, field, &most).await?,
		};
		let found = self.with_written::<D, _>(&query, stored, |row| texts(&row.index, field));
		Ok(found.into_iter().take(limit.unwrap_or(usize::MAX)).collect())
	}

	/// A stored document may no longer fit after a write here, so this asks for as many more.
	fn and_more<D: Doc>(&self, query: Query) -> Query {
		let written = self.written.get(D::NAME).into_iter().flatten();
		let unsent = written.filter(|(_, change)| !matches!(change, Change::Sent(_))).count();
		Query { limit: query.limit.map(|limit| limit + unsent), ..query }
	}

	fn with_written<D: Doc, T>(
		&self,
		query: &Query,
		stored: impl IntoIterator<Item = (String, T)>,
		pick: impl Fn(&Row) -> T,
	) -> BTreeMap<String, T> {
		let mut found: BTreeMap<String, T> = stored.into_iter().collect();
		for (key, change) in self.written.get(D::NAME).into_iter().flatten() {
			match change {
				Change::Put(row) if query.fits(key, row) => found.insert(key.clone(), pick(row)),
				Change::Put(_) | Change::Delete => found.remove(key),
				Change::Sent(_) => None,
			};
		}
		found
	}

	async fn search<D: Doc>(&mut self, mut query: Query) -> Result<Part<D>, Fault> {
		let most = self.and_more::<D>(query.clone()).limit;
		let limit = query.limit.take();
		let search = (D::NAME, query);
		if !self.searched.get(&search).is_some_and(|found| found.are_enough(most)) {
			self.make_room();
			let query = Query { limit: most, ..search.1.clone() };
			let Found { rows, end } = self.stored(D::NAME, &query).await?;
			let all = end.is_none() && most.is_none_or(|most| rows.len() < most);
			let keys = rows.iter().map(|(key, _)| key.clone()).collect();
			self.searched.insert(search.clone(), Searched { keys, all, end });
			self.keep(D::NAME, rows.into_iter().map(|(key, body)| (key, Some(body))));
		}
		let (query, limit) = (&search.1, limit.unwrap_or(usize::MAX));
		let (searched, read) = (&self.searched[&search], self.read.get(D::NAME));
		let body = |key: &'_ String| read?.get(key)?.as_deref();
		let mut found: BTreeMap<&str, &str> =
			searched.keys.iter().filter_map(|key| Some((&**key, body(key)?))).collect();
		let bytes = found.values().map(|body| body.len()).sum();
		// Whatever lies after the end of this part belongs to the next one.
		let end = searched.end.as_ref().or(searched.keys.last()).filter(|_| !searched.all);
		let limits = |end: &String, key: &str| if query.newest { key >= &**end } else { key <= &**end };
		let is_here = |key: &str| end.filter(|_| query.bytes.is_some()).is_none_or(|end| limits(end, key));
		for (key, change) in self.written.get(D::NAME).into_iter().flatten() {
			match change {
				Change::Put(row) if query.fits(key, row) && is_here(key) => found.insert(key, &row.body),
				Change::Put(_) | Change::Delete => found.remove(&**key),
				Change::Sent(_) => None,
			};
		}
		let skipped = if query.newest { found.len().saturating_sub(limit) } else { 0 };
		let cut = found.len() > limit;
		let found: Vec<(&str, &str)> = found.into_iter().skip(skipped).take(limit).collect();
		let last = if query.newest { found.first() } else { found.last() };
		let last = last.filter(|_| cut).map(|(key, _)| (*key).to_owned());
		let next = last.or_else(|| end.cloned());
		let docs = found.into_iter().map(|(_, body)| decode(body)).collect::<Result<_, _>>()?;
		Ok(Part { docs, bytes, next })
	}

	async fn stored(&mut self, kind: &str, query: &Query) -> Result<Found, Fault> {
		match &mut self.backend {
			Backend::Memory(tx) => Ok(tx.find(kind, query)),
			Backend::Mongo(tx) => tx.find(kind, query).await,
		}
	}

	/// Lets go of what was read of this kind, so that it takes no memory any more. Another read finds the same.
	pub fn forget<D: Doc>(&mut self) {
		let gone = self.read.remove(D::NAME).into_iter().flatten();
		self.kept -= gone.filter_map(|(_, body)| Some(body?.len())).sum::<usize>();
		self.searched.retain(|(kind, _), _| *kind != D::NAME);
	}

	/// The keys alone, of stored documents. It opens none, so it also finds one that cannot be opened.
	pub async fn keys(&mut self, kind: &str, query: &Query) -> Result<Vec<String>, Fault> {
		match &mut self.backend {
			Backend::Memory(tx) => Ok(tx.find(kind, query).rows.into_iter().map(|(key, _)| key).collect()),
			Backend::Mongo(tx) => tx.keys(kind, query).await,
		}
	}

	/// Selected scalar search fields, including writes in this transaction. `body_bytes` gives the size without reading
	/// the body. With `newest`, returns the last matches in key order. Otherwise the order is unspecified.
	pub async fn project<D: Doc, T: DeserializeOwned + Send + Sync>(
		&mut self,
		query: &Query,
		fields: &[&str],
	) -> Result<Vec<T>, Fault> {
		let most = self.and_more::<D>(query.clone());
		let stored = match &mut self.backend {
			Backend::Memory(tx) => tx.project(D::NAME, &most, fields)?,
			Backend::Mongo(tx) => tx.project(D::NAME, &most, fields).await?,
		};
		if !self.written.contains_key(D::NAME) {
			return Ok(stored.into_iter().map(|(_, value)| value).collect());
		}
		let stored = stored.into_iter().map(|(key, value)| (key, Ok(value)));
		let found = self.with_written::<D, _>(query, stored, |row| row.project(fields));
		let limit = query.limit.unwrap_or(usize::MAX);
		let skip = if query.newest { found.len().saturating_sub(limit) } else { 0 };
		found.into_values().skip(skip).take(limit).collect()
	}

	pub(crate) async fn waiting(&mut self, skip: Option<&str>) -> Result<Vec<Waiting>, Fault> {
		let name = crate::docs::ContractVersionDoc::NAME;
		match &mut self.backend {
			Backend::Memory(tx) => tx.waiting(name, skip),
			Backend::Mongo(tx) => tx.waiting(name, skip).await,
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
		let changes = self.written.get(kind).into_iter().flatten();
		changes.filter_map(move |(key, change)| match change {
			Change::Put(Row { index, .. }) | Change::Sent(index) => Some((&**key, number(index, field)?)),
			Change::Delete => None,
		})
	}

	/// How many are stored, without what this transaction wrote.
	/// Counts no further than the limit of the query.
	pub async fn count<D: Doc>(&mut self, query: Query) -> Result<u64, Fault> {
		match &mut self.backend {
			Backend::Memory(tx) => Ok(tx.find(D::NAME, &query).rows.len() as u64),
			Backend::Mongo(tx) => tx.count(D::NAME, &query).await,
		}
	}

	/// Write the document even when its body is unchanged. In memory the transaction already holds it.
	pub async fn hold<D: Doc>(&mut self, doc: &D) -> Result<(), Fault> {
		if let Backend::Mongo(tx) = &mut self.backend {
			tx.hold(&[(D::NAME, doc.key())]).await?;
		}
		Ok(())
	}

	pub async fn put<D: Doc>(&mut self, doc: &D) -> Result<(), Fault> {
		let body = serde_json::to_string(doc).map_err(Fault::internal)?;
		self.wrote_together |= D::TOGETHER;
		self.change(D::NAME, doc.key(), Change::Put(Row { plain: D::PLAIN, index: doc.index(), body }));
		if self.unsent > MOST_KEPT { self.send_early().await } else { Ok(()) }
	}

	pub fn delete<D: Doc>(&mut self, key: &str) {
		self.wrote_together |= D::TOGETHER;
		self.remove(D::NAME, key.to_owned());
	}

	/// Deletes a document of any kind. This is for a workspace that is gone already.
	pub fn remove(&mut self, kind: &'static str, key: String) {
		self.change(kind, key, Change::Delete);
	}

	fn change(&mut self, kind: &'static str, key: String, change: Change) {
		self.unsent += change.unsent();
		let old = self.written.entry(kind).or_default().insert(key, change);
		self.unsent -= old.map_or(0, |old| old.unsent());
	}

	/// Gives the database what waits here for the commit, so that it takes no memory any more. Nobody else sees it
	/// before the commit, but nobody else can write these documents either. So the workspace itself never goes early.
	/// Every change in it needs that one.
	async fn send_early(&mut self) -> Result<(), Fault> {
		let Backend::Mongo(tx) = &mut self.backend else { return Ok(()) };
		let early = || |(kind, _): &(&&'static str, &mut Table)| **kind != WorkspaceDoc::NAME;
		let tables = self.written.iter_mut().filter(early());
		tx.write(tables.map(|(kind, table)| (*kind, &*table))).await?;
		for (kind, table) in self.written.iter_mut().filter(early()) {
			let mut read = self.read.get_mut(kind);
			for (key, change) in table {
				self.unsent -= change.unsent();
				let Change::Put(row) = change else { continue };
				*change = Change::Sent(std::mem::take(&mut row.index));
				let old = read.as_mut().and_then(|table| table.remove(key)).flatten();
				self.kept -= old.map_or(0, |old| old.len());
			}
		}
		// The next search finds these documents as they are now.
		self.searched.clear();
		self.listed.clear();
		Ok(())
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

	/// Dropping a transaction before starting its commit discards it.
	pub async fn commit(self) -> Result<(), Fault> {
		self.commit_then(|_| {}).await
	}

	/// Report whether the commit succeeded even if the caller left while it was in flight.
	pub async fn commit_then(self, done: impl FnOnce(bool) + Send + 'static) -> Result<(), Fault> {
		match self.backend {
			Backend::Memory(tx) => {
				tx.commit(self.written);
				done(true);
				Ok(())
			}
			Backend::Mongo(tx) => tx.commit(self.written, done).await,
		}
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
	async fn projecting_the_latest_rows_keeps_the_last_keys_in_order() {
		#[derive(Deserialize)]
		struct Rank {
			rank: i64,
		}
		let store = Store::memory();
		let mut tx = store.begin().await.unwrap();
		for (key, rank) in [("a", 1), ("b", 2), ("c", 3)] {
			tx.put(&note(key, rank)).await.unwrap();
		}
		tx.commit().await.unwrap();
		let mut tx = store.begin().await.unwrap();
		let latest = tx.project::<Note, Rank>(&Query::default().newest(2), &["rank"]).await.unwrap();
		assert_eq!(latest.into_iter().map(|r| r.rank).collect::<Vec<_>>(), [2, 3]);
		tx.delete::<Note>("c");
		tx.put(&note("b", 4)).await.unwrap();
		tx.put(&note("d", 5)).await.unwrap();
		let latest = tx.project::<Note, Rank>(&Query::default().newest(2), &["rank"]).await.unwrap();
		assert_eq!(latest.into_iter().map(|r| r.rank).collect::<Vec<_>>(), [4, 5]);
		let small = Query::default().at_most("rank", 3).newest(2);
		let latest = tx.project::<Note, Rank>(&small, &["rank"]).await.unwrap();
		assert_eq!(latest.into_iter().map(|r| r.rank).collect::<Vec<_>>(), [1]);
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

	#[derive(Serialize, Deserialize)]
	struct Page {
		name: String,
		book: String,
		text: String,
	}

	impl Doc for Page {
		const NAME: &'static str = "pages";
		const TOGETHER: bool = false;
		const PLAIN: bool = false;

		fn key(&self) -> String {
			self.name.clone()
		}

		fn index(&self) -> Vec<(&'static str, Scalar)> {
			vec![("book", self.book.as_str().into())]
		}
	}

	fn page(name: &str, book: &str, bytes: usize) -> Page {
		Page { name: name.into(), book: book.into(), text: "x".repeat(bytes) }
	}

	fn names(pages: &[Page]) -> String {
		pages.iter().map(|page| &*page.name).collect()
	}

	#[tokio::test]
	async fn parts_together_have_everything_once_also_what_was_written_here() {
		let store = Store::memory();
		let mut tx = store.begin().await.unwrap();
		for name in ["b", "d", "f", "h"] {
			tx.put(&page(name, "one", 1000)).await.unwrap();
		}
		tx.commit().await.unwrap();
		let mut tx = store.begin().await.unwrap();
		for name in ["a", "e", "i"] {
			tx.put(&page(name, "one", 10)).await.unwrap();
		}
		tx.put(&page("d", "two", 10)).await.unwrap();
		tx.delete::<Page>("f");
		for (newest, wanted) in [(false, ["ab", "eh", "i"]), (true, ["hi", "be", "a"])] {
			let query = Query { newest, ..Query::default().is("book", "one") };
			let (mut parts, mut after) = (vec![], None);
			loop {
				let part = tx.find_part::<Page>(query.clone().after(after), 1500).await.unwrap();
				parts.push(names(&part.docs));
				after = part.next;
				if after.is_none() {
					break;
				}
			}
			assert_eq!(parts, wanted);
		}
		let part = tx.find_part::<Page>(Query::default().is("book", "one").limit(3), 1500).await.unwrap();
		assert_eq!((names(&part.docs), part.next.as_deref()), ("ab".into(), Some("d")));
		let part = tx.find_part::<Page>(Query::default().is("book", "one").limit(1), 1500).await.unwrap();
		assert_eq!((names(&part.docs), part.next.as_deref()), ("a".into(), Some("a")));
	}

	#[tokio::test]
	async fn keys_and_fields_are_those_of_the_documents_that_a_search_finds() {
		let store = Store::memory();
		let mut tx = store.begin().await.unwrap();
		for name in ["b", "d", "f", "h"] {
			tx.put(&page(name, "one", 10)).await.unwrap();
		}
		tx.commit().await.unwrap();
		let mut tx = store.begin().await.unwrap();
		let one = Query::default().is("book", "one");
		assert_eq!(tx.keys_of::<Page>(one.clone().limit(2)).await.unwrap(), ["b", "d"]);
		tx.put(&page("a", "one", 10)).await.unwrap();
		tx.put(&page("d", "two", 10)).await.unwrap();
		tx.delete::<Page>("f");
		for (limit, wanted) in [(1, "a"), (2, "ab"), (3, "abh"), (9, "abh")] {
			let query = one.clone().limit(limit);
			assert_eq!(tx.keys_of::<Page>(query.clone()).await.unwrap().concat(), wanted);
			let fields = tx.fields_of::<Page>(query.clone(), "book").await.unwrap();
			assert!(fields.values().all(|books| books == &["one"]));
			assert_eq!(fields.into_keys().collect::<String>(), wanted);
			assert_eq!(names(&tx.find(query).await.unwrap()), wanted);
		}
		let two = tx.fields_of::<Page>(Query::default().among(["d".into(), "h".into()].into()), "book").await.unwrap();
		assert_eq!(two, BTreeMap::from([("d".into(), vec!["two".into()]), ("h".into(), vec!["one".into()])]));
	}

	#[tokio::test]
	async fn a_transaction_that_reads_very_much_keeps_only_some_of_it() {
		let store = Store::memory();
		let mut tx = store.begin().await.unwrap();
		let all: Vec<String> = (10..70).map(|n| n.to_string()).collect();
		for name in &all {
			tx.put(&page(name, "one", 300_000)).await.unwrap();
		}
		tx.commit().await.unwrap();
		let bytes_in = |tx: &Tx| tx.read.values().flat_map(BTreeMap::values).flatten().map(String::len).sum::<usize>();
		// What it had already may be a little below the limit when the next part comes.
		let most = MOST_KEPT + PART + 400_000;

		let mut tx = store.begin().await.unwrap();
		let one = Query::default().is("book", "one");
		let found = tx.sift(one.clone(), |page: Page| Some(page.name)).await.unwrap();
		assert_eq!(found, all);
		assert!((1..most).contains(&tx.kept), "{} are kept", tx.kept);
		assert_eq!(bytes_in(&tx), tx.kept);

		tx.load::<Page>(all.clone()).await.unwrap();
		for name in all.iter().chain(&all[..3]) {
			assert_eq!(tx.get::<Page>(name).await.unwrap().map(|page| page.name).as_ref(), Some(name));
			assert!(tx.kept < most, "{} are kept", tx.kept);
			assert_eq!(bytes_in(&tx), tx.kept);
		}
		tx.forget::<Page>();
		assert_eq!((tx.kept, bytes_in(&tx)), (0, 0));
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
