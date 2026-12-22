//! Who holds the key that wraps data keys. A provider sees a data key when it is made and when a replica
//! starts, never a value.

use std::time::Duration;

use aes_gcm::{
	Aes256Gcm, KeyInit,
	aead::{Aead, Generate, Nonce, Payload},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::future::BoxFuture;
use google_cloud_auth::credentials::{AccessTokenCredentials, Builder};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::vault::sha256;

pub type RawKey = Zeroizing<[u8; 32]>;

const GOOGLE: &str = "https://cloudkms.googleapis.com";
const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/cloudkms";
/// For the sign-in and for the call, each.
const LONGEST: Duration = Duration::from_secs(5);

/// Why a provider could not do it. This is all that the log says. A provider's own words can hold the
/// name of a key, a path or an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyFault {
	SignIn,
	Silent,
	Refused,
	Damaged,
	/// No setting names the key that wrapped it.
	Unknown,
}

impl KeyFault {
	pub fn reason(self) -> &'static str {
		match self {
			Self::SignIn => "the sign-in to the key service failed",
			Self::Silent => "the key service does not answer",
			Self::Refused => "the key service refused the call",
			Self::Damaged => "the answer of the key service was damaged",
			Self::Unknown => "a data key was wrapped by a key that no setting names",
		}
	}
}

pub trait KeyProvider: Send + Sync {
	/// Stored beside what it wrapped. It says which key that was, but not its name.
	fn id(&self) -> &str;

	/// `bound` must be the same again to unwrap.
	fn wrap<'a>(&'a self, key: &'a RawKey, bound: &'a str) -> BoxFuture<'a, Result<Vec<u8>, KeyFault>>;

	fn unwrap<'a>(&'a self, wrapped: &'a [u8], bound: &'a str) -> BoxFuture<'a, Result<RawKey, KeyFault>>;
}

fn short(parts: &[&[u8]]) -> String {
	sha256(parts)[..16].to_owned()
}

/// A key from the settings.
pub struct Local {
	id: String,
	cipher: Aes256Gcm,
}

impl Local {
	pub fn new(key: &[u8; 32]) -> Self {
		Self { id: short(&[b"local", key]), cipher: Aes256Gcm::new(key.into()) }
	}
}

impl KeyProvider for Local {
	fn id(&self) -> &str {
		&self.id
	}

	fn wrap<'a>(&'a self, key: &'a RawKey, bound: &'a str) -> BoxFuture<'a, Result<Vec<u8>, KeyFault>> {
		Box::pin(async move {
			let nonce = Nonce::<Aes256Gcm>::generate();
			let sealed = self.cipher.encrypt(&nonce, Payload { msg: &key[..], aad: bound.as_bytes() });
			Ok([&nonce[..], &sealed.map_err(|_| KeyFault::Damaged)?].concat())
		})
	}

	fn unwrap<'a>(&'a self, wrapped: &'a [u8], bound: &'a str) -> BoxFuture<'a, Result<RawKey, KeyFault>> {
		Box::pin(async move {
			let (nonce, sealed) = wrapped.split_first_chunk::<12>().ok_or(KeyFault::Damaged)?;
			let opened = self.cipher.decrypt(&(*nonce).into(), Payload { msg: sealed, aad: bound.as_bytes() });
			raw(&Zeroizing::new(opened.map_err(|_| KeyFault::Refused)?))
		})
	}
}

fn raw(bytes: &[u8]) -> Result<RawKey, KeyFault> {
	let mut key = RawKey::default();
	if bytes.len() != key.len() {
		return Err(KeyFault::Damaged);
	}
	key.copy_from_slice(bytes);
	Ok(key)
}

/// A symmetric key in Google Cloud KMS. It never leaves there.
pub struct GcpKms {
	id: String,
	address: String,
	client: reqwest::Client,
	/// None before the first call and after a failure. One that failed for good never works again, also
	/// when the sign-in would.
	credentials: std::sync::Mutex<Option<AccessTokenCredentials>>,
}

impl GcpKms {
	/// `name` is `projects/…/locations/…/keyRings/…/cryptoKeys/…`.
	pub fn new(name: &str, endpoint: Option<&str>) -> Result<Self, String> {
		let parts: Vec<&str> = name.split('/').collect();
		let named = ["projects", "locations", "keyRings", "cryptoKeys"];
		let plain = |part: &str| {
			!part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b)) && part != ".."
		};
		if parts.len() != 8 || !parts.chunks(2).zip(named).all(|(pair, word)| pair[0] == word && plain(pair[1])) {
			return Err("is not `projects/…/locations/…/keyRings/…/cryptoKeys/…`".into());
		}
		let client = reqwest::Client::builder().timeout(LONGEST).redirect(reqwest::redirect::Policy::none());
		Ok(Self {
			id: short(&[b"gcp-kms", name.as_bytes()]),
			address: format!("{}/v1/{name}", endpoint.unwrap_or(GOOGLE).trim_end_matches('/')),
			client: client.build().map_err(|_| "no HTTP client can be made")?,
			credentials: Default::default(),
		})
	}

	async fn token(&self) -> Result<Zeroizing<String>, KeyFault> {
		let kept = || self.credentials.lock().expect("no holder panics");
		let known = kept().clone();
		let credentials = match known {
			Some(known) => known,
			None => {
				let made = Builder::default().with_scopes([GOOGLE_SCOPE]).build_access_token_credentials();
				made.map_err(|_| KeyFault::SignIn)?
			}
		};
		let token = tokio::time::timeout(LONGEST, credentials.access_token()).await;
		let token = token.ok().and_then(Result::ok);
		*kept() = token.is_some().then_some(credentials);
		token.map(|token| Zeroizing::new(token.token)).ok_or(KeyFault::SignIn)
	}

	async fn call<A: for<'de> Deserialize<'de>>(&self, what: &str, body: &impl Serialize) -> Result<A, KeyFault> {
		let outcome = self.try_call(what, body).await;
		let result = if outcome.is_ok() { "ok" } else { "failed" };
		metrics::counter!("guild_key_service_calls_total", "call" => what.to_owned(), "result" => result).increment(1);
		outcome
	}

	async fn try_call<A: for<'de> Deserialize<'de>>(&self, what: &str, body: &impl Serialize) -> Result<A, KeyFault> {
		let token = self.token().await?;
		let body = Zeroizing::new(serde_json::to_vec(body).map_err(|_| KeyFault::Damaged)?);
		let call = self.client.post(format!("{}:{what}", self.address)).bearer_auth(&*token);
		let sent = call.header("content-type", "application/json").body(body.to_vec()).send().await;
		let answer = sent.map_err(|_| KeyFault::Silent)?;
		let status = answer.status();
		if status.is_server_error() || status.as_u16() == 429 {
			return Err(KeyFault::Silent);
		}
		if !status.is_success() {
			return Err(KeyFault::Refused);
		}
		let text = answer.bytes().await.map_err(|_| KeyFault::Silent)?;
		serde_json::from_slice(&text).map_err(|_| KeyFault::Damaged)
	}
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Encrypt {
	plaintext: Zeroizing<String>,
	plaintext_crc32c: String,
	additional_authenticated_data: String,
	additional_authenticated_data_crc32c: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
struct Encrypted {
	ciphertext: String,
	ciphertext_crc32c: String,
	verified_plaintext_crc32c: bool,
	verified_additional_authenticated_data_crc32c: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Decrypt {
	ciphertext: String,
	ciphertext_crc32c: String,
	additional_authenticated_data: String,
	additional_authenticated_data_crc32c: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Decrypted {
	plaintext: Zeroizing<String>,
	plaintext_crc32c: String,
}

impl KeyProvider for GcpKms {
	fn id(&self) -> &str {
		&self.id
	}

	fn wrap<'a>(&'a self, key: &'a RawKey, bound: &'a str) -> BoxFuture<'a, Result<Vec<u8>, KeyFault>> {
		Box::pin(async move {
			let ask = Encrypt {
				plaintext: Zeroizing::new(STANDARD.encode(&key[..])),
				plaintext_crc32c: crc32c(&key[..]).to_string(),
				additional_authenticated_data: STANDARD.encode(bound),
				additional_authenticated_data_crc32c: crc32c(bound.as_bytes()).to_string(),
			};
			let answer: Encrypted = self.call("encrypt", &ask).await?;
			let wrapped = STANDARD.decode(&answer.ciphertext).map_err(|_| KeyFault::Damaged)?;
			let whole = answer.verified_plaintext_crc32c
				&& answer.verified_additional_authenticated_data_crc32c
				&& answer.ciphertext_crc32c == crc32c(&wrapped).to_string();
			if whole { Ok(wrapped) } else { Err(KeyFault::Damaged) }
		})
	}

	fn unwrap<'a>(&'a self, wrapped: &'a [u8], bound: &'a str) -> BoxFuture<'a, Result<RawKey, KeyFault>> {
		Box::pin(async move {
			let ask = Decrypt {
				ciphertext: STANDARD.encode(wrapped),
				ciphertext_crc32c: crc32c(wrapped).to_string(),
				additional_authenticated_data: STANDARD.encode(bound),
				additional_authenticated_data_crc32c: crc32c(bound.as_bytes()).to_string(),
			};
			let answer: Decrypted = self.call("decrypt", &ask).await?;
			let key = Zeroizing::new(STANDARD.decode(&*answer.plaintext).map_err(|_| KeyFault::Damaged)?);
			if answer.plaintext_crc32c != crc32c(&key).to_string() {
				return Err(KeyFault::Damaged);
			}
			raw(&key)
		})
	}
}

/// The checksum with which Google's service finds damage on the way.
fn crc32c(bytes: &[u8]) -> u32 {
	let step = |sum: u32, _| (sum >> 1) ^ (0x82f6_3b78 & (sum & 1).wrapping_neg());
	!bytes.iter().fold(!0, |sum, byte| (0..8).fold(sum ^ u32::from(*byte), step))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::vault::random;

	#[test]
	fn the_checksum_is_the_published_one() {
		assert_eq!(crc32c(b"123456789"), 0xe306_9283);
	}

	#[test]
	fn only_the_full_name_of_a_key_is_taken() {
		let good = "projects/p/locations/global/keyRings/r/cryptoKeys/k";
		assert!(GcpKms::new(good, None).is_ok());
		let version = format!("{good}/cryptoKeyVersions/1");
		for bad in ["", "k", &version, &good.replace("/r/", "//"), &good.replace("/k", "/k:decrypt?x"), &good[1..]] {
			assert!(GcpKms::new(bad, None).is_err(), "{bad}");
		}
	}

	#[tokio::test]
	async fn a_local_key_unwraps_only_what_it_wrapped_for_the_same_use() {
		let (one, other) = (Local::new(&random()), Local::new(&random()));
		assert_ne!(one.id(), other.id());
		let key = RawKey::new(random());
		let wrapped = one.wrap(&key, "a").await.unwrap();
		assert_eq!(one.unwrap(&wrapped, "a").await.unwrap(), key);
		assert_eq!(one.unwrap(&wrapped, "b").await.unwrap_err(), KeyFault::Refused);
		assert_eq!(other.unwrap(&wrapped, "a").await.unwrap_err(), KeyFault::Refused);
		assert_eq!(one.unwrap(&wrapped[..5], "a").await.unwrap_err(), KeyFault::Damaged);
	}
}
