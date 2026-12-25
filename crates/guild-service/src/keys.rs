//! Encryption at rest. A data key seals the values. A key provider wraps the data key, which is stored
//! wrapped and held in memory only. So a value costs no call to the provider.
//!
//! A sealed value is `v2.<data key>.<nonce>.<body>`. It opens only in the record and field for which it
//! was sealed. Older versions sealed with a master key itself, as `<version>.<nonce>.<body>`.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use aes_gcm::{
	Aes256Gcm, KeyInit,
	aead::{Aead, Generate, Nonce, Payload},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::sync::{Mutex, watch};
use zeroize::Zeroizing;

use crate::{
	app::Shared,
	background::{in_time, report},
	docs::{DataKeyDoc, ReplayDoc, RuntimeDoc, SEALED, SealingDoc, SessionDoc, TriggerDoc, WorkspaceDoc},
	fault::{Fault, unavailable},
	kms::{KeyFault, KeyProvider, Local, RawKey},
	ring::{Bodies, DataKey, Ring, place},
	store::{Doc, Query, Store, Tx},
	vault::{Vault, random},
};

const FORMAT: &str = "v2";
/// Stands in the field `sealed` for the older format. A document that an older version wrote has no
/// such field.
pub const OLD_FORMAT: &str = "old";
const LIFE_MS: i64 = 30 * 86_400_000;
/// Every replica has the new key long before it is used, also if the provider is away just then.
const NOTICE_MS: i64 = 10 * 60_000;
const LOOK: Duration = Duration::from_secs(15);
const LOOK_AT_START: Duration = Duration::from_secs(1);
const AT_ONCE: usize = 25;
const TRIES: u32 = 5;

/// A document with sealed values. Its kind, its key and these names are bound to each value.
pub trait Sealed: Doc {
	const FIELD: &'static str;
	const PURPOSE: &'static str;

	fn sealed(&mut self) -> Vec<&mut String>;
}

/// The data key of a sealed value.
pub fn data_key(sealed: &str) -> &str {
	let mut parts = sealed.split('.');
	match (parts.next(), parts.next(), parts.nth(1)) {
		(Some(FORMAT), Some(id), Some(_)) => id,
		_ => OLD_FORMAT,
	}
}

fn value<D: Sealed>(id: &str, record: &str) -> Vec<u8> {
	place(&[FORMAT, id, D::NAME, record, D::FIELD, D::PURPOSE])
}

pub struct Keys {
	/// Wraps new data keys.
	current: Box<dyn KeyProvider>,
	/// These only unwrap.
	others: Vec<Box<dyn KeyProvider>>,
	/// Opens the older format, and seals in it as long as there is no data key.
	master: Option<Vault>,
	/// Whether every replica can use the current provider, so that it may take over.
	take_over: bool,
	/// Whether every replica can open sealed documents, so that they may be written.
	seal_bodies: bool,
	ring: Arc<Ring>,
	/// Why this replica cannot seal yet.
	waits_for: watch::Sender<Option<&'static str>>,
	loading: Mutex<()>,
}

enum Trouble {
	Key(KeyFault),
	NoMasterKey,
	Store(Fault),
}

impl From<Fault> for Trouble {
	fn from(fault: Fault) -> Self {
		Self::Store(fault)
	}
}

impl From<KeyFault> for Trouble {
	fn from(fault: KeyFault) -> Self {
		Self::Key(fault)
	}
}

impl Trouble {
	fn reason(&self) -> &'static str {
		match self {
			Self::Key(fault) => fault.reason(),
			Self::NoMasterKey => "some values open only with GUILD_MASTER_KEYS, which is not set",
			Self::Store(_) => "the database did not give the data keys",
		}
	}
}

/// What to do about the next data key.
#[derive(Debug, PartialEq, Eq)]
enum Next {
	Nothing,
	Make {
		starts_ms: i64,
	},
	/// The current provider has made none yet. Another one goes on until it may take over.
	Wait,
}

/// `stored` is in the order of the ids.
fn next(stored: &[DataKeyDoc], current: &str, take_over: bool, at_once: bool, now: i64) -> Next {
	match stored.last() {
		None if at_once => Next::Make { starts_ms: now },
		None if take_over => Next::Make { starts_ms: now + NOTICE_MS },
		None => Next::Wait,
		Some(newest) if newest.starts_ms > now => Next::Nothing,
		Some(newest) if newest.origin != current && !take_over => Next::Wait,
		Some(newest) if newest.origin == current && now - newest.created_ms < LIFE_MS => Next::Nothing,
		Some(_) => Next::Make { starts_ms: now + NOTICE_MS },
	}
}

fn now_ms() -> i64 {
	jiff::Timestamp::now().as_millisecond()
}

fn bound(id: &str) -> String {
	format!("guild data key {id}")
}

impl Keys {
	/// Without a master key, values of the older format do not open.
	pub fn new(
		current: Box<dyn KeyProvider>,
		others: Vec<Box<dyn KeyProvider>>,
		master: Option<Vault>,
		take_over: bool,
		seal_bodies: bool,
		ring: Arc<Ring>,
	) -> Self {
		let waits_for = watch::Sender::new(Some("the data keys are not loaded yet"));
		Self { current, others, master, take_over, seal_bodies, ring, waits_for, loading: Mutex::default() }
	}

	/// One key from the settings, for a mock.
	pub fn local(key: &[u8; 32], seal_bodies: bool, ring: Arc<Ring>) -> Self {
		Self::new(Box::new(Local::new(key)), vec![], Some(Vault::new("mock", key)), true, seal_bodies, ring)
	}

	pub fn waits_for(&self) -> Option<&'static str> {
		*self.waits_for.borrow()
	}

	pub async fn ready(&self) {
		let _ = self.waits_for.subscribe().wait_for(Option::is_none).await;
	}

	pub fn seal<D: Sealed>(&self, record: &str, text: &str) -> Result<String, Fault> {
		let Some((id, key)) = self.ring.sealing() else {
			let master = self.master.as_ref().filter(|_| self.waits_for().is_none());
			return master.ok_or_else(|| unavailable("The encryption keys are not loaded."))?.seal(text);
		};
		let nonce = Nonce::<Aes256Gcm>::generate();
		let payload = Payload { msg: text.as_bytes(), aad: &value::<D>(&id, record) };
		let sealed = key.cipher.encrypt(&nonce, payload).map_err(Fault::internal)?;
		Ok(format!("{FORMAT}.{id}.{}.{}", STANDARD.encode(nonce), STANDARD.encode(sealed)))
	}

	pub async fn open<D: Sealed>(&self, store: &Store, record: &str, sealed: &str) -> Result<String, Fault> {
		let broken = || Fault::Internal("a sealed value cannot be opened".into());
		let id = data_key(sealed);
		if id == OLD_FORMAT {
			return self.master.as_ref().ok_or_else(broken)?.open(sealed);
		}
		let known = self.ring.keys().get(id).cloned();
		let key = match known {
			Some(key) => key,
			None => {
				let loaded = self.load(store).await;
				loaded.map_err(|_| unavailable("The key of a stored value cannot be loaded now."))?;
				self.ring.keys().get(id).cloned().ok_or_else(broken)?
			}
		};
		let mut parts = sealed.split('.').skip(2).map(|part| STANDARD.decode(part).ok());
		let (Some(Some(nonce)), Some(Some(body)), None) = (parts.next(), parts.next(), parts.next()) else {
			return Err(broken());
		};
		let nonce: [u8; 12] = nonce.try_into().map_err(|_| broken())?;
		let payload = Payload { msg: &body, aad: &value::<D>(id, record) };
		let text = key.cipher.decrypt(&nonce.into(), payload).map_err(|_| broken())?;
		String::from_utf8(text).map_err(|_| broken())
	}

	/// Loads what is stored, and makes the next data key if it is time. A replica that has its keys goes
	/// on with them if this fails.
	pub async fn load(&self, store: &Store) -> Result<(), &'static str> {
		let _one = self.loading.lock().await;
		let mut tries = 1;
		let trouble = loop {
			match self.try_load(store).await {
				Ok(true) => {
					self.waits_for.send_if_modified(|waits_for| waits_for.take().is_some());
					return Ok(());
				}
				// Another replica was first. The next round reads what it stored.
				Ok(false) | Err(Trouble::Store(Fault::Conflict)) if tries < TRIES => tries += 1,
				Ok(false) => break Trouble::Store(Fault::Conflict),
				Err(trouble) => break trouble,
			}
		};
		let reason = trouble.reason();
		self.waits_for.send_if_modified(|waits_for| {
			let news = waits_for.is_some_and(|before| before != reason);
			if news {
				*waits_for = Some(reason);
			}
			news
		});
		Err(reason)
	}

	fn provider(&self, id: &str) -> Result<&dyn KeyProvider, KeyFault> {
		let mut all = std::iter::once(&self.current).chain(&self.others);
		all.find(|provider| provider.id() == id).map(|provider| &**provider).ok_or(KeyFault::Unknown)
	}

	/// Returns false if it stored something, which counts only after it was read again.
	async fn try_load(&self, store: &Store) -> Result<bool, Trouble> {
		let mut tx = store.begin().await?;
		let stored: Vec<DataKeyDoc> = tx.find(Query::default()).await?;
		let sealing: Option<SealingDoc> = tx.get(SealingDoc::KEY).await?;
		let starting = self.waits_for().is_some();
		let old = if stored.is_empty() || starting { Leftovers::old_format(&mut tx).await? } else { 0 };
		// Replicas of an older version may run on a database that is not new, and they read the older format only.
		let new = stored.is_empty() && is_new(&mut tx).await?;
		let at_once = stored.is_empty() && old == 0 && (self.master.is_none() || new);
		// It wrote nothing, but only the commit says that most members have what it read. A key that the
		// primary alone has can still be lost, and then nothing that it sealed ever opens again.
		tx.commit().await?;
		if starting && old > 0 && self.master.is_none() {
			return Err(Trouble::NoMasterKey);
		}
		for doc in &stored {
			let same = |key: &Arc<DataKey>| key.created_ms == doc.created_ms;
			let known = self.ring.keys().get(&doc.id).filter(|key| same(key)).cloned();
			let cipher = match known {
				Some(key) if key.starts_ms == doc.starts_ms => continue,
				Some(key) => key.cipher.clone(),
				None => {
					let wrapped = STANDARD.decode(&doc.wrapped).map_err(|_| KeyFault::Damaged)?;
					let raw = self.provider(&doc.by)?.unwrap(&wrapped, &bound(&doc.id)).await?;
					Aes256Gcm::new((&*raw).into())
				}
			};
			let (created_ms, starts_ms, origin) = (doc.created_ms, doc.starts_ms, doc.origin.clone());
			self.ring.insert(doc.id.clone(), DataKey { cipher, created_ms, starts_ms, origin });
		}
		self.ring.retain(|id| stored.iter().any(|doc| doc.id == id));
		self.ring.set_bodies(sealing.as_ref().map_or(Bodies::Plain, |doc| Bodies::SealedFrom(doc.starts_ms)));

		let now = now_ms();
		match next(&stored, self.current.id(), self.take_over, at_once, now) {
			Next::Make { starts_ms } => {
				let number = stored.last().map_or(0, |doc| doc.id.parse::<u32>().unwrap_or(0)) + 1;
				let id = format!("{number:06}");
				let raw = RawKey::new(random());
				let doc = self.wrap(id, &raw, now, starts_ms).await?;
				let mut tx = store.begin().await?;
				if tx.get::<DataKeyDoc>(&doc.id).await?.is_some() {
					return Ok(false);
				}
				tx.put(&doc).await?;
				if new {
					let complete_for = Some(self.current.id().to_owned());
					tx.put(&SealingDoc { starts_ms, complete_for }).await?;
				}
				tx.commit().await?;
				tracing::info!(data_key = doc.id, "made a data key");
				return Ok(false);
			}
			// A mistake in the settings of the next provider must show before anything depends on it.
			Next::Wait if starting => {
				let raw = RawKey::new(random());
				let doc = self.wrap("test".into(), &raw, now, now).await?;
				let wrapped = STANDARD.decode(&doc.wrapped).map_err(|_| KeyFault::Damaged)?;
				if self.current.unwrap(&wrapped, &bound(&doc.id)).await? != raw {
					return Err(KeyFault::Damaged.into());
				}
			}
			Next::Wait | Next::Nothing => {}
		}
		let took_over = self.ring.sealing().is_some_and(|(_, key)| key.origin == self.current.id());
		if took_over {
			self.wrap_again(store, &stored).await?;
		}
		if self.seal_bodies && sealing.is_none() && self.ring.sealing().is_some() {
			let mut tx = store.begin().await?;
			tx.put(&SealingDoc { starts_ms: now + NOTICE_MS, complete_for: None }).await?;
			tx.commit().await?;
			tracing::info!("whole documents will be sealed in 10 minutes");
			return Ok(false);
		}
		Ok(true)
	}

	async fn wrap(&self, id: String, raw: &RawKey, created_ms: i64, starts_ms: i64) -> Result<DataKeyDoc, KeyFault> {
		let wrapped = STANDARD.encode(self.current.wrap(raw, &bound(&id)).await?);
		let by = self.current.id().to_owned();
		Ok(DataKeyDoc { id, created_ms, starts_ms, origin: by.clone(), by, wrapped })
	}

	/// Older data keys must open without the older provider before that one can go.
	async fn wrap_again(&self, store: &Store, stored: &[DataKeyDoc]) -> Result<(), Trouble> {
		for doc in stored.iter().filter(|doc| doc.by != self.current.id()) {
			let wrapped = STANDARD.decode(&doc.wrapped).map_err(|_| KeyFault::Damaged)?;
			let raw = self.provider(&doc.by)?.unwrap(&wrapped, &bound(&doc.id)).await?;
			let again = self.wrap(doc.id.clone(), &raw, doc.created_ms, doc.starts_ms).await?;
			let mut tx = store.begin().await?;
			if tx.get::<DataKeyDoc>(&doc.id).await?.is_some_and(|now| now.by == doc.by) {
				tx.put(&DataKeyDoc { origin: doc.origin.clone(), ..again }).await?;
				tx.commit().await?;
			}
		}
		Ok(())
	}
}

/// Every other document belongs to one of these.
async fn is_new(tx: &mut Tx) -> Result<bool, Fault> {
	let one = || Query::default().limit(1);
	Ok(tx.find::<WorkspaceDoc>(one()).await?.is_empty()
		&& tx.find::<RuntimeDoc>(one()).await?.is_empty()
		&& tx.find::<ReplayDoc>(one()).await?.is_empty())
}

/// How many documents with values that are sealed on their own match this.
async fn count_values(tx: &mut Tx, query: Query) -> Result<u64, Fault> {
	Ok(tx.count::<RuntimeDoc>(query.clone()).await?
		+ tx.count::<ReplayDoc>(query.clone()).await?
		+ tx.count::<TriggerDoc>(query.clone()).await?
		+ tx.count::<SessionDoc>(query).await?)
}

/// What still needs a key other than the current one.
#[derive(Debug)]
pub struct Leftovers {
	/// Values that a master key sealed itself.
	pub old_format: u64,
	/// Values under data keys that another provider made.
	pub values: u64,
	/// Data keys that another provider wrapped.
	pub data_keys: u64,
	pub documents: Documents,
}

/// How the documents that can hold text are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Documents {
	Plain,
	/// Some may be as they are, or under data keys that another provider made.
	Mixed,
	Sealed,
}

impl Leftovers {
	/// Only the current key is needed.
	pub fn is_clean(&self) -> bool {
		self.old_format + self.values + self.data_keys == 0 && self.documents != Documents::Mixed
	}

	/// Counts in every kind of document that seals values of its own.
	async fn old_format(tx: &mut Tx) -> Result<u64, Fault> {
		let mut count = 0;
		for query in [Query::default().without(SEALED), Query::default().is(SEALED, OLD_FORMAT)] {
			count += count_values(tx, query).await?;
		}
		Ok(count)
	}

	async fn read(tx: &mut Tx, current: &str) -> Result<Self, Fault> {
		let stored: Vec<DataKeyDoc> = tx.find(Query::default()).await?;
		let foreign = stored.iter().filter(|doc| doc.origin != current).map(|doc| doc.id.clone());
		let values = Query::default().one_of(SEALED, foreign);
		Ok(Self {
			old_format: Self::old_format(tx).await?,
			values: count_values(tx, values).await?,
			data_keys: stored.iter().filter(|doc| doc.by != current).count() as u64,
			documents: match tx.get::<SealingDoc>(SealingDoc::KEY).await? {
				None => Documents::Plain,
				Some(doc) if doc.complete_for.as_deref() == Some(current) => Documents::Sealed,
				Some(_) => Documents::Mixed,
			},
		})
	}
}

impl Keys {
	pub async fn leftovers(&self, store: &Store) -> Result<Leftovers, &'static str> {
		let read = async {
			let mut tx = store.begin().await?;
			let left = Leftovers::read(&mut tx, self.current.id()).await?;
			// Whoever hears that an older key can go removes it, so this must not be undone either.
			tx.commit().await?;
			Ok(left)
		};
		read.await.map_err(|_: Fault| "the database does not answer")
	}
}

/// Keeps the data keys, and seals again what the current provider did not.
pub async fn watch(app: Shared) {
	let mut draining = app.draining.subscribe();
	let mut said = None;
	let mut clean = false;
	let mut warned = false;
	loop {
		let loaded = app.keys.load(&app.store).await;
		if said != loaded.err() {
			match loaded {
				Ok(()) => tracing::info!("the data keys are loaded"),
				Err(reason) => tracing::warn!(reason, "the data keys cannot be loaded"),
			}
			said = loaded.err();
		}
		if loaded.is_ok() {
			if app.keys.ring.bodies() == Bodies::Plain && !std::mem::replace(&mut warned, true) {
				tracing::warn!("work, messages and names are stored as plain text. GUILD_SEAL_TEXT changes that");
			}
			report("sealing again", seal_again(&app, &mut clean).await);
		}
		let wait = if app.keys.waits_for().is_some() { LOOK_AT_START } else { LOOK };
		tokio::select! {
			() = tokio::time::sleep(wait) => {}
			() = async { let _ = draining.wait_for(|on| *on).await; } => return,
		}
	}
}

async fn seal_again(app: &Shared, clean: &mut bool) -> Result<(), Fault> {
	let current = app.keys.current.id();
	let needed = metrics::gauge!("guild_older_keys_needed");
	if app.keys.ring.sealing().is_none_or(|(_, key)| key.origin != current) {
		needed.set(1.0);
		return Ok(());
	}
	let left = in_time(async { Leftovers::read(&mut app.store.begin().await?, current).await }).await?;
	if left.is_clean() {
		if !std::mem::replace(clean, true) {
			tracing::info!("no stored value needs an older key");
		}
	} else {
		*clean = false;
		let foreign =
			app.keys.ring.keys().iter().filter(|(_, key)| key.origin != current).map(|(id, _)| id.clone()).collect();
		all::<RuntimeDoc>(app, &foreign).await?;
		all::<ReplayDoc>(app, &foreign).await?;
		all::<TriggerDoc>(app, &foreign).await?;
		all::<SessionDoc>(app, &foreign).await?;
		bodies(app).await?;
	}
	needed.set(if *clean { 0.0 } else { 1.0 });
	Ok(())
}

async fn bodies(app: &Shared) -> Result<(), Fault> {
	let current = app.keys.current.id();
	if !matches!(app.keys.ring.bodies(), Bodies::SealedFrom(start) if start <= now_ms()) {
		return Ok(());
	}
	let (own, since) = {
		let keys = app.keys.ring.keys();
		let own = keys.iter().filter(|(_, key)| key.origin == current).map(|(id, _)| id.clone()).collect::<Vec<_>>();
		// Another provider can have come and gone between two keys of this one.
		let since = keys.values().rev().take_while(|key| key.origin == current).map(|key| key.starts_ms).min();
		(own, since)
	};
	let Some(since) = since else { return Ok(()) };
	crate::bodies::seal_all(app, current, own, since).await?;
	Ok(())
}

async fn all<D: Sealed>(app: &Shared, foreign: &BTreeSet<String>) -> Result<(), Fault> {
	let older = Query::default().one_of(SEALED, foreign.iter().map(String::as_str).chain([OLD_FORMAT]));
	for query in [Query::default().without(SEALED), older] {
		let mut after = None;
		while let Some(last) = in_time(some::<D>(app, query.clone().after(after.take()))).await? {
			after = Some(last);
		}
	}
	Ok(())
}

/// Seals a few documents again in one transaction, so a crash leaves each as it was or done. Returns the
/// last one. If someone changes one meanwhile, the commit fails and the next look finds what is left.
async fn some<D: Sealed>(app: &Shared, query: Query) -> Result<Option<String>, Fault> {
	let mut tx = app.store.begin().await?;
	let mut found: Vec<D> = tx.find(query.limit(AT_ONCE)).await?;
	let mut count = 0;
	for doc in &mut found {
		let record = doc.key();
		let mut opened = vec![];
		for sealed in doc.sealed() {
			opened.push(app.keys.open::<D>(&app.store, &record, sealed).await.map(Zeroizing::new));
		}
		// One that does not open stays as it is and counts as left over.
		let Ok(texts) = opened.into_iter().collect::<Result<Vec<_>, _>>() else {
			tracing::error!(kind = D::NAME, record, "a sealed value cannot be opened");
			continue;
		};
		for (sealed, text) in doc.sealed().into_iter().zip(texts) {
			*sealed = app.keys.seal::<D>(&record, &text)?;
		}
		tx.put(doc).await?;
		count += 1;
	}
	if count > 0 {
		tx.commit().await?;
		tracing::info!(kind = D::NAME, count, "sealed values again");
	}
	Ok(found.last().map(Doc::key))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn doc(id: &str, origin: &str, created_ms: i64, starts_ms: i64) -> DataKeyDoc {
		let origin = origin.to_owned();
		DataKeyDoc { id: id.into(), created_ms, starts_ms, by: origin.clone(), origin, wrapped: String::new() }
	}

	#[test]
	fn a_provider_takes_over_only_when_told_or_when_nothing_is_stored() {
		let soon = Next::Make { starts_ms: 5 + NOTICE_MS };
		assert_eq!(next(&[], "a", false, true, 5), Next::Make { starts_ms: 5 });
		assert_eq!(next(&[], "a", false, false, 5), Next::Wait);
		assert_eq!(next(&[], "a", true, false, 5), soon);
		let other = [doc("1", "b", 0, 0)];
		assert_eq!(next(&other, "a", false, false, 5), Next::Wait);
		assert_eq!(next(&other, "a", false, false, LIFE_MS), Next::Wait);
		assert_eq!(next(&other, "a", true, false, 5), soon);
	}

	#[test]
	fn a_key_gets_a_successor_after_its_life_and_only_one() {
		let old = doc("1", "a", 0, 0);
		assert_eq!(next(std::slice::from_ref(&old), "a", true, false, LIFE_MS - 1), Next::Nothing);
		assert_eq!(
			next(std::slice::from_ref(&old), "a", false, false, LIFE_MS),
			Next::Make { starts_ms: LIFE_MS + NOTICE_MS }
		);
		let new = doc("2", "a", LIFE_MS, LIFE_MS + NOTICE_MS);
		assert_eq!(next(&[old.clone(), new.clone()], "a", true, false, LIFE_MS + 1), Next::Nothing);
		assert_eq!(next(&[old, new], "b", true, false, LIFE_MS + 1), Next::Nothing, "providers cannot race");
	}

	#[tokio::test]
	async fn a_value_opens_only_where_it_was_sealed() {
		let (master, store) = (random(), Store::memory());
		let keys = Keys::local(&master, false, Arc::default());
		assert!(keys.seal::<ReplayDoc>("a", "text").is_err(), "it sealed before the keys were loaded");
		keys.load(&store).await.unwrap();
		let sealed = keys.seal::<ReplayDoc>("a", "text").unwrap();
		assert_eq!(data_key(&sealed), "000001");
		assert_eq!(keys.open::<ReplayDoc>(&store, "a", &sealed).await.unwrap(), "text");
		assert!(keys.open::<ReplayDoc>(&store, "b", &sealed).await.is_err());
		assert!(keys.open::<RuntimeDoc>(&store, "a", &sealed).await.is_err());
		assert!(keys.open::<ReplayDoc>(&store, "a", &sealed.replace("v2.000001", "v2.000002")).await.is_err());
		assert!(keys.open::<ReplayDoc>(&store, "a", &format!("{sealed}.")).await.is_err());

		// Another replica finds the same key. One with another key does not start.
		let other = Keys::local(&master, false, Arc::default());
		assert_eq!(other.open::<ReplayDoc>(&store, "a", &sealed).await.unwrap(), "text");
		let stranger = Keys::local(&random(), false, Arc::default());
		assert_eq!(stranger.load(&store).await, Err(KeyFault::Unknown.reason()));
		assert_eq!(stranger.waits_for(), Some(KeyFault::Unknown.reason()));
	}
}
