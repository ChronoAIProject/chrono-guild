//! Encryption with master keys, random values and hashes.

use std::collections::BTreeMap;

use aes_gcm::{
	Aes256Gcm, KeyInit,
	aead::{Aead, Generate, Nonce},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use guild_contract::ids::Id;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{fault::Fault, kms::RawKey};

const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// Seals with a master key itself, as versions without data keys did.
///
/// The first key seals. Every key opens what it sealed, so a new key can come before the old one goes.
pub struct Vault {
	current: String,
	keys: BTreeMap<String, Aes256Gcm>,
}

impl Vault {
	pub fn new(version: &str, key: &[u8; 32]) -> Self {
		Self { current: version.into(), keys: BTreeMap::from([(version.into(), Aes256Gcm::new(key.into()))]) }
	}

	pub fn parse(keys: &str) -> Result<Self, String> {
		let mut vault: Option<Self> = None;
		for (version, key) in master_keys(keys)? {
			let next = Self::new(&version, &key);
			match &mut vault {
				None => vault = Some(next),
				Some(vault) if vault.keys.contains_key(&version) => return Err("a master key version repeats".into()),
				Some(vault) => vault.keys.extend(next.keys),
			}
		}
		vault.ok_or_else(|| "there is no master key".into())
	}

	pub fn seal(&self, text: &str) -> Result<String, Fault> {
		let nonce = Nonce::<Aes256Gcm>::generate();
		let sealed = self.keys[&self.current].encrypt(&nonce, text.as_bytes()).map_err(Fault::internal)?;
		Ok(format!("{}.{}.{}", self.current, STANDARD.encode(nonce), STANDARD.encode(sealed)))
	}

	pub fn open(&self, sealed: &str) -> Result<String, Fault> {
		let broken = || Fault::Internal("a sealed value cannot be opened".into());
		let mut parts = sealed.split('.');
		let (Some(version), Some(nonce), Some(body)) = (parts.next(), parts.next(), parts.next()) else {
			return Err(broken());
		};
		let key = self.keys.get(version).ok_or_else(broken)?;
		let nonce: [u8; 12] = STANDARD.decode(nonce).ok().and_then(|n| n.try_into().ok()).ok_or_else(broken)?;
		let body = STANDARD.decode(body).map_err(|_| broken())?;
		let text = key.decrypt(&nonce.into(), body.as_slice()).map_err(|_| broken())?;
		String::from_utf8(text).map_err(|_| broken())
	}
}

/// Reads `<version>:<32 bytes in Base64>`, separated by commas.
pub fn master_keys(keys: &str) -> Result<Vec<(String, RawKey)>, String> {
	let wrong = || "each master key is `<version>:<32 bytes in Base64>`".to_owned();
	let read = |part: &str| {
		let (version, key) = part.trim().split_once(':').ok_or_else(wrong)?;
		if version.is_empty() || !version.bytes().all(|b| b.is_ascii_alphanumeric()) {
			return Err(wrong());
		}
		let bytes = Zeroizing::new(STANDARD.decode(key).map_err(|_| wrong())?);
		let mut key = RawKey::default();
		if bytes.len() != key.len() {
			return Err(wrong());
		}
		key.copy_from_slice(&bytes);
		Ok((version.to_owned(), key))
	};
	keys.split(',').map(read).collect()
}

/// A key from any text. The text is the secret, so this suits the mock only.
pub fn mock_key(text: &str) -> [u8; 32] {
	Sha256::digest(text).into()
}

pub fn random<const N: usize>() -> [u8; N] {
	let mut bytes = [0; N];
	getrandom::fill(&mut bytes).expect("the system has a random source");
	bytes
}

pub fn signing_secret() -> String {
	format!("whsec_{}", STANDARD.encode(random::<32>()))
}

/// Ids sort by the time they were made.
pub fn new_id<I: Id>(now: jiff::Timestamp) -> I {
	id_with(now, random())
}

/// Every id that was made before this moment sorts before it.
pub fn first_id<I: Id>(at: jiff::Timestamp) -> I {
	id_with(at, [0; 10])
}

fn id_with<I: Id>(now: jiff::Timestamp, tail: [u8; 10]) -> I {
	let time = (now.as_millisecond() as u128 & 0xffff_ffff_ffff) << 80;
	let tail = tail.iter().fold(0_u128, |sum, byte| sum << 8 | u128::from(*byte));
	let bits = time | tail;
	let text: String = (0..26).rev().map(|i| ALPHABET[(bits >> (i * 5)) as usize & 31] as char).collect();
	let made = I::try_from(format!("{}_{text}", I::PREFIX));
	made.unwrap_or_else(|error| unreachable!("a new id is valid: {error}"))
}

pub fn sha256(parts: &[&[u8]]) -> String {
	let mut hash = Sha256::new();
	for part in parts {
		hash.update((part.len() as u64).to_be_bytes());
		hash.update(part);
	}
	hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
	use guild_contract::ids::RunId;

	use super::*;

	#[test]
	fn a_sealed_value_opens_only_with_its_key() {
		let vault = Vault::new("1", &[7; 32]);
		let sealed = vault.seal("whsec_secret").unwrap();
		assert!(!sealed.contains("whsec"));
		assert_eq!(vault.open(&sealed).unwrap(), "whsec_secret");
		assert!(Vault::new("1", &[8; 32]).open(&sealed).is_err());
	}

	#[test]
	fn a_new_master_key_leaves_old_values_readable() {
		let key = |n: u8| STANDARD.encode([n; 32]);
		let old = Vault::parse(&format!("1:{}", key(1))).unwrap();
		let both = Vault::parse(&format!("2:{}, 1:{}", key(2), key(1))).unwrap();
		assert_eq!(both.open(&old.seal("old").unwrap()).unwrap(), "old");
		assert!(both.seal("new").unwrap().starts_with("2."));
		assert!(old.open(&both.seal("new").unwrap()).is_err());
		for wrong in ["", "1", "1:short", &format!("1:{},1:{}", key(1), key(2)), &format!("a.b:{}", key(1))] {
			assert!(Vault::parse(wrong).is_err(), "{wrong}");
		}
	}

	#[test]
	fn ids_are_valid_and_sort_by_time() {
		let at = |ms| new_id::<RunId>(jiff::Timestamp::from_millisecond(ms).unwrap());
		assert!(at(1_797_940_800_000) < at(1_797_940_800_001));
	}
}
