//! Encryption at rest, random values and hashes.

use aes_gcm::{
	Aes256Gcm, KeyInit,
	aead::{Aead, Generate, Nonce},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use guild_contract::ids::Id;
use sha2::{Digest, Sha256};

use crate::fault::Fault;

const VERSION: &str = "1";
const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

pub struct Vault(Aes256Gcm);

impl Vault {
	pub fn new(key: &[u8; 32]) -> Self {
		Self(Aes256Gcm::new(key.into()))
	}

	pub fn seal(&self, text: &str) -> Result<String, Fault> {
		let nonce = Nonce::<Aes256Gcm>::generate();
		let sealed = self.0.encrypt(&nonce, text.as_bytes()).map_err(Fault::internal)?;
		Ok(format!("{VERSION}.{}.{}", STANDARD.encode(nonce), STANDARD.encode(sealed)))
	}

	pub fn open(&self, sealed: &str) -> Result<String, Fault> {
		let broken = || Fault::Internal("a sealed value cannot be opened".into());
		let mut parts = sealed.split('.');
		let (Some(VERSION), Some(nonce), Some(body)) = (parts.next(), parts.next(), parts.next()) else {
			return Err(broken());
		};
		let nonce: [u8; 12] = STANDARD.decode(nonce).ok().and_then(|n| n.try_into().ok()).ok_or_else(broken)?;
		let body = STANDARD.decode(body).map_err(|_| broken())?;
		let text = self.0.decrypt(&nonce.into(), body.as_slice()).map_err(|_| broken())?;
		String::from_utf8(text).map_err(|_| broken())
	}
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
	let time = (now.as_millisecond() as u128 & 0xffff_ffff_ffff) << 80;
	let tail = random::<10>().iter().fold(0_u128, |sum, byte| sum << 8 | u128::from(*byte));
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
		let vault = Vault::new(&[7; 32]);
		let sealed = vault.seal("whsec_secret").unwrap();
		assert!(!sealed.contains("whsec"));
		assert_eq!(vault.open(&sealed).unwrap(), "whsec_secret");
		assert!(Vault::new(&[8; 32]).open(&sealed).is_err());
	}

	#[test]
	fn ids_are_valid_and_sort_by_time() {
		let at = |ms| new_id::<RunId>(jiff::Timestamp::from_millisecond(ms).unwrap());
		assert!(at(1_797_940_800_000) < at(1_797_940_800_001));
	}
}
