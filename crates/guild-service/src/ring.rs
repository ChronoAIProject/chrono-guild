//! The data keys that a replica holds, and whether it seals whole documents with them.

use std::{
	collections::BTreeMap,
	sync::{Arc, RwLock, RwLockReadGuard},
};

use aes_gcm::{
	Aes256Gcm,
	aead::{Aead, Generate, Nonce, Payload},
};

use crate::fault::{Fault, unavailable};

/// Bound to every sealed body, so that nothing sealed for another use opens as one.
const BODY: &str = "body v1";

pub struct DataKey {
	pub cipher: Aes256Gcm,
	pub created_ms: i64,
	pub starts_ms: i64,
	pub origin: String,
}

/// How this replica writes the documents that can hold text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bodies {
	/// It has not read that yet, so it writes none.
	Unknown,
	/// Replicas that cannot open a sealed one may still run.
	Plain,
	SealedFrom(i64),
}

pub struct Ring {
	keys: RwLock<BTreeMap<String, Arc<DataKey>>>,
	bodies: RwLock<Bodies>,
}

impl Default for Ring {
	fn default() -> Self {
		Self { keys: RwLock::default(), bodies: RwLock::new(Bodies::Unknown) }
	}
}

/// The names of what a value belongs to, each with its length, so that no two places read the same.
pub fn place(parts: &[&str]) -> Vec<u8> {
	parts.iter().flat_map(|part| [&(part.len() as u64).to_be_bytes(), part.as_bytes()].concat()).collect()
}

impl Ring {
	pub fn keys(&self) -> RwLockReadGuard<'_, BTreeMap<String, Arc<DataKey>>> {
		self.keys.read().expect("no holder panics")
	}

	pub fn insert(&self, id: String, key: DataKey) {
		self.keys.write().expect("no holder panics").insert(id, Arc::new(key));
	}

	pub fn retain(&self, keep: impl Fn(&str) -> bool) {
		self.keys.write().expect("no holder panics").retain(|id, _| keep(id));
	}

	/// The newest key that has started.
	pub fn sealing(&self) -> Option<(String, Arc<DataKey>)> {
		let now = jiff::Timestamp::now().as_millisecond();
		self.keys().iter().rev().find(|(_, key)| key.starts_ms <= now).map(|(id, key)| (id.clone(), key.clone()))
	}

	pub fn bodies(&self) -> Bodies {
		*self.bodies.read().expect("no holder panics")
	}

	pub fn set_bodies(&self, bodies: Bodies) {
		*self.bodies.write().expect("no holder panics") = bodies;
	}

	/// The data key and the sealed body, or None if it is stored as it is.
	pub fn seal_body(&self, kind: &str, record: &str, body: &str) -> Result<Option<(String, Vec<u8>)>, Fault> {
		let now = jiff::Timestamp::now().as_millisecond();
		match self.bodies() {
			Bodies::Plain => return Ok(None),
			Bodies::SealedFrom(start) if start > now => return Ok(None),
			Bodies::SealedFrom(_) => {}
			Bodies::Unknown => return Err(unavailable("The encryption keys are not loaded.")),
		}
		let (id, key) = self.sealing().ok_or_else(|| unavailable("The encryption keys are not loaded."))?;
		let nonce = Nonce::<Aes256Gcm>::generate();
		let payload = Payload { msg: body.as_bytes(), aad: &place(&[BODY, &id, kind, record]) };
		let sealed = key.cipher.encrypt(&nonce, payload).map_err(Fault::internal)?;
		Ok(Some((id, [&nonce[..], &sealed].concat())))
	}

	pub fn open_body(&self, kind: &str, record: &str, id: &str, sealed: &[u8]) -> Result<String, Fault> {
		// Every replica has a data key long before it is used, unless the key service is away from it.
		let key = self.keys().get(id).cloned();
		let key = key.ok_or_else(|| unavailable("The key of a stored document is not loaded."))?;
		let broken = || Fault::Internal(format!("a sealed document in {kind} cannot be opened"));
		let (nonce, body) = sealed.split_first_chunk::<12>().ok_or_else(broken)?;
		let payload = Payload { msg: body, aad: &place(&[BODY, id, kind, record]) };
		let text = key.cipher.decrypt(&(*nonce).into(), payload).map_err(|_| broken())?;
		String::from_utf8(text).map_err(|_| broken())
	}
}
