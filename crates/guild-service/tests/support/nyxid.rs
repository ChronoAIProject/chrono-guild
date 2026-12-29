//! A stand-in for NyxID. It answers the two questions that Guild asks, the way NyxID does.

use std::{
	collections::{BTreeMap, BTreeSet},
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
/// Guild asks about this one only to see whether NyxID answers.
const NOBODY: &str = "00000000-0000-0000-0000-000000000000";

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
	/// The open questions about each person and about the agent keys of each owner, and the most at once.
	open: BTreeMap<String, (usize, usize)>,
	silent: bool,
	/// The secret of Guild's own client.
	secret: String,
	slow: Duration,
	/// Single tokens that were withdrawn.
	revoked_tokens: BTreeSet<String>,
	/// What it says that these tokens are good for, instead of what is in them.
	details: BTreeMap<String, Value>,
	/// The id and the owner of each agent key.
	agent_keys: BTreeMap<String, (String, String)>,
	/// Every question about a token gets this status and body instead of an answer.
	instead: Option<(u16, String)>,
	/// Codes that a browser brings back.
	codes: BTreeMap<String, Code>,
	/// How often someone brought a code, right or wrong.
	codes_tried: usize,
	/// The client and the person of each refresh token. It counts once.
	refresh: BTreeMap<String, (String, String)>,
	/// What came after each refresh token that was used.
	next: BTreeMap<String, String>,
	/// Every access token that a client ever got for a person who signed in.
	access: Vec<String>,
	renewals: usize,
	/// What an ID token beside new tokens says otherwise than usual. Without it, none comes.
	renewed_id: Option<Value>,
	/// Signs those ID tokens, if they have a key of their own.
	id_key: Option<Key>,
	/// New tokens are of this person, whoever had the old ones.
	renewed_for: Option<String>,
	/// Whoever asks for its keys waits.
	holds_keys: bool,
	/// How many seconds such an access token lives.
	lifetime: i64,
	/// New tokens arrive this long after they began to count.
	late: Duration,
	/// Whether it says that it does not know a client, also when it is asked about a token.
	names_clients: bool,
	/// Whether Guild may ask who belongs to an organization.
	approved: bool,
	/// How many questions about organizations it had. Guild asks one to see whether NyxID knows its client.
	organizations: usize,
	/// Questions about organizations get no answer, and all others do.
	organizations_silent: bool,
	/// Answers about organizations arrive after this time.
	organizations_slow: Duration,
	/// By organization and person.
	roles: BTreeMap<(String, String), String>,
	/// How many checks each question had.
	checks: Vec<usize>,
	/// What people call themselves. Everyone else is called their subject with a capital letter.
	names: BTreeMap<String, Value>,
	/// Whether it tells who can still sign in, and the questions about that.
	knows_people: bool,
	people: Vec<Vec<String>>,
	/// Apps that have moved get tokens with this name of NyxID.
	second_name: Option<String>,
}

impl Known {
	fn opens(&mut self, about: &str) {
		let (now, most) = self.open.entry(about.to_owned()).or_default();
		*now += 1;
		*most = (*most).max(*now);
	}

	fn name(&self, subject: &str) -> Value {
		let usual = || {
			let first = subject.get(..1).unwrap_or_default().to_uppercase();
			format!("{first}{}", subject.get(1..).unwrap_or_default()).into()
		};
		self.names.get(subject).cloned().unwrap_or_else(usual)
	}
}

struct Code {
	client: String,
	subject: String,
	nonce: Option<String>,
	challenge: String,
	redirect_uri: String,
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

	fn sign(&self, claims: &Value) -> String {
		let header = Header { kid: Some(self.id.clone()), ..Header::new(Algorithm::RS256) };
		jsonwebtoken::encode(&header, claims, &self.private).unwrap()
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
			open: BTreeMap::new(),
			silent: false,
			secret: "guild-secret".into(),
			slow: Duration::ZERO,
			revoked_tokens: BTreeSet::new(),
			details: BTreeMap::new(),
			agent_keys: BTreeMap::new(),
			instead: None,
			codes: BTreeMap::new(),
			codes_tried: 0,
			refresh: BTreeMap::new(),
			next: BTreeMap::new(),
			access: vec![],
			renewals: 0,
			renewed_id: None,
			id_key: None,
			renewed_for: None,
			holds_keys: false,
			lifetime: 900,
			late: Duration::ZERO,
			names_clients: false,
			approved: false,
			organizations: 0,
			organizations_silent: false,
			organizations_slow: Duration::ZERO,
			roles: BTreeMap::new(),
			knows_people: true,
			people: vec![],
			checks: vec![],
			names: BTreeMap::new(),
			second_name: None,
		};
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
		let url = format!("http://{}", listener.local_addr()?);
		let nyxid = Self { url, state: Arc::new(Mutex::new(known)), client: reqwest::Client::new() };
		let router = Router::new()
			.route("/.well-known/jwks.json", routing::get(keys))
			.route("/oauth/introspect", routing::post(introspect))
			.route("/oauth/token", routing::post(token))
			.route("/oauth/revoke", routing::post(revoke))
			.route("/oauth/organization-memberships", routing::post(memberships))
			.route("/oauth/userinfo", routing::get(profile))
			.with_state(nyxid.clone());
		tokio::spawn(async move { axum::serve(listener, router).await });
		Ok(nyxid)
	}

	/// From now on, it uses this name in the tokens of people who sign in. A Guild that starts later is told
	/// both names.
	pub fn move_to(&self, name: &str) {
		self.state.lock().unwrap().second_name = Some(name.into());
	}

	pub fn settings(&self) -> Vec<(&'static str, String)> {
		let second = self.state.lock().unwrap().second_name.clone();
		let both = |first: &str| second.iter().fold(first.to_owned(), |all, name| format!("{all}, {name}"));
		let master = base64::engine::general_purpose::STANDARD.encode([7; 32]);
		vec![
			("GUILD_NYXID_URL", self.url.clone()),
			("GUILD_NYXID_ISSUER", both(ISSUER)),
			("GUILD_NYXID_AUDIENCE", both(AUDIENCE)),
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
			"jti": random(), "nyx_service_id": SERVICE, "principal_kind": "person",
		})
	}

	/// What the proxy says of a call that an agent key made.
	pub fn key_claims(key_id: &str, owner: &str) -> Value {
		let mut claims = Self::assertion_claims(owner);
		claims["principal_kind"] = "agent".into();
		claims["api_key_id"] = key_id.into();
		claims["owner_sub"] = owner.into();
		claims
	}

	pub fn sign(&self, claims: &Value) -> String {
		let key = self.state.lock().unwrap().keys[0].clone();
		key.sign(claims)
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

	/// Asked about this token, it names these `authorization_details` and not those in the token.
	pub fn says_details(&self, token: &str, details: Value) {
		self.state.lock().unwrap().details.insert(token.into(), details);
	}

	/// Answers every question about a token with this status and body, until it is given none.
	pub fn answer_instead(&self, instead: Option<(u16, &str)>) {
		self.state.lock().unwrap().instead = instead.map(|(status, body)| (status, body.to_owned()));
	}

	/// The person signs in at the address to which Guild sent them. Returns the code.
	pub fn approve(&self, authorize: &reqwest::Url, subject: &str) -> String {
		let given = |name: &str| Some(authorize.query_pairs().find(|(n, _)| n == name)?.1.into_owned());
		let field = |name: &str| given(name).unwrap();
		assert_eq!((&*field("response_type"), &*field("code_challenge_method")), ("code", "S256"));
		let (challenge, redirect_uri) = (field("code_challenge"), field("redirect_uri"));
		let code = random();
		let (client, nonce) = (field("client_id"), given("nonce"));
		let known = Code { client, subject: subject.into(), nonce, challenge, redirect_uri };
		self.state.lock().unwrap().codes.insert(code.clone(), known);
		code
	}

	pub fn access_lives(&self, seconds: i64) {
		self.state.lock().unwrap().lifetime = seconds;
	}

	/// New tokens count at once, and arrive after this time.
	pub fn answers_late(&self, by: Duration) {
		self.state.lock().unwrap().late = by;
	}

	/// How often it was asked for new tokens. The lists of tokens have the new ones once they are counted here.
	pub fn renewals(&self) -> usize {
		self.state.lock().unwrap().renewals
	}

	/// From now on, an ID token with these claims comes with new tokens.
	pub fn renews_with(&self, claims: Value) {
		self.state.lock().unwrap().renewed_id = Some(claims);
	}

	/// Signs those ID tokens with a key that nobody has seen before.
	pub async fn renews_with_new_key(&self) -> Outcome {
		let key = Key::new().await?;
		self.state.lock().unwrap().id_key = Some(key);
		Ok(())
	}

	/// By mistake, new tokens are of this person, whoever had the old ones.
	pub fn renews_for(&self, subject: &str) {
		self.state.lock().unwrap().renewed_for = Some(subject.into());
	}

	/// While it holds its keys, nobody who asks for them gets an answer.
	pub fn hold_keys(&self, hold: bool) {
		self.state.lock().unwrap().holds_keys = hold;
	}

	pub fn codes_tried(&self) -> usize {
		self.state.lock().unwrap().codes_tried
	}

	/// The refresh tokens that still count.
	pub fn refresh_tokens(&self) -> Vec<String> {
		self.state.lock().unwrap().refresh.keys().cloned().collect()
	}

	pub fn access_tokens(&self) -> Vec<String> {
		self.state.lock().unwrap().access.clone()
	}

	pub fn forget_refresh_tokens(&self) {
		let mut known = self.state.lock().unwrap();
		known.refresh.clear();
		known.next.clear();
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

	/// The claims of a token that the client `chat` got for one answer of a person.
	pub fn confirmed_claims(subject: &str, details: Value) -> Value {
		let mut claims = Self::claims(Some("chat"), subject);
		claims["exp"] = (jiff::Timestamp::now().as_second() + 60).into();
		claims["delegated"] = true.into();
		claims["authorization_details"] = details;
		claims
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

	pub fn remove_operator(&self, subject: &str) {
		self.state.lock().unwrap().operators.remove(subject);
	}

	/// Lets Guild ask who belongs to an organization, or not.
	pub fn allow_roles(&self, approved: bool) {
		self.state.lock().unwrap().approved = approved;
	}

	pub fn silence_organizations(&self, silent: bool) {
		self.state.lock().unwrap().organizations_silent = silent;
	}

	/// The answer is decided at once and arrives after this time.
	pub fn slow_organizations(&self, by: Duration) {
		self.state.lock().unwrap().organizations_slow = by;
	}

	/// The person's role in the organization from now on. None takes them out.
	pub fn set_role(&self, organization: &str, subject: &str, role: Option<&str>) {
		let (roles, key) = (&mut self.state.lock().unwrap().roles, (organization.to_owned(), subject.to_owned()));
		match role {
			Some(role) => drop(roles.insert(key, role.to_owned())),
			None => drop(roles.remove(&key)),
		}
	}

	/// How many checks each question about organizations had. Questions about nobody are left out. While NyxID is
	/// silent, each replica asks one every second.
	pub fn checks(&self) -> Vec<usize> {
		self.state.lock().unwrap().checks.clone()
	}

	/// An older NyxID does not know the question who can still sign in.
	pub fn knows_people(&self, knows: bool) {
		self.state.lock().unwrap().knows_people = knows;
	}

	/// Whom each question about people named.
	pub fn people(&self) -> Vec<Vec<String>> {
		self.state.lock().unwrap().people.clone()
	}

	/// A new agent key of this person, and its id.
	pub fn agent_key(&self, owner: &str) -> (String, String) {
		let (key, id) = (format!("nyxid_ag_{}", random()), random());
		self.state.lock().unwrap().agent_keys.insert(key.clone(), (id.clone(), owner.to_owned()));
		(key, id)
	}

	/// The key with this id.
	pub fn key_of(&self, id: &str) -> String {
		let state = self.state.lock().unwrap();
		state.agent_keys.iter().find(|(_, (known, _))| known == id).map(|(key, _)| key.clone()).expect("a known key")
	}

	pub fn service(&self, account: &str) -> String {
		let mut claims = Self::claims(None, account);
		claims["sa"] = true.into();
		self.sign(&claims)
	}

	pub fn silence(&self, silent: bool) {
		self.state.lock().unwrap().silent = silent;
	}

	/// The secret that Guild's own client has at NyxID from now on.
	pub fn expect_secret(&self, secret: &str) {
		self.state.lock().unwrap().secret = secret.into();
	}

	/// An older NyxID gives a client that it does not know the answer for a token that ended.
	pub fn names_clients(&self, names: bool) {
		self.state.lock().unwrap().names_clients = names;
	}

	pub fn organization_questions(&self) -> usize {
		self.state.lock().unwrap().organizations
	}

	/// The answer is decided at once and arrives after this time.
	pub fn slow(&self, by: Duration) {
		self.state.lock().unwrap().slow = by;
	}

	/// The person changes their name.
	pub fn call(&self, subject: &str, name: impl Into<Value>) {
		self.state.lock().unwrap().names.insert(subject.into(), name.into());
	}

	/// How often it was asked about a token.
	pub fn questions(&self) -> usize {
		self.state.lock().unwrap().questions
	}

	/// How many questions about this person were open at once, at most. For the agent keys of a person, it is
	/// `keys of` and the person.
	pub fn most_at_once(&self, about: &str) -> usize {
		self.state.lock().unwrap().open.get(about).map_or(0, |(_, most)| *most)
	}

	pub fn count_anew(&self) {
		self.state.lock().unwrap().open.values_mut().for_each(|(now, most)| *most = *now);
	}

	/// Holds the answer back as long as it is told to.
	async fn wait(&self, about: &str, by: Duration) {
		tokio::time::sleep(by).await;
		if let Some((now, _)) = self.state.lock().unwrap().open.get_mut(about) {
			*now -= 1;
		}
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
	while nyxid.state.lock().unwrap().holds_keys {
		tokio::time::sleep(Duration::from_millis(10)).await;
	}
	let mut known = nyxid.state.lock().unwrap();
	known.key_questions += 1;
	if known.silent {
		return Err(StatusCode::SERVICE_UNAVAILABLE);
	}
	let keys: Vec<_> = known.keys.iter().chain(&known.id_key).map(|key| key.public.clone()).collect();
	Ok(Json(json!({ "keys": keys })))
}

#[derive(serde::Deserialize)]
struct Question {
	token: String,
	client_id: String,
	client_secret: String,
	service_id: Option<String>,
}

async fn introspect(State(nyxid): State<NyxId>, Form(asked): Form<Question>) -> axum::response::Response {
	let (answer, about, slow) = {
		let mut known = nyxid.state.lock().unwrap();
		known.questions += 1;
		if known.silent {
			return StatusCode::SERVICE_UNAVAILABLE.into_response();
		}
		let payload = asked.token.split('.').nth(1).and_then(|part| URL_SAFE_NO_PAD.decode(part).ok());
		let claims: Value = payload.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
		let subject = claims["sub"].as_str().unwrap_or_default();
		let about = match known.agent_keys.get(&asked.token) {
			Some((_, owner)) => format!("keys of {owner}"),
			None => subject.to_owned(),
		};
		let trusted = asked.client_id == "guild" && asked.client_secret == known.secret;
		if !trusted && known.names_clients {
			return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "invalid_client" }))).into_response();
		}
		known.opens(&about);
		let withdrawn = known.revoked.contains(subject) || known.revoked_tokens.contains(&asked.token);
		let answer = if !trusted || withdrawn {
			json!({ "active": false })
		} else if asked.token.starts_with("nyxid_ag_") {
			let key = known.agent_keys.get(&asked.token).filter(|_| asked.service_id.as_deref() == Some(SERVICE));
			match key.filter(|(_, owner)| !known.revoked.contains(owner)) {
				Some((id, owner)) => {
					json!({ "active": true, "sub": owner, "token_type": "api_key", "aud": SERVICE, "jti": id })
				}
				None => json!({ "active": false }),
			}
		} else {
			let roles: &[&str] = if known.operators.contains(subject) { &["guild-operator"] } else { &[] };
			let mut said =
				json!({ "active": true, "sub": subject, "token_type": claims["token_type"], "roles": roles });
			if let Some(details) = known.details.get(&asked.token).or(claims.get("authorization_details")) {
				said["authorization_details"] = details.clone();
			}
			if claims["scope"].as_str().unwrap_or_default().split(' ').any(|scope| scope == "profile") {
				said["name"] = known.name(subject);
			}
			said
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
		(answer, about, known.slow)
	};
	nyxid.wait(&about, slow).await;
	answer
}

async fn token(
	State(nyxid): State<NyxId>,
	Form(asked): Form<BTreeMap<String, String>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
	let refused = |why: &str| Err((StatusCode::BAD_REQUEST, Json(json!({ "error": why }))));
	let field = |name: &str| asked.get(name).cloned().unwrap_or_default();
	let client = field("client_id");
	let refresh = format!("refresh-{}", random());
	let now = jiff::Timestamp::now().as_second();
	let (subject, other, refresh, access, lifetime, slow) = {
		let mut known = nyxid.state.lock().unwrap();
		if known.silent {
			return Err((StatusCode::SERVICE_UNAVAILABLE, Json(Value::Null)));
		}
		if !["board", "runner"].contains(&&*client) || asked.contains_key("client_secret") {
			return refused("invalid_client");
		}
		let (subject, other, refresh) = if field("grant_type") == "refresh_token" {
			let other = known.renewed_id.clone();
			known.renewals += 1;
			let mut old = field("refresh_token");
			// Whoever did not hear the answer asks again, and gets what is newest now.
			let again = known.next.contains_key(&old);
			while let Some(next) = known.next.get(&old) {
				old = next.clone();
			}
			let (subject, refresh) = match known.refresh.get(&old).cloned() {
				Some((theirs, subject)) if theirs == client && again => (subject, old),
				Some((theirs, subject)) if theirs == client => {
					known.refresh.remove(&old);
					known.next.insert(old, refresh.clone());
					(subject, refresh)
				}
				_ => return refused("invalid_grant"),
			};
			(known.renewed_for.clone().unwrap_or(subject), other, refresh)
		} else {
			known.codes_tried += 1;
			let proof = URL_SAFE_NO_PAD.encode(<Sha256 as sha2::Digest>::digest(field("code_verifier")));
			let right = |code: &Code| {
				(&code.challenge, &code.redirect_uri, &code.client) == (&proof, &field("redirect_uri"), &client)
			};
			match known.codes.remove(&field("code")).filter(right) {
				Some(code) => (code.subject, code.nonce.map(|nonce| json!({ "nonce": nonce })), refresh),
				None => return refused("invalid_grant"),
			}
		};
		known.refresh.insert(refresh.clone(), (client.clone(), subject.clone()));
		let mut claims = NyxId::claims(Some(&client), &subject);
		claims["name"] = "Someone in a token".into();
		claims["scope"] = "openid profile".into();
		claims["exp"] = (now + known.lifetime).into();
		if let Some(name) = &known.second_name {
			claims["iss"] = name.clone().into();
			claims["aud"] = name.clone().into();
		}
		let access = known.keys[0].sign(&claims);
		known.access.push(access.clone());
		(subject, other, refresh, access, known.lifetime, known.slow + known.late)
	};
	let mut answer = json!({
		"access_token": access, "refresh_token": refresh, "expires_in": lifetime, "token_type": "Bearer",
	});
	if let Some(other) = other {
		// The runner is told one address for NyxID, which is then the issuer too.
		let first = if client == "runner" { &*nyxid.url } else { ISSUER };
		let (name, issuer) = {
			let known = nyxid.state.lock().unwrap();
			(known.name(&subject), known.second_name.clone().unwrap_or_else(|| first.to_owned()))
		};
		let mut claims = json!({
			"iss": issuer, "aud": client, "sub": subject, "name": name, "iat": now, "exp": now + 300,
		});
		claims.as_object_mut().unwrap().extend(other.as_object().unwrap().clone());
		let known = nyxid.state.lock().unwrap();
		answer["id_token"] = known.id_key.as_ref().unwrap_or(&known.keys[0]).sign(&claims).into();
	}
	tokio::time::sleep(slow).await;
	Ok(Json(answer))
}

async fn revoke(State(nyxid): State<NyxId>, Form(asked): Form<BTreeMap<String, String>>) -> StatusCode {
	let mut known = nyxid.state.lock().unwrap();
	if known.silent {
		return StatusCode::SERVICE_UNAVAILABLE;
	}
	known.refresh.remove(&asked["token"]);
	StatusCode::OK
}

async fn memberships(
	State(nyxid): State<NyxId>,
	headers: axum::http::HeaderMap,
	Json(asked): Json<Value>,
) -> axum::response::Response {
	let slow = nyxid.state.lock().unwrap().organizations_slow;
	let answer = roles(&nyxid, &headers, &asked);
	tokio::time::sleep(slow).await;
	answer
}

fn roles(nyxid: &NyxId, headers: &axum::http::HeaderMap, asked: &Value) -> axum::response::Response {
	let mut known = nyxid.state.lock().unwrap();
	known.organizations += 1;
	let basic = base64::engine::general_purpose::STANDARD.encode(format!("guild:{}", known.secret));
	if headers.get("authorization").is_none_or(|sent| sent != format!("Basic {basic}").as_str()) {
		if known.organizations_silent {
			return StatusCode::SERVICE_UNAVAILABLE.into_response();
		}
		return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "invalid_client" }))).into_response();
	}
	if !known.approved {
		let status = if known.silent { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::FORBIDDEN };
		return status.into_response();
	}
	let checks = asked["checks"].as_array().cloned().unwrap_or_default();
	let whole = checks.iter().all(|check| ["organization_id", "subject"].iter().all(|name| check[*name] != ""));
	let people = asked["people"].as_array().filter(|_| known.knows_people).cloned().unwrap_or_default();
	let people: Vec<String> = people.iter().map(|subject| subject.as_str().unwrap_or_default().to_owned()).collect();
	if !(1..=100).contains(&(checks.len() + people.len())) || !whole {
		return StatusCode::BAD_REQUEST.into_response();
	}
	if people.is_empty() {
		if checks.iter().any(|check| check["subject"] != NOBODY) {
			known.checks.push(checks.len());
		}
	} else {
		known.people.push(people.clone());
	}
	if known.silent || known.organizations_silent {
		return StatusCode::SERVICE_UNAVAILABLE.into_response();
	}
	let answer = checks.into_iter().map(|mut check| {
		let text = |name: &str| check[name].as_str().unwrap_or_default().to_owned();
		let role = known.roles.get(&(text("organization_id"), text("subject"))).cloned();
		check["role"] = role.into();
		check
	});
	let mut answer = json!({ "memberships": answer.collect::<Vec<_>>() });
	if known.knows_people {
		let people = people.iter().map(|who| json!({ "subject": who, "active": !known.revoked.contains(who) }));
		answer["people"] = people.collect();
	}
	Json(answer).into_response()
}

async fn profile(State(nyxid): State<NyxId>, headers: axum::http::HeaderMap) -> axum::response::Response {
	let token = headers.get("authorization").and_then(|sent| sent.to_str().ok()?.strip_prefix("Bearer "));
	let payload = token.and_then(|token| URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok());
	let claims: Value = payload.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
	let subject = claims["sub"].as_str().unwrap_or_default();
	let (answer, slow) = {
		let mut known = nyxid.state.lock().unwrap();
		if known.silent {
			return StatusCode::SERVICE_UNAVAILABLE.into_response();
		}
		known.opens(subject);
		let mut answer = json!({ "sub": subject, "name": known.name(subject), "email": "someone@example.com" });
		if known.approved {
			let theirs = known.roles.iter().filter(|((_, person), _)| person == subject);
			let theirs =
				theirs.map(|((id, _), role)| json!({ "org_id": id, "role": role, "name": format!("The {id}") }));
			answer["org_memberships"] = theirs.collect();
		}
		(answer, known.slow)
	};
	nyxid.wait(subject, slow).await;
	Json(answer).into_response()
}
