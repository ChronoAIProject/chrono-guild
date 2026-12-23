//! Stands in for Google Cloud KMS and for the metadata server that signs a workload in.

use std::{
	collections::BTreeMap,
	sync::{Arc, Mutex},
	time::Duration,
};

use aes_gcm::{
	Aes256Gcm, KeyInit,
	aead::{Aead, Payload},
};
use axum::{
	Json, Router,
	body::Bytes,
	extract::State,
	http::{HeaderMap, Method, StatusCode, Uri},
	response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::Outcome;

const TOKEN: &str = "ya29.a-token-that-no-log-may-hold";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mood {
	Well,
	Away,
	/// The caller may not use the key, or the key did not wrap this. The answer names both.
	Refusing,
	/// Its answers arrive changed.
	Garbling,
}

#[derive(Clone)]
pub struct Kms {
	pub address: String,
	state: Arc<Mutex<Known>>,
}

struct Known {
	keys: BTreeMap<String, [u8; 32]>,
	mood: Mood,
	slow: Duration,
	/// The metadata server answers from then on.
	signs_in_at: Instant,
	calls: Vec<String>,
}

pub fn key_name(key: &str) -> String {
	format!("projects/secret-project/locations/global/keyRings/secret-ring/cryptoKeys/{key}")
}

fn crc32c(bytes: &[u8]) -> String {
	let mut sum = !0_u32;
	for byte in bytes {
		sum ^= u32::from(*byte);
		for _ in 0..8 {
			sum = if sum & 1 == 1 { sum >> 1 ^ 0x82f6_3b78 } else { sum >> 1 };
		}
	}
	(!sum).to_string()
}

impl Kms {
	pub async fn start() -> Outcome<Self> {
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
		let known = Known {
			keys: BTreeMap::new(),
			mood: Mood::Well,
			slow: Duration::ZERO,
			signs_in_at: Instant::now(),
			calls: vec![],
		};
		let kms = Self { address: listener.local_addr()?.to_string(), state: Arc::new(Mutex::new(known)) };
		let router = Router::new().fallback(answer).with_state(kms.clone());
		tokio::spawn(async move { axum::serve(listener, router).await });
		Ok(kms)
	}

	pub fn settings(&self, key: &str) -> Vec<(&'static str, String)> {
		vec![
			("GUILD_KEY_PROVIDER", "gcp-kms".into()),
			("GUILD_KMS_KEY", key_name(key)),
			("GUILD_KMS_ENDPOINT", format!("http://{}", self.address)),
			("GCE_METADATA_HOST", self.address.clone()),
			// A person's own sign-in on this machine must not count.
			("HOME", "/nonexistent".into()),
		]
	}

	pub fn mood(&self, mood: Mood) {
		self.state.lock().unwrap().mood = mood;
	}

	pub fn slow(&self, by: Duration) {
		self.state.lock().unwrap().slow = by;
	}

	pub fn sign_in_after(&self, wait: Duration) {
		self.state.lock().unwrap().signs_in_at = Instant::now() + wait;
	}

	/// How many calls of this kind there were.
	pub fn calls(&self, what: &str) -> usize {
		self.state.lock().unwrap().calls.iter().filter(|call| *call == what).count()
	}

	/// The same with whichever key did it.
	pub fn unwrap_any(&self, wrapped: &[u8], bound: &str) -> Option<Vec<u8>> {
		self.state.lock().unwrap().keys.values().find_map(|key| open(key, wrapped, bound.as_bytes()))
	}

	/// Opens what a key wrapped, without the service.
	pub fn unwrap(&self, key: &str, wrapped: &[u8], bound: &str) -> Option<Vec<u8>> {
		open(self.state.lock().unwrap().keys.get(&key_name(key))?, wrapped, bound.as_bytes())
	}
}

pub fn open(key: &[u8; 32], sealed: &[u8], bound: &[u8]) -> Option<Vec<u8>> {
	let (nonce, body) = sealed.split_first_chunk::<12>()?;
	Aes256Gcm::new(key.into()).decrypt(&(*nonce).into(), Payload { msg: body, aad: bound }).ok()
}

async fn answer(State(kms): State<Kms>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
	let path = uri.path().to_owned();
	if path.starts_with("/computeMetadata/") {
		return if Instant::now() < kms.state.lock().unwrap().signs_in_at {
			// The library takes this as final.
			StatusCode::FORBIDDEN.into_response()
		} else if path.ends_with("/token") {
			let token = json!({ "access_token": TOKEN, "expires_in": 3600, "token_type": "Bearer" });
			([("metadata-flavor", "Google")], Json(token)).into_response()
		} else {
			StatusCode::NOT_FOUND.into_response()
		};
	}
	let slow = kms.state.lock().unwrap().slow;
	tokio::time::sleep(slow).await;
	let mut known = kms.state.lock().unwrap();
	let Some((name, call)) = path.strip_prefix("/v1/").and_then(|rest| rest.rsplit_once(':')) else {
		return StatusCode::NOT_FOUND.into_response();
	};
	known.calls.push(call.to_owned());
	let refuse = |status: StatusCode| {
		let words = format!("the caller account@secret-project may not use {name} with {TOKEN}");
		(status, Json(json!({ "error": { "message": words } }))).into_response()
	};
	let signed_in = headers.get("authorization").is_some_and(|value| *value == *format!("Bearer {TOKEN}"));
	match known.mood {
		Mood::Away => return refuse(StatusCode::SERVICE_UNAVAILABLE),
		Mood::Refusing => return refuse(StatusCode::FORBIDDEN),
		_ if method != Method::POST || !signed_in => return refuse(StatusCode::UNAUTHORIZED),
		_ => {}
	}
	let asked: Value = serde_json::from_slice(&body).unwrap();
	let bytes = |field: &str| STANDARD.decode(asked[field].as_str().unwrap()).unwrap();
	let given = if call == "encrypt" { "plaintext" } else { "ciphertext" };
	let (given_bytes, bound) = (bytes(given), bytes("additionalAuthenticatedData"));
	assert_eq!(asked[format!("{given}Crc32c")], crc32c(&given_bytes));
	assert_eq!(asked["additionalAuthenticatedDataCrc32c"], crc32c(&bound));
	let garble = u8::from(known.mood == Mood::Garbling);
	let key = *known.keys.entry(name.to_owned()).or_insert_with(|| {
		let mut key = [0; 32];
		getrandom::fill(&mut key).unwrap();
		key
	});
	if call == "encrypt" {
		let mut nonce = [0; 12];
		getrandom::fill(&mut nonce).unwrap();
		let payload = Payload { msg: &given_bytes, aad: &bound };
		let sealed = Aes256Gcm::new(&key.into()).encrypt(&nonce.into(), payload).unwrap();
		let mut wrapped = [&nonce[..], &sealed].concat();
		let sum = crc32c(&wrapped);
		wrapped[20] ^= garble;
		return Json(json!({
			"name": format!("{name}/cryptoKeyVersions/1"), "ciphertext": STANDARD.encode(wrapped), "ciphertextCrc32c": sum,
			"verifiedPlaintextCrc32c": true, "verifiedAdditionalAuthenticatedDataCrc32c": true,
		}))
		.into_response();
	}
	let Some(mut plain) = open(&key, &given_bytes, &bound) else { return refuse(StatusCode::BAD_REQUEST) };
	let sum = crc32c(&plain);
	plain[0] ^= garble;
	Json(json!({ "plaintext": STANDARD.encode(plain), "plaintextCrc32c": sum })).into_response()
}
