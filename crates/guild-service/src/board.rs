//! The web board: its files, and the sign-in of the people who use it.
//!
//! The browser holds a random cookie and nothing else. NyxID's tokens stay here, sealed. A request with
//! the cookie goes on with the session's access token, so it passes every check that a token passes, and
//! the board can do nothing that the person could not do with a token.

use std::{collections::BTreeMap, path::Path, time::Duration};

use axum::{
	body::{Body, Bytes},
	extract::State,
	http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header},
	response::Response,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use guild_contract::error::ErrorCode;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use url::{Position, Url};
use zeroize::Zeroizing;

use crate::{
	app::Shared,
	auth::Caller,
	background::in_time,
	docs::SessionDoc,
	fault::{Fault, refuse, unavailable},
	nyxid::NyxId,
	vault::{random, sha256},
};

/// `__Host-` keeps a neighbouring host name from setting or reading them.
const SESSION: &str = "__Host-guild_session";
const SIGN_IN: &str = "__Host-guild_sign_in";
/// How long someone may take to sign in at NyxID.
const SIGN_IN_SECONDS: u32 = 600;
const DAY_MS: i64 = 86_400_000;
/// A session ends this long after its last use.
const UNUSED_MS: i64 = 7 * DAY_MS;
/// And this long after its start, however much it is used.
const LONGEST_MS: i64 = 30 * DAY_MS;
/// An access token is replaced this long before it expires.
const EARLY_MS: i64 = 30_000;
/// While one request replaces the tokens, no other one does. Longer than NyxID may take to answer.
const RENEWAL_MS: i64 = 8_000;
const LOOK_AGAIN: Duration = Duration::from_millis(100);
/// How long a request waits for new tokens.
const LONGEST_WAIT: Duration = Duration::from_secs(10);
/// Anyone can ask to finish a sign-in, and each one is a question to NyxID.
const SIGN_INS_AT_ONCE: usize = 16;
const LONGEST_RETURN: usize = 1500;
const LONGEST_NAME: usize = 100;

const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; font-src 'self'; \
	connect-src 'self'; manifest-src 'self'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'; \
	require-trusted-types-for 'script'; trusted-types 'none'";

pub struct Settings {
	/// Where people open the board, without a slash at the end.
	pub origin: String,
	pub client_id: String,
	/// None for a public client.
	pub client_secret: Option<Zeroizing<String>>,
}

pub struct Board {
	settings: Settings,
	files: BTreeMap<String, File>,
	room: Semaphore,
}

struct File {
	kind: &'static str,
	body: Bytes,
	/// The same, packed with Brotli.
	packed: Option<Bytes>,
}

/// What a session seals.
#[derive(Serialize, Deserialize)]
struct Tokens {
	access: Zeroizing<String>,
	refresh: Option<Zeroizing<String>>,
	/// What NyxID calls the person.
	name: Option<String>,
}

#[derive(Deserialize)]
struct Granted {
	access_token: Zeroizing<String>,
	refresh_token: Option<Zeroizing<String>>,
	expires_in: i64,
}

enum Grant {
	Given(Granted),
	/// The code or token does not count, or no longer.
	Over,
	/// NyxID refuses for a reason that lies in the settings.
	Wrong,
	Silent,
}

/// Why someone is not signed in. The page has a text for each.
#[derive(Clone, Copy)]
enum Problem {
	Canceled,
	Expired,
	Refused,
	Unavailable,
}

impl Problem {
	fn word(self) -> &'static str {
		match self {
			Self::Canceled => "canceled",
			Self::Expired => "expired",
			Self::Refused => "refused",
			Self::Unavailable => "unavailable",
		}
	}
}

impl From<Fault> for Problem {
	fn from(fault: Fault) -> Self {
		match fault {
			Fault::Refused(refusal) if refusal.code == ErrorCode::Unauthenticated => Self::Refused,
			_ => Self::Unavailable,
		}
	}
}

fn now_ms() -> i64 {
	jiff::Timestamp::now().as_millisecond()
}

fn signed_out() -> Fault {
	refuse(ErrorCode::Unauthenticated, "Nobody is signed in here.")
}

impl Board {
	/// Reads every file at once, so that a request never waits for a disk.
	pub fn open(settings: Settings, folder: &Path) -> Result<Self, String> {
		let mut files = BTreeMap::new();
		read(folder, "", &mut files).map_err(|error| format!("the files of the board: {error}"))?;
		if !files.contains_key("/index.html") {
			return Err("the files of the board have no index.html".into());
		}
		Ok(Self { settings, files, room: Semaphore::new(SIGN_INS_AT_ONCE) })
	}

	fn return_address(&self) -> String {
		format!("{}/auth/callback", self.settings.origin)
	}

	/// A page of the board, or its first page for anything else.
	fn local(&self, wanted: Option<&str>) -> String {
		let inside = |wanted: &str| {
			let url = Url::parse(&self.settings.origin).ok()?.join(wanted).ok()?;
			let inside =
				url.origin().ascii_serialization() == self.settings.origin && !url.path().starts_with("/auth/");
			(inside && url[Position::BeforePath..].len() <= LONGEST_RETURN)
				.then(|| url[Position::BeforePath..].to_owned())
		};
		wanted.and_then(inside).unwrap_or_else(|| "/".to_owned())
	}

	/// The cookie comes by itself with any request to this host, so a change must also prove that the
	/// board's own page sent it. A page cannot choose these two headers.
	fn check_sender(&self, headers: &HeaderMap, changes: bool) -> Result<(), Fault> {
		let own_site = headers.get("sec-fetch-site").is_none_or(|site| site == "same-origin" || site == "none");
		let own_page = headers.get(header::ORIGIN).is_some_and(|origin| origin == self.settings.origin.as_str());
		if own_site && (own_page || !changes) {
			return Ok(());
		}
		Err(refuse(ErrorCode::Forbidden, "This request did not come from a page of the board."))
	}

	async fn ask(&self, nyxid: &NyxId, fields: &[(&str, &str)]) -> Grant {
		let mut form = vec![("client_id", self.settings.client_id.as_str())];
		form.extend(self.settings.client_secret.as_ref().map(|secret| ("client_secret", secret.as_str())));
		form.extend(fields);
		let Some((status, body)) = nyxid.send_form("/oauth/token", &form).await else { return Grant::Silent };
		if status.is_success() {
			return serde_json::from_slice(&body).map_or(Grant::Silent, Grant::Given);
		}
		#[derive(Deserialize)]
		struct Refusal {
			error: String,
		}
		let error = serde_json::from_slice::<Refusal>(&body).map(|refusal| refusal.error).unwrap_or_default();
		match status.as_u16() {
			_ if error == "invalid_grant" => Grant::Over,
			408 | 429 | 500.. => Grant::Silent,
			_ => {
				tracing::warn!(%status, "NyxID refuses the client of the board. Check its id, secret and address");
				Grant::Wrong
			}
		}
	}
}

fn read(folder: &Path, at: &str, files: &mut BTreeMap<String, File>) -> std::io::Result<()> {
	for entry in std::fs::read_dir(folder)? {
		let entry = entry?;
		let Ok(name) = entry.file_name().into_string() else { continue };
		let at = format!("{at}/{name}");
		if entry.file_type()?.is_dir() {
			read(&entry.path(), &at, files)?;
			continue;
		}
		let kind = match name.rsplit_once('.').map_or("", |(_, end)| end) {
			"html" => "text/html; charset=utf-8",
			"js" => "text/javascript; charset=utf-8",
			"css" => "text/css; charset=utf-8",
			"svg" => "image/svg+xml",
			"png" => "image/png",
			"webmanifest" => "application/manifest+json",
			"woff2" => "font/woff2",
			_ => continue,
		};
		let packed = std::fs::read(folder.join(format!("{name}.br"))).ok().map(Bytes::from);
		files.insert(at, File { kind, body: std::fs::read(entry.path())?.into(), packed });
	}
	Ok(())
}

/// The one value of a cookie. Two of the same name are none, because nobody can tell which is ours.
fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
	let all = headers.get_all(header::COOKIE).iter().filter_map(|value| value.to_str().ok());
	let mut values = all.flat_map(|value| value.split(';')).filter_map(|pair| pair.trim().split_once('='));
	let mut own = values.by_ref().filter(|(other, _)| *other == name).map(|(_, value)| value);
	own.next().filter(|_| own.next().is_none())
}

fn set_cookie(response: &mut Response, name: &str, value: &str, seconds: i64, same_site: &str) {
	let text = format!("{name}={value}; Path=/; Max-Age={seconds}; Secure; HttpOnly; SameSite={same_site}");
	if let Ok(text) = HeaderValue::from_str(&text) {
		response.headers_mut().append(header::SET_COOKIE, text);
	}
}

/// Where a session is stored. The cookie itself is stored nowhere.
fn session_key(headers: &HeaderMap) -> Option<String> {
	let token = cookie(headers, SESSION)?;
	(token.len() == 43 && token.is_ascii()).then(|| sha256(&[b"board session", token.as_bytes()]))
}

fn secret() -> String {
	URL_SAFE_NO_PAD.encode(random::<32>())
}

/// `state` and the PKCE verifier both come from the one secret in the sign-in cookie.
fn derive(purpose: &str, secret: &str) -> String {
	sha256(&[purpose.as_bytes(), secret.as_bytes()])
}

/// Adds the session's access token to a request that has the cookie and no other sign-in. Returns what
/// NyxID calls the person.
pub async fn sign_in_by_cookie(app: &Shared, headers: &mut HeaderMap, changes: bool) -> Result<Option<String>, Fault> {
	let Some(board) = &app.board else { return Ok(None) };
	if headers.contains_key(header::AUTHORIZATION) || headers.contains_key(crate::auth::ASSERTION_HEADER) {
		return Ok(None);
	}
	let Some(key) = session_key(headers) else { return Ok(None) };
	board.check_sender(headers, changes)?;
	let tokens = current(app, &key).await?;
	let bearer = Zeroizing::new(format!("Bearer {}", *tokens.access));
	let mut bearer = HeaderValue::from_str(&bearer).map_err(|_| signed_out())?;
	bearer.set_sensitive(true);
	headers.insert(header::AUTHORIZATION, bearer);
	Ok(tokens.name)
}

async fn load(app: &Shared, key: &str) -> Result<Option<(SessionDoc, Tokens)>, Fault> {
	let doc = in_time(async { app.store.begin().await?.get::<SessionDoc>(key).await }).await?;
	let Some(doc) = doc.filter(|doc| !doc.ended && doc.expires_ms > now_ms()) else { return Ok(None) };
	let text = Zeroizing::new(app.keys.open::<SessionDoc>(&app.store, key, &doc.sealed_tokens).await?);
	let tokens = serde_json::from_str(&text).map_err(Fault::internal)?;
	Ok(Some((doc, tokens)))
}

/// Changes a session that is still open. Returns false if it has ended.
async fn change(app: &Shared, key: &str, mut change: impl FnMut(&mut SessionDoc)) -> Result<bool, Fault> {
	for _ in 0..5 {
		let done = in_time(async {
			let mut tx = app.store.begin().await?;
			let Some(mut doc) = tx.get::<SessionDoc>(key).await?.filter(|doc| !doc.ended) else { return Ok(false) };
			change(&mut doc);
			tx.put(&doc).await?;
			tx.commit().await?;
			Ok(true)
		});
		match done.await {
			Err(Fault::Conflict) => tokio::time::sleep(Duration::from_millis(5)).await,
			done => return done,
		}
	}
	Err(unavailable("Too many changes happened at once. Try again."))
}

fn seal(app: &Shared, key: &str, tokens: &Tokens) -> Result<String, Fault> {
	let text = Zeroizing::new(serde_json::to_string(tokens).map_err(Fault::internal)?);
	app.keys.seal::<SessionDoc>(key, &text)
}

/// The tokens of a session, with an access token that still counts for a while.
async fn current(app: &Shared, key: &str) -> Result<Tokens, Fault> {
	let gives_up = tokio::time::Instant::now() + LONGEST_WAIT;
	loop {
		let (doc, tokens) = load(app, key).await?.ok_or_else(signed_out)?;
		let left = doc.access_expires_ms - now_ms();
		if left > EARLY_MS || (left > 0 && doc.renewing_until_ms > now_ms()) {
			return Ok(tokens);
		}
		if doc.renewing_until_ms <= now_ms() {
			// It goes on when the browser leaves, because NyxID takes a refresh token only once.
			let renewed = tokio::spawn(renew(app.clone(), key.to_owned(), doc, tokens)).await;
			match renewed.map_err(Fault::internal)? {
				// The new ones count at once, also if NyxID gives them less time than `EARLY_MS`.
				Ok(true) => return Ok(load(app, key).await?.ok_or_else(signed_out)?.1),
				// Another request has begun to replace them.
				Err(Fault::Conflict) => {}
				// Without new ones, the old one goes on to its end.
				_ if left > 0 => return Ok(load(app, key).await?.ok_or_else(signed_out)?.1),
				Ok(false) => return Err(signed_out()),
				Err(fault) => return Err(fault),
			}
		}
		if tokio::time::Instant::now() > gives_up {
			return Err(refuse(ErrorCode::IdentityUnavailable, "NyxID does not answer. Try again."));
		}
		tokio::time::sleep(LOOK_AGAIN).await;
	}
}

/// Gets new tokens for a session. Returns false if nobody is signed in any more.
async fn renew(app: Shared, key: String, seen: SessionDoc, tokens: Tokens) -> Result<bool, Fault> {
	let (Some(board), Some(nyxid)) = (&app.board, app.identity.nyxid()) else { return Ok(false) };
	let Some(refresh) = &tokens.refresh else { return Ok(false) };
	let asked_ms = now_ms();
	in_time(async {
		let mut tx = app.store.begin().await?;
		let doc = tx.get::<SessionDoc>(&key).await?.filter(|doc| !doc.ended).ok_or_else(signed_out)?;
		if doc.renewing_until_ms != seen.renewing_until_ms || doc.access_expires_ms != seen.access_expires_ms {
			return Err(Fault::Conflict);
		}
		tx.put(&SessionDoc { renewing_until_ms: asked_ms + RENEWAL_MS, ..doc }).await?;
		tx.commit().await
	})
	.await?;
	let silent = || refuse(ErrorCode::IdentityUnavailable, "NyxID does not answer. Try again.");
	match board.ask(nyxid, &[("grant_type", "refresh_token"), ("refresh_token", refresh)]).await {
		Grant::Given(granted) => {
			let refresh = granted.refresh_token.or(tokens.refresh);
			let new = Tokens { access: granted.access_token, refresh, name: tokens.name };
			let sealed = seal(&app, &key, &new)?;
			let kept = change(&app, &key, |doc| {
				doc.sealed_tokens.clone_from(&sealed);
				doc.access_expires_ms = asked_ms + granted.expires_in.saturating_mul(1000);
				doc.expires_ms = (asked_ms + UNUSED_MS).min(doc.created_ms + LONGEST_MS);
				doc.renewing_until_ms = 0;
			});
			let kept = kept.await?;
			if !kept {
				withdraw(board, nyxid, &new).await;
			}
			Ok(kept)
		}
		Grant::Over => {
			end(&app, &key).await?;
			Ok(false)
		}
		Grant::Wrong => {
			change(&app, &key, |doc| doc.renewing_until_ms = 0).await?;
			Ok(false)
		}
		Grant::Silent => {
			change(&app, &key, |doc| doc.renewing_until_ms = 0).await?;
			Err(silent())
		}
	}
}

/// Ends a session and forgets its tokens. The database deletes the rest soon after.
async fn end(app: &Shared, key: &str) -> Result<(), Fault> {
	let nothing = app.keys.seal::<SessionDoc>(key, "")?;
	let ended = |doc: &mut SessionDoc| {
		doc.sealed_tokens.clone_from(&nothing);
		doc.ended = true;
		doc.expires_ms = now_ms();
	};
	change(app, key, ended).await.map(drop)
}

/// NyxID gives no new access token for this sign-in any more. If it does not hear this, the refresh token
/// is lost anyway, because Guild was the only one that had it.
async fn withdraw(board: &Board, nyxid: &NyxId, tokens: &Tokens) {
	let Some(refresh) = &tokens.refresh else { return };
	let mut form = vec![("client_id", board.settings.client_id.as_str()), ("token", refresh.as_str())];
	form.push(("token_type_hint", "refresh_token"));
	form.extend(board.settings.client_secret.as_ref().map(|secret| ("client_secret", secret.as_str())));
	if nyxid.send_form("/oauth/revoke", &form).await.is_none_or(|(status, _)| !status.is_success()) {
		tracing::info!("NyxID did not confirm a sign-out");
	}
}

fn query<T: DeserializeOwned + Default>(uri: &Uri) -> T {
	serde_urlencoded::from_str(uri.query().unwrap_or_default()).unwrap_or_default()
}

fn go_to(address: &str) -> Response {
	let mut response = Response::new(Body::empty());
	*response.status_mut() = StatusCode::SEE_OTHER;
	if let Ok(address) = HeaderValue::from_str(address) {
		response.headers_mut().insert(header::LOCATION, address);
	}
	response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	response
}

/// What Guild asks to know about the person. NyxID refuses the whole sign-in if the client may not have one of
/// these.
const SCOPES: &str = "openid profile org_memberships:read";

/// Sends the browser to NyxID.
pub async fn sign_in(State(app): State<Shared>, uri: Uri) -> Response {
	#[derive(Deserialize, Default)]
	struct Wanted {
		return_to: Option<String>,
	}
	let (Some(board), Some(nyxid)) = (&app.board, app.identity.nyxid()) else { return crate::http::unknown().await };
	let back = board.local(query::<Wanted>(&uri).return_to.as_deref());
	let secret = secret();
	let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(derive("verifier", &secret)));
	let fields = [
		("response_type", "code"),
		("client_id", &board.settings.client_id),
		("redirect_uri", &board.return_address()),
		("scope", SCOPES),
		("state", &derive("state", &secret)),
		("code_challenge", &challenge),
		("code_challenge_method", "S256"),
	];
	let fields = serde_urlencoded::to_string(fields).unwrap_or_default();
	let mut response = go_to(&format!("{}/oauth/authorize?{fields}", nyxid.url()));
	let value = format!("{secret}.{}", URL_SAFE_NO_PAD.encode(back));
	// NyxID sends the browser back from another site, and a strict cookie would stay behind.
	set_cookie(&mut response, SIGN_IN, &value, SIGN_IN_SECONDS.into(), "Lax");
	response
}

#[derive(Deserialize, Default)]
struct Answer {
	code: Option<Zeroizing<String>>,
	state: Option<String>,
	error: Option<String>,
}

/// NyxID sends the browser back to here.
pub async fn callback(State(app): State<Shared>, uri: Uri, headers: HeaderMap) -> Response {
	let Some(board) = &app.board else { return crate::http::unknown().await };
	let started = cookie(&headers, SIGN_IN).and_then(|value| value.split_once('.'));
	let back = started.and_then(|(_, back)| String::from_utf8(URL_SAFE_NO_PAD.decode(back).ok()?).ok());
	let back = board.local(back.as_deref());
	let answer: Answer = query(&uri);
	let outcome = match started {
		Some((secret, _)) if answer.state.as_deref() == Some(&*derive("state", secret)) => {
			match (answer.error.as_deref(), answer.code) {
				(Some("access_denied"), _) => Err(Problem::Canceled),
				(None, Some(code)) => {
					let task = tokio::spawn(begin(app.clone(), code, derive("verifier", secret)));
					task.await.unwrap_or(Err(Problem::Unavailable))
				}
				_ => Err(Problem::Refused),
			}
		}
		// It took too long, or another sign-in began since, or someone else sent this address.
		_ => Err(Problem::Expired),
	};
	let result = outcome.as_ref().map_or_else(|problem| problem.word(), |_| "signed_in");
	metrics::counter!("guild_board_sign_ins_total", "result" => result).increment(1);
	let mut response = match outcome {
		Ok(token) => {
			let mut response = go_to(&back);
			set_cookie(&mut response, SESSION, &token, LONGEST_MS / 1000, "Strict");
			response
		}
		Err(problem) => {
			let fields = [("problem", problem.word()), ("return_to", &back)];
			go_to(&format!("/sign-in?{}", serde_urlencoded::to_string(fields).unwrap_or_default()))
		}
	};
	set_cookie(&mut response, SIGN_IN, "", 0, "Lax");
	response
}

/// Trades the code for tokens and stores a session. Returns the value of its cookie.
async fn begin(app: Shared, code: Zeroizing<String>, verifier: String) -> Result<String, Problem> {
	let (Some(board), Some(nyxid)) = (&app.board, app.identity.nyxid()) else { return Err(Problem::Unavailable) };
	let _room = board.room.try_acquire().map_err(|_| Problem::Unavailable)?;
	let asked_ms = now_ms();
	let address = board.return_address();
	let fields = [
		("grant_type", "authorization_code"),
		("code", &*code),
		("redirect_uri", &address),
		("code_verifier", &verifier),
	];
	let granted = match board.ask(nyxid, &fields).await {
		Grant::Given(granted) => granted,
		Grant::Over => return Err(Problem::Expired),
		Grant::Wrong => return Err(Problem::Refused),
		Grant::Silent => return Err(Problem::Unavailable),
	};
	let mut headers = HeaderMap::new();
	let bearer = Zeroizing::new(format!("Bearer {}", *granted.access_token));
	headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&bearer).map_err(|_| Problem::Refused)?);
	let caller: Caller = nyxid.verify(&headers, true).await?;
	if !caller.person_present {
		return Err(Problem::Refused);
	}
	let name = nyxid.name(&granted.access_token, &caller.subject).await;
	let name = name.map(|name| name.trim().chars().take(LONGEST_NAME).collect::<String>()).filter(|n| !n.is_empty());
	let tokens = Tokens { access: granted.access_token, refresh: granted.refresh_token, name };
	let token = secret();
	let key = sha256(&[b"board session", token.as_bytes()]);
	let doc = SessionDoc {
		sealed_tokens: seal(&app, &key, &tokens)?,
		key,
		subject: caller.subject,
		created_ms: asked_ms,
		access_expires_ms: asked_ms + granted.expires_in.saturating_mul(1000),
		expires_ms: asked_ms + UNUSED_MS,
		renewing_until_ms: 0,
		ended: false,
	};
	let stored = in_time(async {
		let mut tx = app.store.begin().await?;
		tx.put(&doc).await?;
		tx.commit().await
	});
	stored.await?;
	Ok(token)
}

/// Says who is signed in on this browser.
pub async fn session(State(app): State<Shared>, headers: HeaderMap) -> Response {
	#[derive(Serialize)]
	struct Session {
		name: Option<String>,
	}
	let Some(board) = &app.board else { return crate::http::unknown().await };
	let outcome = async {
		let key = session_key(&headers).ok_or_else(signed_out)?;
		board.check_sender(&headers, false)?;
		let (_, tokens) = load(&app, &key).await?.ok_or_else(signed_out)?;
		crate::cx::Reply::json(200, &Session { name: tokens.name })
	};
	crate::http::answer(outcome.await)
}

pub async fn sign_out(State(app): State<Shared>, headers: HeaderMap) -> Response {
	let (Some(board), Some(nyxid)) = (&app.board, app.identity.nyxid()) else { return crate::http::unknown().await };
	let outcome = async {
		board.check_sender(&headers, true)?;
		if let Some(key) = session_key(&headers)
			&& let Some((_, tokens)) = load(&app, &key).await?
		{
			end(&app, &key).await?;
			withdraw(board, nyxid, &tokens).await;
		}
		Ok(crate::cx::Reply::empty())
	};
	let outcome = outcome.await;
	let ended = outcome.is_ok();
	let mut response = crate::http::answer(outcome);
	if ended {
		set_cookie(&mut response, SESSION, "", 0, "Strict");
	}
	response
}

/// A file of the board. Any other address that a browser opens is a page, and the program in
/// `index.html` shows it.
pub async fn page(State(app): State<Shared>, method: Method, uri: Uri, headers: HeaderMap) -> Response {
	let Some(board) = &app.board else { return crate::http::unknown().await };
	let path = uri.path();
	let accepts = |name: HeaderName, wanted: &str| {
		let values = headers.get_all(name);
		values.iter().filter_map(|value| value.to_str().ok()).any(|value| value.contains(wanted))
	};
	let service = ["/v1/", "/auth/", "/assets/"].iter().any(|start| path.starts_with(start));
	let file = match board.files.get(path) {
		_ if !matches!(method, Method::GET | Method::HEAD) => None,
		Some(file) => Some(file),
		None if !service && accepts(header::ACCEPT, "text/html") => board.files.get("/index.html"),
		None => None,
	};
	let Some(file) = file else { return crate::http::unknown().await };
	let packed = file.packed.as_ref().filter(|_| accepts(header::ACCEPT_ENCODING, "br"));
	let mut response = Response::new(Body::from(packed.unwrap_or(&file.body).clone()));
	let headers = response.headers_mut();
	if packed.is_some() {
		headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
	}
	headers.insert(header::VARY, HeaderValue::from_static("accept, accept-encoding"));
	headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(file.kind));
	// The names in `assets` change with what is in them.
	let kept = if path.starts_with("/assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
	headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(kept));
	headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(POLICY));
	headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
	headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
	let same = HeaderValue::from_static("same-origin");
	headers.insert(HeaderName::from_static("cross-origin-opener-policy"), same.clone());
	headers.insert(HeaderName::from_static("cross-origin-resource-policy"), same);
	let none = HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=()");
	headers.insert(HeaderName::from_static("permissions-policy"), none);
	if board.settings.origin.starts_with("https:") {
		headers.insert(header::STRICT_TRANSPORT_SECURITY, HeaderValue::from_static("max-age=31536000"));
	}
	response
}

#[cfg(test)]
mod tests {
	use super::*;

	fn board() -> Board {
		let settings = Settings { origin: "https://guild.test".into(), client_id: "board".into(), client_secret: None };
		Board { settings, files: BTreeMap::new(), room: Semaphore::new(1) }
	}

	#[test]
	fn a_sign_in_returns_only_to_a_page_of_the_board() {
		let board = board();
		for (wanted, expected) in [
			("/w/wsp_1?tab=people#top", "/w/wsp_1?tab=people#top"),
			("w/wsp_1", "/w/wsp_1"),
			("https://guild.test/new", "/new"),
			("https://other.test/new", "/"),
			("//other.test/new", "/"),
			("/\\other.test/new", "/"),
			("javascript:alert(1)", "/"),
			("/auth/sign-in", "/"),
			("/a/../auth/sign-in", "/"),
			("", "/"),
		] {
			assert_eq!(board.local(Some(wanted)), expected, "{wanted}");
		}
		assert_eq!(board.local(Some(&"a".repeat(LONGEST_RETURN + 1))), "/");
		assert_eq!(board.local(None), "/");
	}

	#[test]
	fn a_change_must_come_from_a_page_of_the_board() {
		let board = board();
		let check = |origin: Option<&'static str>, site: Option<&'static str>, changes| {
			let mut headers = HeaderMap::new();
			origin.map(|value| headers.insert("origin", HeaderValue::from_static(value)));
			site.map(|value| headers.insert("sec-fetch-site", HeaderValue::from_static(value)));
			board.check_sender(&headers, changes).is_ok()
		};
		let own = Some("https://guild.test");
		assert!(check(own, Some("same-origin"), true) && check(own, None, true));
		assert!(check(None, None, false) && check(None, Some("same-origin"), false));
		for origin in [None, Some("null"), Some("https://a.guild.test"), Some("http://guild.test")] {
			assert!(!check(origin, None, true), "{origin:?}");
		}
		for site in ["same-site", "cross-site"] {
			assert!(!check(own, Some(site), true) && !check(None, Some(site), false), "{site}");
		}
	}

	#[test]
	fn a_cookie_that_comes_twice_does_not_count() {
		let read = |values: &[&'static str]| {
			let mut headers = HeaderMap::new();
			for value in values {
				headers.append("cookie", HeaderValue::from_static(value));
			}
			cookie(&headers, "a").map(str::to_owned)
		};
		assert_eq!(read(&["b=1; a=2;c=3"]).as_deref(), Some("2"));
		assert_eq!(read(&["b=1", "a=2"]).as_deref(), Some("2"));
		assert_eq!(read(&["a=1; a=2"]), None);
		assert_eq!(read(&["a=1", "a=1"]), None);
		assert_eq!(read(&["aa=1"]), None);
	}
}
