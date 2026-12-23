//! The authority. Every transaction reads one snapshot and commits to a majority.

use std::{fmt::Display, time::Duration};

use mongodb::{
	Client, ClientSession, Collection, Database, IndexModel,
	bson::{Bson, DateTime, Document, doc},
	error::{Error, ErrorKind, TRANSIENT_TRANSACTION_ERROR, UNKNOWN_TRANSACTION_COMMIT_RESULT, WriteFailure},
	options::{
		Acknowledgment, ClientOptions, IndexOptions, ReadConcern, ReadPreference, ReplaceOneModel, SelectionCriteria,
		WriteConcern,
	},
};

use super::{Query, Row, Scalar, Tables, Term};
use crate::{
	docs::{INDEX_VERSION, SEALED},
	fault::Fault,
};

const DUPLICATE_KEY: i32 = 11_000;
/// What version 8.0 answers as its protocol version.
const MONGODB_8: i32 = 25;
const FIND_SERVER: Duration = Duration::from_secs(5);
const COMMIT_TRIES: u32 = 5;

#[derive(Clone)]
pub struct Mongo {
	client: Client,
	data: Database,
}

pub struct MongoTx {
	client: Client,
	session: ClientSession,
	data: Database,
}

/// The fields that each collection is searched by. Terms that only narrow a search need no index.
const INDEXES: &[(&str, &[&str])] = &[
	("members", &["workspace", "id", "subject", INDEX_VERSION]),
	("runtimes", &["for", INDEX_VERSION, SEALED]),
	("replays", &[SEALED]),
	("connections", &["runtime", "deliver", "open", "retry", "stream"]),
	("agents", &["workspace", "runtime", "external", "owner"]),
	("departments", &["workspace", "name", "member"]),
	("projects", &["workspace", "name"]),
	("meters", &["sweep"]),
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
			"root",
			"blocker",
			"involved",
			"first",
			"wake",
			"due",
			INDEX_VERSION,
		],
	),
	("runs", &["item", "active_holder", "active_runtime", "lease"]),
	("asks", &["workspace", "item", "to", "line", "open_on", "open_to", "late", INDEX_VERSION]),
	("guidance", &["item", "line", "for_item", "for_agent"]),
	("comments", &["item"]),
	("inbox", &["for", "for_state", "ask"]),
	("watches", &["item"]),
	("artifacts", &["item"]),
	("history", &["item"]),
	("events", &["workspace"]),
	("audit", &["workspace", "outside"]),
	("identity_clears", &["unfinished", "recent"]),
];

impl Mongo {
	pub async fn connect(url: &str, database: Option<&str>) -> Result<Self, String> {
		// The driver's own message can repeat parts of the address, and the address holds a password.
		let mut options = ClientOptions::parse(url).await.map_err(|_| "the MongoDB address is not valid")?;
		options.app_name.get_or_insert_with(|| "guild".into());
		options.server_selection_timeout.get_or_insert(FIND_SERVER);
		let client = Client::with_options(options).map_err(|_| "the MongoDB options are not valid")?;
		let named = database.map(|name| client.database(name)).or_else(|| client.default_database());
		let data = named.ok_or("the MongoDB address names no database, and no setting does")?;
		let store = Self { client, data };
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
		let unique = IndexOptions::builder().unique(true).build();
		let prefix = IndexModel::builder().keys(doc! { "i.prefix": 1 }).options(unique).build();
		self.data.collection::<Document>("workspaces").create_index(prefix).await?;
		let expires = IndexOptions::builder().expire_after(Duration::ZERO).build();
		let expires = IndexModel::builder().keys(doc! { "i.expires": 1 }).options(expires).build();
		for name in ["replays", "identity_clears"] {
			self.data.collection::<Document>(name).create_index(expires.clone()).await?;
		}
		Ok(())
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
		Ok(MongoTx { client: self.client.clone(), session, data: self.data.clone() })
	}
}

impl MongoTx {
	fn table(&self, name: &str) -> Collection<Document> {
		self.data.collection(name)
	}

	pub async fn get(&mut self, name: &str, key: &str) -> Result<Option<String>, Fault> {
		let table = self.table(name);
		let found = table.find_one(doc! { "_id": key }).projection(doc! { "b": 1 }).session(&mut self.session).await;
		Ok(found.map_err(fault)?.map(read).transpose()?.map(|(_, body)| body))
	}

	pub async fn get_dated(&mut self, name: &str, key: &str) -> Result<Option<(String, i64)>, Fault> {
		let table = self.table(name);
		let found = table.find_one(doc! { "_id": key }).projection(doc! { "b": 1, "now": "$$NOW" });
		let Some(row) = found.session(&mut self.session).await.map_err(fault)? else { return Ok(None) };
		let now = row.get_datetime("now").map_err(Fault::internal)?.timestamp_millis();
		Ok(Some((read(row)?.1, now)))
	}

	pub async fn count(&mut self, name: &str, query: &Query) -> Result<u64, Fault> {
		self.table(name).count_documents(filter(query)).session(&mut self.session).await.map_err(fault)
	}

	pub async fn find(&mut self, name: &str, query: &Query) -> Result<Vec<(String, String)>, Fault> {
		let filter = filter(query);
		let limit = query.limit.map_or(0, |n| n as i64);
		let table = self.table(name);
		let find = table
			.find(filter)
			.projection(doc! { "b": 1 })
			.sort(doc! { "_id": if query.newest { -1 } else { 1 } })
			.limit(limit);
		let mut cursor = find.session(&mut self.session).await.map_err(fault)?;
		let mut rows = Vec::new();
		while let Some(found) = cursor.next(&mut self.session).await {
			rows.push(read(found.map_err(fault)?)?);
		}
		Ok(rows)
	}

	/// The next commit that writes the document removes the field again.
	pub async fn hold(&mut self, name: &str, key: &str) -> Result<(), Fault> {
		let table = self.table(name);
		let held = table.update_one(doc! { "_id": key }, doc! { "$inc": { "held": 1_i64 } });
		held.session(&mut self.session).await.map(|_| ()).map_err(fault)
	}

	/// When the answer to a commit is lost, the commit is asked for again, which cannot do it twice. If
	/// that also fails, the caller runs the whole transaction again and finds what the first one left.
	pub(super) async fn commit(mut self, written: Tables) -> Result<(), Fault> {
		let mut writes = Vec::new();
		for (name, table) in &written {
			let namespace = self.table(name).namespace();
			writes.extend(table.iter().map(|(key, row)| {
				let write = ReplaceOneModel::builder().namespace(namespace.clone());
				write.filter(doc! { "_id": key }).replacement(stored(key, row)).upsert(true).build()
			}));
		}
		if !writes.is_empty() {
			self.client.bulk_write(writes).session(&mut self.session).await.map_err(fault)?;
		}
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

fn filter(query: &Query) -> Document {
	let mut every = Vec::new();
	for term in &query.terms {
		every.push(match term {
			Term::Is(field, value) => doc! { format!("i.{field}"): bson(value) },
			Term::AtMost(field, most) => doc! { format!("i.{field}"): { "$lte": *most } },
			Term::OneOf(field, values) => {
				doc! { format!("i.{field}"): { "$in": values.iter().map(bson).collect::<Vec<_>>() } }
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

fn stored(key: &str, row: &Row) -> Document {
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
	doc! { "_id": key, "i": fields, "b": &row.body }
}

fn read(row: Document) -> Result<(String, String), Fault> {
	let text = |field| row.get_str(field).map(str::to_owned).map_err(Fault::internal);
	Ok((text("_id")?, text("b")?))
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
