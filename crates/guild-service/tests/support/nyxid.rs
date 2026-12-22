//! A stand-in for NyxID. It answers the two questions that Guild asks, the way NyxID does.

use std::{
	collections::BTreeSet,
	sync::{Arc, Mutex},
	time::Duration,
};

use axum::{Form, Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use sha2::Sha256;

use super::{Outcome, random};

pub const ISSUER: &str = "https://nyxid.test";
pub const AUDIENCE: &str = "https://nyxid.test";
pub const SERVICE: &str = "svc-guild";
pub const ASSERTED: &str = "https://guild.test";
pub const EVENT_SECRET: &str = "stand-in-event-secret";

#[derive(Clone)]
pub struct NyxId {
	pub url: String,
	state: Arc<Mutex<Known>>,
	client: reqwest::Client,
}

struct Known {
	/// The first one signs.
	keys: Vec<Key>,
	revoked: BTreeSet<String>,
	operators: BTreeSet<String>,
	questions: usize,
	key_questions: usize,
	silent: bool,
	slow: Duration,
	/// Single tokens that were withdrawn.
	revoked_tokens: BTreeSet<String>,
	/// Every question about a token gets this status and body instead of an answer.
	instead: Option<(u16, String)>,
}

#[derive(Clone)]
struct Key {
	id: String,
	private: EncodingKey,
	public: Value,
	/// The public half as PEM text.
	public_pem: Vec<u8>,
}

impl Key {
	async fn new() -> Outcome<Self> {
		let openssl = async |command: &str, input: Vec<u8>| -> Outcome<Vec<u8>> {
			let mut process = tokio::process::Command::new("openssl");
			process.args(command.split(' ')).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped());
			let mut child = process.stderr(std::process::Stdio::null()).spawn()?;
			tokio::io::AsyncWriteExt::write_all(&mut child.stdin.take().unwrap(), &input).await?;
			Ok(child.wait_with_output().await?.stdout)
		};
		let pem = openssl("genrsa 2048", vec![]).await?;
		let modulus = String::from_utf8(openssl("rsa -noout -modulus", pem.clone()).await?)?;
		let modulus = modulus.trim().strip_prefix("Modulus=").ok_or("openssl gave no modulus")?.to_owned();
		let modulus: Result<Vec<u8>, _> =
			(0..modulus.len()).step_by(2).map(|i| u8::from_str_radix(&modulus[i..i + 2], 16)).collect();
		let id = random();
		let public = json!({ "kty": "RSA", "use": "sig", "alg": "RS256", "kid": id, "n": URL_SAFE_NO_PAD.encode(modulus?), "e": "AQAB" });
		let public_pem = openssl("rsa -pubout", pem.clone()).await?;
		Ok(Self { id, private: EncodingKey::from_rsa_pem(&pem)?, public, public_pem })
	}
}

impl NyxId {
	pub async fn start() -> Outcome<Self> {
		let known = Known {
			keys: vec![Key::new().await?],
			revoked: BTreeSet::new(),
			operators: BTreeSet::new(),
			questions: 0,
			key_questions: 0,
			silent: false,
			slow: Duration::ZERO,
			revoked_tokens: BTreeSet::new(),
			instead: None,
		};
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
		let url = format!("http://{}", listener.local_addr()?);
		let nyxid = Self { url, state: Arc::new(Mutex::new(known)), client: reqwest::Client::new() };
		let router = Router::new()
			.route("/.well-known/jwks.json", routing::get(keys))
			.route("/oauth/introspect", routing::post(introspect))
			.with_state(nyxid.clone());
		tokio::spawn(async move { axum::serve(listener, router).await });
		Ok(nyxid)
	}

	pub fn settings(&self) -> Vec<(&'static str, String)> {
		let master = base64::engine::general_purpose::STANDARD.encode([7; 32]);
		vec![
			("GUILD_NYXID_URL", self.url.clone()),
			("GUILD_NYXID_ISSUER", ISSUER.into()),
			("GUILD_NYXID_AUDIENCE", AUDIENCE.into()),
			("GUILD_NYXID_SERVICE_ID", SERVICE.into()),
			("GUILD_NYXID_ASSERTION_AUDIENCE", ASSERTED.into()),
			("GUILD_NYXID_CLIENT_ID", "guild".into()),
			("GUILD_NYXID_CLIENT_SECRET", "guild-secret".into()),
			("GUILD_NYXID_CLIENTS", "board, runner".into()),
			("GUILD_NYXID_PEOPLE_CLIENTS", "board".into()),
			("GUILD_NYXID_SERVICE_ACCOUNTS", "robot".into()),
			("GUILD_NYXID_OPERATOR_ROLE", "guild-operator".into()),
			("GUILD_NYXID_EVENT_SECRET", EVENT_SECRET.into()),
			("GUILD_MASTER_KEYS", format!("1:{master}")),
		]
	}

	/// The claims of an access token that a client got for a person.
	pub fn claims(client: Option<&str>, subject: &str) -> Value {
		let now = jiff::Timestamp::now().as_second();
		let mut claims = json!({
			"sub": subject, "iss": ISSUER, "aud": AUDIENCE, "iat": now, "exp": now + 900,
			"jti": random(), "scope": "openid", "token_type": "access",
		});
		if let Some(client) = client {
			claims["client_id"] = client.into();
		}
		claims
	}

	pub fn assertion_claims(subject: &str) -> Value {
		let now = jiff::Timestamp::now().as_second();
		json!({
			"sub": subject, "iss": ISSUER, "aud": ASSERTED, "iat": now, "exp": now + 60,
			"jti": random(), "nyx_service_id": SERVICE,
		})
	}

	pub fn sign(&self, claims: &Value) -> String {
		let key = self.state.lock().unwrap().keys[0].clone();
		let header = Header { kid: Some(key.id), ..Header::new(Algorithm::RS256) };
		jsonwebtoken::encode(&header, claims, &key.private).unwrap()
	}

	/// The id of the key that signs now.
	pub fn key_id(&self) -> String {
		self.state.lock().unwrap().keys[0].id.clone()
	}

	/// The public half of the key that signs now, as PEM text and as it is published.
	pub fn public_key(&self) -> (Vec<u8>, Value) {
		let key = self.state.lock().unwrap().keys[0].clone();
		(key.public_pem, key.public)
	}

	/// Signs with NyxID's own key and RS256, under any header at all.
	pub fn sign_under(&self, header: &Value, claims: &Value) -> String {
		let key = self.state.lock().unwrap().keys[0].clone();
		let message =
			format!("{}.{}", URL_SAFE_NO_PAD.encode(header.to_string()), URL_SAFE_NO_PAD.encode(claims.to_string()));
		let signature = jsonwebtoken::crypto::sign(message.as_bytes(), &key.private, Algorithm::RS256).unwrap();
		format!("{message}.{signature}")
	}

	/// Signs with NyxID's own key and another algorithm.
	pub fn sign_with(&self, algorithm: Algorithm, claims: &Value) -> String {
		let key = self.state.lock().unwrap().keys[0].clone();
		let header = Header { kid: Some(key.id), ..Header::new(algorithm) };
		jsonwebtoken::encode(&header, claims, &key.private).unwrap()
	}

	/// Withdraws one token and leaves the user's others.
	pub fn revoke_token(&self, token: &str) {
		self.state.lock().unwrap().revoked_tokens.insert(token.into());
	}

	/// Answers every question about a token with this status and body, until it is given none.
	pub fn answer_instead(&self, instead: Option<(u16, &str)>) {
		self.state.lock().unwrap().instead = instead.map(|(status, body)| (status, body.to_owned()));
	}

	/// How often it was asked for its keys.
	pub fn key_questions(&self) -> usize {
		self.state.lock().unwrap().key_questions
	}

	/// Signs with a new key from now on and still publishes the old one.
	pub async fn add_key(&self) -> Outcome {
		let key = Key::new().await?;
		self.state.lock().unwrap().keys.insert(0, key);
		Ok(())
	}

	/// The signature that NyxID puts on an event.
	pub fn event_signature(secret: &str, at: &str, body: &str) -> String {
		let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
		mac.update(format!("{at}.{body}").as_bytes());
		mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect()
	}

	/// Sends an event with every part chosen by the caller.
	pub async fn send_event(
		&self,
		guild: &str,
		delivery: &str,
		at: &str,
		signature: &str,
		body: String,
	) -> Outcome<StatusCode> {
		let request =
			self.client.post(format!("{guild}/v1/identity/events")).header("content-type", "application/json");
		let request = request.header("x-nyxid-delivery-id", delivery).header("x-nyxid-timestamp", at);
		let request = request.header("x-nyxid-signature", format!("sha256={signature}")).body(body);
		Ok(StatusCode::from_u16(request.send().await?.status().as_u16())?)
	}

	/// Sends one well-formed event under an id of the caller's choice.
	pub async fn tell_as(&self, guild: &str, id: &str, kind: &str, data: Value) -> Outcome<StatusCode> {
		let body = json!({ "event_id": id, "occurred_at": "2026-12-22T00:00:00Z", "event_type": kind, "data": data });
		let (body, at) = (body.to_string(), jiff::Timestamp::now().as_second().to_string());
		let signature = Self::event_signature(EVENT_SECRET, &at, &body);
		self.send_event(guild, id, &at, &signature, body).await
	}

	/// A new token of this client for this subject.
	pub fn access_for(&self, client: &str, subject: &str) -> String {
		self.sign(&Self::claims(Some(client), subject))
	}

	/// A token of the web board.
	pub fn person(&self, subject: &str) -> String {
		self.sign(&Self::claims(Some("board"), subject))
	}

	pub fn revoke(&self, subject: &str) {
		self.state.lock().unwrap().revoked.insert(subject.into());
	}

	pub fn allow(&self, subject: &str) {
		self.state.lock().unwrap().revoked.remove(subject);
	}

	pub fn make_operator(&self, subject: &str) {
		self.state.lock().unwrap().operators.insert(subject.into());
	}

	pub fn silence(&self, silent: bool) {
		self.state.lock().unwrap().silent = silent;
	}

	/// The answer is decided at once and arrives after this time.
	pub fn slow(&self, by: Duration) {
		self.state.lock().unwrap().slow = by;
	}

	/// How often it was asked about a token.
	pub fn questions(&self) -> usize {
		self.state.lock().unwrap().questions
	}

	/// Signs with a new key from now on and withdraws the old one.
	pub async fn replace_key(&self) -> Outcome {
		let key = Key::new().await?;
		self.state.lock().unwrap().keys = vec![key];
		Ok(())
	}

	/// Sends one event as the integration guide asks.
	pub async fn tell(&self, guild: &str, kind: &str, data: Value) -> Outcome<StatusCode> {
		let id = random();
		let body = json!({ "event_id": id, "occurred_at": "2026-12-22T00:00:00Z", "event_type": kind, "data": data });
		let (body, at) = (body.to_string(), jiff::Timestamp::now().as_second().to_string());
		let mut mac = Hmac::<Sha256>::new_from_slice(EVENT_SECRET.as_bytes())?;
		mac.update(format!("{at}.{body}").as_bytes());
		let signature: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
		let request =
			self.client.post(format!("{guild}/v1/identity/events")).header("content-type", "application/json");
		let request = request.header("x-nyxid-delivery-id", id).header("x-nyxid-timestamp", at);
		let request = request.header("x-nyxid-signature", format!("sha256={signature}")).body(body);
		Ok(StatusCode::from_u16(request.send().await?.status().as_u16())?)
	}
}

async fn keys(State(nyxid): State<NyxId>) -> impl IntoResponse {
	let mut known = nyxid.state.lock().unwrap();
	known.key_questions += 1;
	if known.silent {
		return Err(StatusCode::SERVICE_UNAVAILABLE);
	}
	Ok(Json(json!({ "keys": known.keys.iter().map(|key| key.public.clone()).collect::<Vec<_>>() })))
}

#[derive(serde::Deserialize)]
struct Question {
	token: String,
	client_id: String,
	client_secret: String,
}

async fn introspect(State(nyxid): State<NyxId>, Form(asked): Form<Question>) -> axum::response::Response {
	let (answer, slow) = {
		let mut known = nyxid.state.lock().unwrap();
		known.questions += 1;
		if known.silent {
			return StatusCode::SERVICE_UNAVAILABLE.into_response();
		}
		let payload = asked.token.split('.').nth(1).and_then(|part| URL_SAFE_NO_PAD.decode(part).ok());
		let claims: Value = payload.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
		let subject = claims["sub"].as_str().unwrap_or_default();
		let trusted = asked.client_id == "guild" && asked.client_secret == "guild-secret";
		let withdrawn = known.revoked.contains(subject) || known.revoked_tokens.contains(&asked.token);
		let answer = if !trusted || withdrawn {
			json!({ "active": false })
		} else {
			let roles: &[&str] = if known.operators.contains(subject) { &["guild-operator"] } else { &[] };
			json!({ "active": true, "sub": subject, "token_type": claims["token_type"], "roles": roles })
		};
		let answer = match &known.instead {
			Some((status, body)) => {
				let mut response = body.clone().into_response();
				*response.status_mut() = StatusCode::from_u16(*status).unwrap();
				response.headers_mut().insert("content-type", "application/json".parse().unwrap());
				response
			}
			None => Json(answer).into_response(),
		};
		(answer, known.slow)
	};
	tokio::time::sleep(slow).await;
	answer
}
