//! The authority. Every transaction reads one snapshot and commits to a majority.

use std::{
	collections::{BTreeMap, BTreeSet},
	fmt::Display,
	sync::Arc,
	time::Duration,
};

use mongodb::{
	Client, ClientSession, Collection, Database, IndexModel, SessionCursor,
	bson::{Binary, Bson, DateTime, Document, doc, spec::BinarySubtype},
	error::{Error, ErrorKind, TRANSIENT_TRANSACTION_ERROR, UNKNOWN_TRANSACTION_COMMIT_RESULT, WriteFailure},
	options::{
		Acknowledgment, ClientOptions, DatabaseOptions, DeleteOneModel, Hint, IndexOptions, ReadConcern,
		ReadPreference, ReplaceOneModel, SelectionCriteria, UpdateOneModel, WriteConcern, WriteModel,
	},
};

use super::{Change, Found, Key, Query, Row, Scalar, Table, Tables, Term};
use crate::{
	docs::{INDEX_VERSION, SEALED},
	fault::Fault,
	ring::Ring,
};

const DUPLICATE_KEY: i32 = 11_000;
/// What version 8.0 answers as its protocol version.
const MONGODB_8: i32 = 25;
const FIND_SERVER: Duration = Duration::from_secs(5);
const COMMIT_TRIES: u32 = 5;
/// Unless the address says another number.
const CONNECTIONS: u32 = 24;

#[derive(Clone)]
pub struct Mongo {
	client: Client,
	data: Database,
	ring: Arc<Ring>,
	pub(super) connections: usize,
}

pub struct MongoTx {
	client: Client,
	session: ClientSession,
	data: Database,
	ring: Arc<Ring>,
}

/// The fields that each collection is searched by. Terms that only narrow a search need no index.
const INDEXES: &[(&str, &[&str])] = &[
	("workspaces", &["owner", "external", "stopped", INDEX_VERSION]),
	("members", &["workspace", "id", "subject", "person", INDEX_VERSION]),
	("invitations", &["workspace", "by"]),
	("runtimes", &["for", "owner", "external", INDEX_VERSION, SEALED]),
	("replays", &[SEALED, "workspace", "by"]),
	("board_sessions", &[SEALED, "subject"]),
	("connections", &["runtime", "deliver", "open", "retry", "stream"]),
	("agents", &["workspace", "runtime", "external", "owner", "key"]),
	("departments", &["workspace", "member", "external"]),
	("projects", &["workspace"]),
	("contract_runs", &["workspace", "open", INDEX_VERSION]),
	("contract_history", &["workspace", "root"]),
	("contracts", &["workspace", INDEX_VERSION]),
	("contract_versions", &["workspace", "contract", INDEX_VERSION]),
	("build_turns", &["last_turn", "workspace"]),
	("contract_grants", &["workspace", "recipient", "by"]),
	("triggers", &["workspace", "originator", "hook", "fire", SEALED]),
	("meters", &["sweep"]),
	("queues", &["due"]),
	(
		"work_items",
		&[
			"workspace",
			"key",
			"queued",
			"queued_for",
			"department",
			"assignee",
			"candidate",
			"parent",
			"checks",
			"root",
			"blocker",
			"involved",
			"first",
			"wake",
			"telling",
			"due",
			"label",
			INDEX_VERSION,
		],
	),
	("runs", &["item", "active_holder", "active_runtime", "lease"]),
	("asks", &["workspace", "item", "review", "to", "line", "open_on", "open_to", "late", "untold", INDEX_VERSION]),
	("guidance", &["item", "line", "for_item", "for_agent"]),
	("comments", &["item"]),
	("inbox", &["for", "for_state", "ask"]),
	("logs", &["holder"]),
	("watches", &["item"]),
	("artifacts", &["item"]),
	("history", &["item"]),
	("events", &["workspace", "root", "agent", "type", INDEX_VERSION]),
	("totals", &["month"]),
	("audit", &["workspace", "outside"]),
	("identity_clears", &["unfinished", "recent", "user"]),
	("erasures", &["unfinished", "of"]),
];

/// For lists with two filters, of which each alone can leave everything that was ever closed.
const PAIRS: &[(&str, [&str; 2])] = &[
	("contract_versions", ["waiting", "saved_ms"]),
	("work_items", ["workspace", "status"]),
	("work_items", ["workspace", "closed_ms"]),
	("work_items", ["closed_agent", "closed_ms"]),
	("work_items", ["closed_department", "closed_ms"]),
	("work_items", ["involved", "status"]),
	("asks", ["workspace", "state"]),
	("asks", ["to", "state"]),
];

fn pair(first: &str, second: &str) -> Document {
	doc! { format!("i.{first}"): 1, format!("i.{second}"): 1, "_id": 1 }
}

impl Mongo {
	pub async fn connect(url: &str, database: Option<&str>, ring: Arc<Ring>) -> Result<Self, String> {
		// The driver's own message can repeat parts of the address, and the address holds a password.
		let mut options = ClientOptions::parse(url).await.map_err(|_| "the MongoDB address is not valid")?;
		options.app_name.get_or_insert_with(|| "guild".into());
		options.server_selection_timeout.get_or_insert(FIND_SERVER);
		let connections = *options.max_pool_size.get_or_insert(CONNECTIONS) as usize;
		let client = Client::with_options(options).map_err(|_| "the MongoDB options are not valid")?;
		let named = database.map(|name| client.database(name)).or_else(|| client.default_database());
		let data = named.ok_or("the MongoDB address names no database, and no setting does")?;
		let store = Self { client, data, ring, connections };
		let hello = store.data.run_command(doc! { "hello": 1 }).await;
		let hello = hello.map_err(|error| format!("MongoDB: {}", kind(&error)))?;
		if hello.get_i32("maxWireVersion").unwrap_or(0) < MONGODB_8 || !hello.contains_key("setName") {
			return Err("MongoDB must be a replica set of version 8.0 or later".into());
		}
		store.create_indexes().await.map_err(|error| format!("MongoDB: {}", kind(&error)))?;
		Ok(store)
	}

	/// Creating an index that exists changes nothing, so every replica does this at start.
	async fn create_indexes(&self) -> Result<(), Error> {
		for (name, fields) in INDEXES {
			let indexes = fields.iter().map(|field| {
				// The search for old documents looks for those without the field.
				let options = IndexOptions::builder().sparse(![INDEX_VERSION, SEALED].contains(field)).build();
				IndexModel::builder().keys(doc! { format!("i.{field}"): 1, "_id": 1 }).options(options).build()
			});
			self.data.collection::<Document>(name).create_indexes(indexes).await?;
		}
		for (name, [first, second]) in PAIRS {
			let options = IndexOptions::builder().sparse(true).build();
			let index = IndexModel::builder().keys(pair(first, second)).options(options).build();
			self.data.collection::<Document>(name).create_index(index).await?;
		}
		let unique = IndexOptions::builder().unique(true).build();
		let prefix = IndexModel::builder().keys(doc! { "i.prefix": 1 }).options(unique).build();
		self.data.collection::<Document>("workspaces").create_index(prefix).await?;
		let expires = IndexOptions::builder().expire_after(Duration::ZERO).build();
		let expires = IndexModel::builder().keys(doc! { "i.expires": 1 }).options(expires).build();
		for name in ["replays", "identity_clears", "board_sessions", "invitations", "firings", "owners", "totals"] {
			self.data.collection::<Document>(name).create_index(expires.clone()).await?;
		}
		Ok(())
	}

	pub async fn close(&self) {
		self.client.clone().shutdown().await;
	}

	pub async fn begin(&self) -> Result<MongoTx, Fault> {
		let mut session = self.client.start_session().await.map_err(fault)?;
		session
			.start_transaction()
			.read_concern(ReadConcern::snapshot())
			.write_concern(WriteConcern::builder().w(Acknowledgment::Majority).build())
			.selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
			.await
			.map_err(fault)?;
		Ok(MongoTx { client: self.client.clone(), session, data: self.data.clone(), ring: self.ring.clone() })
	}

	/// The same reads without a transaction. The session makes each of them see at least what the one before saw.
	pub async fn look(&self) -> Result<MongoTx, Fault> {
		let session = self.client.start_session().await.map_err(fault)?;
		let committed = DatabaseOptions::builder()
			.read_concern(ReadConcern::majority())
			.selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
			.build();
		let data = self.client.database_with_options(self.data.name(), committed);
		Ok(MongoTx { client: self.client.clone(), session, data, ring: self.ring.clone() })
	}

	/// The driver gives up a transaction that is dropped, but not while its first statement is on the way.
	/// This one locks documents, so it runs to its end even when nobody waits for it any more.
	pub async fn begin_holding(&self, held: &[Key]) -> Result<MongoTx, Fault> {
		let (store, held) = (self.clone(), held.to_vec());
		own_task(async move {
			let mut tx = store.begin().await?;
			tx.hold(&held).await?;
			Ok(tx)
		})
		.await
	}
}

/// Runs this to its end also when nobody waits for it any more. Only the end of the process cuts it off. Then nobody
/// knows what the database did, as when it does not answer.
///
/// The task starts at once, so whoever waits for it keeps no room for the work itself.
fn own_task<T: Send + 'static>(
	work: impl Future<Output = Result<T, Fault>> + Send + 'static,
) -> impl Future<Output = Result<T, Fault>> {
	let task = tokio::spawn(work);
	async {
		task.await
			.unwrap_or_else(|error| Err(if error.is_cancelled() { Fault::Unreachable } else { Fault::internal(error) }))
	}
}

/// If documents have to stay below some bytes together, so many come in one round trip. It is a page of the usual
/// length and one more, twice.
const AT_ONCE: u32 = 102;
/// Of those, a body with more bytes than this comes in a round trip of its own, after its size is known.
const SMALL: i32 = 20_000;

impl MongoTx {
	fn table(&self, name: &str) -> Collection<Document> {
		self.data.collection(name)
	}

	pub(super) async fn hold(&mut self, held: &[Key]) -> Result<(), Fault> {
		let hold = |(name, key): &Key| -> WriteModel {
			let hold = UpdateOneModel::builder().namespace(self.table(name).namespace());
			hold.filter(doc! { "_id": key }).update(doc! { "$inc": { "held": 1_i64 } }).build().into()
		};
		let writes: Vec<_> = held.iter().map(hold).collect();
		self.client.bulk_write(writes).session(&mut self.session).await.map_err(fault)?;
		Ok(())
	}

	pub async fn get(&mut self, name: &str, key: &str) -> Result<Option<String>, Fault> {
		let table = self.table(name);
		let found = table.find_one(doc! { "_id": key }).projection(body()).session(&mut self.session).await;
		Ok(found.map_err(fault)?.map(|row| self.read(name, row)).transpose()?.map(|(_, body)| body))
	}

	pub async fn get_dated(&mut self, name: &str, key: &str) -> Result<Option<(String, i64)>, Fault> {
		let table = self.table(name);
		let found = table.find_one(doc! { "_id": key }).projection(doc! { "b": 1, "k": 1, "s": 1, "now": "$$NOW" });
		let Some(row) = found.session(&mut self.session).await.map_err(fault)? else { return Ok(None) };
		let now = row.get_datetime("now").map_err(Fault::internal)?.timestamp_millis();
		Ok(Some((self.read(name, row)?.1, now)))
	}

	pub async fn count(&mut self, name: &str, query: &Query) -> Result<u64, Fault> {
		let table = self.table(name);
		let mut count = table.count_documents(filter(query));
		if let Some(most) = query.limit {
			count = count.limit(most as u64);
		}
		count.session(&mut self.session).await.map_err(fault)
	}

	pub async fn keys(&mut self, name: &str, query: &Query) -> Result<Vec<String>, Fault> {
		let limit = query.limit.map_or(0, |n| n as i64);
		let table = self.table(name);
		let find = table.find(filter(query)).projection(doc! { "_id": 1 }).sort(doc! { "_id": 1 }).limit(limit);
		let mut cursor = find.session(&mut self.session).await.map_err(fault)?;
		let mut keys = Vec::new();
		while let Some(found) = cursor.next(&mut self.session).await {
			keys.push(found.map_err(fault)?.get_str("_id").map_err(Fault::internal)?.to_owned());
		}
		Ok(keys)
	}

	pub async fn fields(
		&mut self,
		name: &str,
		field: &'static str,
		query: &Query,
	) -> Result<Vec<(String, Vec<String>)>, Fault> {
		let (limit, table) = (query.limit.map_or(0, |n| n as i64), self.table(name));
		let find = table.find(filter(query)).projection(doc! { "_id": 1, format!("i.{field}"): 1 });
		let find = find.sort(doc! { "_id": 1 }).limit(limit);
		let mut cursor = find.session(&mut self.session).await.map_err(fault)?;
		let mut found = Vec::new();
		while let Some(row) = cursor.next(&mut self.session).await {
			let row = row.map_err(fault)?;
			let texts = row.get_document("i").ok().and_then(|i| i.get(field)).map(texts).unwrap_or_default();
			found.push((row.get_str("_id").map_err(Fault::internal)?.to_owned(), texts));
		}
		Ok(found)
	}

	pub async fn project<T: serde::de::DeserializeOwned + Send + Sync>(
		&mut self,
		name: &str,
		query: &Query,
		fields: &[&str],
	) -> Result<Vec<(String, T)>, Fault> {
		#[derive(serde::Deserialize)]
		struct Projected<T> {
			_id: String,
			i: T,
		}
		let mut projection = doc! { "_id": 1 };
		for field in fields {
			if *field == "body_bytes" {
				projection.insert("i.body_bytes", body_size());
			} else {
				projection.insert(format!("i.{field}"), 1);
			}
		}
		let table = self.data.collection::<Projected<T>>(name);
		let mut find = table.find(filter(query)).projection(projection).limit(query.limit.map_or(0, |n| n as i64));
		if query.newest {
			find = find.sort(doc! { "_id": -1 });
		}
		// Use both fields even when another index starts with the same one.
		if let [Term::Is(first, _), Term::Between(second, ..)] = query.terms.as_slice()
			&& PAIRS.contains(&(name, [first, second]))
		{
			find = find.hint(Hint::Keys(pair(first, second)));
		}
		let mut cursor = find.session(&mut self.session).await.map_err(fault)?;
		let mut found = Vec::new();
		while let Some(row) = cursor.next(&mut self.session).await {
			let row = row.map_err(fault)?;
			found.push((row._id, row.i));
		}
		if query.newest {
			found.reverse();
		}
		Ok(found)
	}

	pub(super) async fn waiting(&mut self, name: &str, skip: Option<&str>) -> Result<Vec<super::Waiting>, Fault> {
		let mut waiting = doc! { "i.waiting": { "$exists": true } };
		if let Some(key) = skip {
			waiting.insert("_id", doc! { "$ne": key });
		}
		let pipeline = [
			doc! { "$match": waiting },
			doc! { "$sort": pair("waiting", "saved_ms") },
			doc! { "$group": {
				"_id": "$i.waiting", "workspace": { "$first": "$i.waiting" },
				"version": { "$first": "$_id" }, "saved_ms": { "$first": "$i.saved_ms" },
				"count": { "$sum": 1_i64 }
			} },
		];
		let mut cursor = self
			.table(name)
			.aggregate(pipeline)
			.with_type::<super::Waiting>()
			.session(&mut self.session)
			.await
			.map_err(fault)?;
		let mut groups = vec![];
		while let Some(row) = cursor.next(&mut self.session).await {
			groups.push(row.map_err(fault)?);
		}
		Ok(groups)
	}

	pub async fn first_by(
		&mut self,
		name: &str,
		field: &'static str,
		query: &Query,
	) -> Result<Vec<(String, i64)>, Fault> {
		let (limit, field) = (query.limit.map_or(0, |n| n as i64), format!("i.{field}"));
		let table = self.table(name);
		let find = table.find(filter(query)).projection(doc! { "_id": 1, &field: 1 });
		let find = find.sort(doc! { &field: 1, "_id": 1 }).limit(limit);
		let mut cursor = find.session(&mut self.session).await.map_err(fault)?;
		let mut found = Vec::new();
		while let Some(row) = cursor.next(&mut self.session).await {
			let row = row.map_err(fault)?;
			let number = row.get_document("i").ok().and_then(|i| smallest(i.get(&field[2..])?));
			// One that says no number must not hide the others. Whoever acts on it reads all of it.
			found.push((row.get_str("_id").map_err(Fault::internal)?.to_owned(), number.unwrap_or(0)));
		}
		found.sort_by_key(|(_, number)| *number);
		Ok(found)
	}

	pub(super) async fn find(&mut self, name: &str, query: &Query) -> Result<Found, Fault> {
		let Some(most) = query.bytes else {
			let mut cursor = self.search(name, query, body(), query.batch_size).await?;
			let mut rows = Vec::new();
			while let Some(row) = cursor.next(&mut self.session).await {
				rows.push(self.read(name, row.map_err(fault)?)?);
			}
			return Ok(Found { rows, end: None });
		};
		let size = body_size();
		let small = |body: &str| doc! { "$cond": [{ "$lte": [&size, SMALL] }, body, "$$REMOVE"] };
		let bodies = doc! { "k": 1, "s": small("$s"), "b": small("$b"), "size": &size };
		let mut cursor = self.search(name, query, bodies, Some(AT_ONCE)).await?;
		let (mut rows, mut large, mut bytes, mut end) = (Vec::new(), BTreeSet::new(), 0, None);
		while let Some(row) = cursor.next(&mut self.session).await {
			let row = row.map_err(fault)?;
			let size = row.get_i32("size").map_err(Fault::internal)?;
			bytes += size as usize;
			if size > SMALL {
				let key = row.get_str("_id").map_err(Fault::internal)?;
				large.insert(key.to_owned());
				rows.push((key.to_owned(), None));
			} else {
				let (key, body) = self.read(name, row)?;
				rows.push((key, Some(body)));
			}
			if bytes >= most {
				end = rows.last().map(|(key, _)| key.clone());
				break;
			}
		}
		drop(cursor);
		let mut bodies = BTreeMap::new();
		if !large.is_empty() {
			// The whole question again, because one of them may have changed if this is no transaction.
			let query = Query { limit: None, ..query.clone() }.among(large);
			let mut cursor = self.search(name, &query, body(), None).await?;
			while let Some(row) = cursor.next(&mut self.session).await {
				bodies.extend([self.read(name, row.map_err(fault)?)?]);
			}
		}
		let with_body = |(key, body): (String, Option<String>)| {
			let body = body.or_else(|| bodies.remove(&key))?;
			Some((key, body))
		};
		Ok(Found { rows: rows.into_iter().filter_map(with_body).collect(), end })
	}

	async fn search(
		&mut self,
		name: &str,
		query: &Query,
		wanted: Document,
		at_once: Option<u32>,
	) -> Result<SessionCursor<Document>, Fault> {
		let limit = query.limit.map_or(0, |n| n as i64);
		let table = self.table(name);
		let find = table.find(filter(query)).projection(wanted).limit(limit);
		let find = find.sort(doc! { "_id": if query.newest { -1 } else { 1 } });
		// MongoDB expects a signed batch size even when the deployment has no limit.
		let find = if let Some(at_once) = at_once { find.batch_size(at_once.min(i32::MAX as u32)) } else { find };
		find.session(&mut self.session).await.map_err(fault)
	}

	fn read(&self, name: &str, row: Document) -> Result<(String, String), Fault> {
		let key = row.get_str("_id").map_err(Fault::internal)?.to_owned();
		let body = match row.get_binary_generic("s") {
			Ok(sealed) => self.ring.open_body(name, &key, row.get_str("k").map_err(Fault::internal)?, sealed)?,
			Err(_) => row.get_str("b").map_err(Fault::internal)?.to_owned(),
		};
		Ok((key, body))
	}

	/// The database looks at `limit` documents at most, however few there are to name.
	pub async fn sealed_otherwise(
		&mut self,
		name: &str,
		keys: &[String],
		after: Option<&str>,
		limit: usize,
	) -> Result<(Vec<String>, Option<String>), Fault> {
		let filter = after.map_or_else(|| doc! {}, |after| doc! { "_id": { "$gt": after } });
		let table = self.table(name);
		let find = table.find(filter).projection(doc! { "k": 1 }).sort(doc! { "_id": 1 }).limit(limit as i64);
		let mut cursor = find.session(&mut self.session).await.map_err(fault)?;
		let (mut others, mut last, mut seen) = (vec![], None, 0);
		while let Some(found) = cursor.next(&mut self.session).await {
			let row = found.map_err(fault)?;
			let key = row.get_str("_id").map_err(Fault::internal)?.to_owned();
			if row.get_str("k").map_or(true, |id| !keys.iter().any(|key| key == id)) {
				others.push(key.clone());
			}
			(last, seen) = (Some(key), seen + 1);
		}
		Ok((others, last.filter(|_| seen == limit)))
	}

	/// The next commit that writes the document removes the field again.
	/// When the answer to a commit is lost, the commit is asked for again, which cannot do it twice. If
	/// that also fails, the caller runs the whole transaction again and finds what the first one left.
	///
	/// The driver does not give up a transaction that is dropped once its commit has begun, even if the
	/// commit was never sent. So this runs to its end also when nobody waits for it any more.
	pub(super) async fn commit(self, written: Tables, done: impl FnOnce(bool) + Send + 'static) -> Result<(), Fault> {
		own_task(async move {
			let result = self.send(written).await;
			done(result.is_ok());
			result
		})
		.await
	}

	pub(super) async fn write(&mut self, tables: impl Iterator<Item = (&str, &Table)>) -> Result<(), Fault> {
		let mut writes: Vec<WriteModel> = Vec::new();
		for (name, table) in tables {
			let namespace = self.table(name).namespace();
			for (key, change) in table {
				writes.push(match change {
					Change::Put(row) => {
						let sealed = if row.plain { None } else { self.ring.seal_body(name, key, &row.body)? };
						let write = ReplaceOneModel::builder().namespace(namespace.clone());
						let write = write.filter(doc! { "_id": key }).replacement(stored(key, row, sealed));
						write.upsert(true).build().into()
					}
					Change::Delete => {
						let delete = DeleteOneModel::builder().namespace(namespace.clone());
						delete.filter(doc! { "_id": key }).build().into()
					}
					Change::Sent(_) => continue,
				});
			}
		}
		if !writes.is_empty() {
			self.client.bulk_write(writes).session(&mut self.session).await.map_err(fault)?;
		}
		Ok(())
	}

	async fn send(mut self, written: Tables) -> Result<(), Fault> {
		self.write(written.iter().map(|(name, table)| (*name, table))).await?;
		drop(written);
		for _ in 1..COMMIT_TRIES {
			match self.session.commit_transaction().await {
				Err(error) if error.contains_label(UNKNOWN_TRANSACTION_COMMIT_RESULT) => {}
				other => return other.map_err(fault),
			}
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
		self.session.commit_transaction().await.map_err(|error| {
			if error.contains_label(UNKNOWN_TRANSACTION_COMMIT_RESULT) { Fault::Conflict } else { fault(error) }
		})
	}
}

fn texts(value: &Bson) -> Vec<String> {
	match value {
		Bson::Array(values) => values.iter().flat_map(texts).collect(),
		value => value.as_str().map(str::to_owned).into_iter().collect(),
	}
}

/// A field with several values counts by its smallest number, as in the order of the database.
fn smallest(value: &Bson) -> Option<i64> {
	match value {
		Bson::Array(values) => values.iter().filter_map(smallest).min(),
		value => value.as_i64(),
	}
}

fn filter(query: &Query) -> Document {
	let mut every = Vec::new();
	for term in &query.terms {
		every.push(match term {
			Term::Is(field, value) => doc! { format!("i.{field}"): bson(value) },
			Term::AtMost(field, most) => doc! { format!("i.{field}"): { "$lte": *most } },
			Term::Between(field, from, to) => doc! { format!("i.{field}"): { "$gte": *from, "$lte": *to } },
			Term::OneOf(field, values) => {
				doc! { format!("i.{field}"): { "$in": values.iter().map(bson).collect::<Vec<_>>() } }
			}
			Term::Either(fields) => {
				let any = fields.iter().map(|(field, value)| doc! { format!("i.{field}"): bson(value) });
				doc! { "$or": any.collect::<Vec<_>>() }
			}
			Term::Without(field) => doc! { format!("i.{field}"): Bson::Null },
			Term::Before(field, first) => {
				let older = (1..*first).map(Bson::Int64);
				doc! { format!("i.{field}"): { "$in": std::iter::once(Bson::Null).chain(older).collect::<Vec<_>>() } }
			}
		});
	}
	if let Some(after) = &query.after_key {
		every.push(doc! { "_id": { (if query.newest { "$lt" } else { "$gt" }): after } });
	}
	if let Some(keys) = &query.keys {
		every.push(doc! { "_id": { "$in": keys.iter().map(String::as_str).collect::<Vec<_>>() } });
	}
	if let Some(prefix) = &query.prefix {
		every.push(doc! { "_id": { "$gte": prefix, "$lte": format!("{prefix}{}", char::MAX) } });
	}
	if every.is_empty() {
		doc! {}
	} else {
		doc! { "$and": every }
	}
}

fn bson(value: &Scalar) -> Bson {
	match value {
		Scalar::Int(number) => Bson::Int64(*number),
		Scalar::Text(text) => Bson::String(text.clone()),
		Scalar::Time(milliseconds) => Bson::DateTime(DateTime::from_millis(*milliseconds)),
	}
}

fn stored(key: &str, row: &Row, sealed: Option<(String, Vec<u8>)>) -> Document {
	let mut fields = Document::new();
	for (field, value) in &row.index {
		match fields.get_mut(field) {
			Some(Bson::Array(values)) => values.push(bson(value)),
			Some(one) => *one = Bson::Array(vec![one.clone(), bson(value)]),
			None => {
				fields.insert(*field, bson(value));
			}
		}
	}
	match sealed {
		Some((id, bytes)) => {
			doc! { "_id": key, "i": fields, "k": id, "s": Binary { subtype: BinarySubtype::Generic, bytes } }
		}
		None => doc! { "_id": key, "i": fields, "b": &row.body },
	}
}

fn body_size() -> Document {
	doc! { "$binarySize": { "$ifNull": ["$s", "$b"] } }
}

/// The body, as it is or as the data key `k` sealed it.
fn body() -> Document {
	doc! { "b": 1, "k": 1, "s": 1 }
}

fn fault(error: Error) -> Fault {
	let duplicate = match &*error.kind {
		ErrorKind::Write(WriteFailure::WriteError(error)) => error.code == DUPLICATE_KEY,
		ErrorKind::Command(error) => error.code == DUPLICATE_KEY,
		ErrorKind::BulkWrite(error) => error.write_errors.values().any(|e| e.code == DUPLICATE_KEY),
		_ => false,
	};
	match &*error.kind {
		ErrorKind::ServerSelection { .. } | ErrorKind::Io(_) | ErrorKind::ConnectionPoolCleared { .. } => {
			tracing::debug!(error = kind(&error), "MongoDB does not answer");
			Fault::Unreachable
		}
		_ if duplicate || error.contains_label(TRANSIENT_TRANSACTION_ERROR) => Fault::Conflict,
		_ => Fault::Internal(format!("MongoDB: {}", kind(&error))),
	}
}

/// What went wrong, without the server's own message. That one can quote a stored value.
fn kind(error: &Error) -> String {
	let with = |name: &str, code: &dyn Display| format!("{name} {code}");
	match &*error.kind {
		ErrorKind::Command(error) => with(&error.code_name, &error.code),
		ErrorKind::Write(WriteFailure::WriteError(error)) => with("write error", &error.code),
		ErrorKind::Write(WriteFailure::WriteConcernError(error)) => with(&error.code_name, &error.code),
		ErrorKind::Authentication { .. } => "sign-in failed".into(),
		ErrorKind::ServerSelection { .. } => "no server answers".into(),
		ErrorKind::Io(error) => with("network", &error.kind()),
		ErrorKind::InvalidTlsConfig { .. } => "the TLS settings are not valid".into(),
		_ => "an unexpected error".into(),
	}
}

#[cfg(test)]
mod tests {
	use std::future::pending;

	use tokio::runtime::Runtime;

	use super::*;

	/// A replica that ends can cut off a commit. Its log must not call that a fault of Guild.
	#[test]
	fn work_that_the_end_of_the_process_cuts_off_is_no_fault() {
		let (ends, stays) = (Runtime::new().unwrap(), Runtime::new().unwrap());
		let work = {
			let _here = ends.enter();
			own_task(pending::<Result<(), Fault>>())
		};
		ends.shutdown_background();
		assert!(matches!(stays.block_on(work), Err(Fault::Unreachable)));

		let broken = async { own_task(async { panic!("a mistake in the code") as Result<(), Fault> }).await };
		assert!(matches!(stays.block_on(broken), Err(Fault::Internal(_))));
	}
}
