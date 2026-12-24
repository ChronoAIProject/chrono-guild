//! What NyxID says about a caller. It is the only authority on who someone is. Guild remembers a yes for
//! at most 30 seconds, and a clear ends that at once.

use std::{
	collections::{BTreeSet, HashMap},
	sync::{
		Arc, Mutex,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
	time::{Duration, Instant},
};

use axum::http::HeaderMap;
use guild_contract::{error::ErrorCode, org::OrganizationRole};
use guild_valkey::{Answers, Everything, Place, Valkey};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, jwk::JwkSet};
use serde::{Deserialize, de::DeserializeOwned};
use tokio::sync::{OnceCell, Semaphore};

use crate::{
	auth::{ASSERTION_HEADER, AgentKey, Called, Caller, Named, display_name},
	fault::{Fault, refuse},
	memberships::Memberships,
	vault::sha256,
};

const QUESTION: Duration = Duration::from_secs(5);
const ANSWER_LIVES: Duration = Duration::from_secs(30);
const KEYS_LIVE: Duration = Duration::from_secs(60);
/// A token can name any key, so an unknown one leads to a question only this often.
const UNKNOWN_KEY: Duration = Duration::from_secs(30);
const QUESTIONS_AT_ONCE: usize = 64;
/// How far NyxID's clock may be ahead when a token starts to count.
const CLOCK_SKEW: f64 = 5.0;
/// How NyxID's agent keys start.
pub const AGENT_KEYS: [&str; 2] = ["nyxid_ag_", "nyx_"];
const KNOWN_KEYS: usize = 10_000;

pub struct Settings {
	/// Where NyxID answers, without a slash at the end.
	pub url: String,
	pub issuer: String,
	/// `aud` of NyxID's access tokens.
	pub audience: String,
	/// The audience that NyxID's entry for Guild's service sets for the assertion.
	pub assertion_audience: String,
	/// The id of Guild's own service in NyxID.
	pub service_id: String,
	/// The confidential client with which Guild asks about tokens.
	pub client_id: String,
	pub client_secret: String,
	/// Only tokens that were issued to these clients count.
	pub clients: BTreeSet<String>,
	/// Those of them that sign people in and get tokens in no other way.
	pub people_clients: BTreeSet<String>,
	pub service_accounts: BTreeSet<String>,
	/// The NyxID role of a platform administrator.
	pub operator_role: Option<String>,
}

pub struct NyxId {
	settings: Settings,
	http: reqwest::Client,
	answers: Option<Answers>,
	pub memberships: Memberships,
	keys: Keys,
	/// One question at a time about one token.
	asking: Mutex<HashMap<String, Question>>,
	/// Whose each agent key is, by its hash. This never changes, and it does not say that the key still counts.
	agent_keys: Mutex<HashMap<String, (AgentKey, Option<i64>)>>,
	room: Semaphore,
	heard: Mutex<Heard>,
	/// Some replica finds NyxID away.
	away: AtomicBool,
}

/// The two kinds of question. NyxID is needed for both.
#[derive(Clone, Copy)]
enum About {
	Token,
	Keys,
}

#[derive(Default)]
struct Heard {
	/// Since when each kind gets no answer.
	silent: [Option<Instant>; 2],
	answered: Option<Instant>,
}

/// What this replica last heard from NyxID.
#[derive(Clone, Copy, Debug)]
pub enum Contact {
	/// How long ago the last answer came.
	Answered(Duration),
	/// For how long some question has got no answer.
	Silent(Duration),
}

type Question = Arc<OnceCell<Result<Answer, Silent>>>;

#[derive(Deserialize)]
struct AccessClaims {
	sub: String,
	exp: i64,
	token_type: String,
	client_id: Option<String>,
	sa: Option<bool>,
	delegated: Option<bool>,
	relay: Option<bool>,
	assistant_forward: Option<bool>,
	act: Option<serde::de::IgnoredAny>,
	/// Binds the token to a key or certificate. Guild does not check that proof, so it refuses such a token.
	cnf: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Dated<C> {
	/// It may have a fraction.
	nbf: Option<f64>,
	#[serde(flatten)]
	claims: C,
}

#[derive(Deserialize)]
struct AssertionClaims {
	sub: String,
	exp: i64,
	nyx_service_id: String,
	/// What made the call. Missing until NyxID says it for Guild's service.
	principal_kind: Option<String>,
	/// The agent key that made the call.
	api_key_id: Option<String>,
	/// Whose key it is.
	owner_sub: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
	Refused,
	Active { operator: bool, name: Called },
}

#[derive(Deserialize)]
pub struct Profile {
	pub sub: String,
	pub name: Option<String>,
	pub org_memberships: Option<Vec<Belongs>>,
}

#[derive(Deserialize)]
pub struct Belongs {
	pub org_id: String,
	pub role: OrganizationRole,
	/// Only for a client that may see all organizations.
	pub name: Option<String>,
}

#[derive(Deserialize)]
struct Introspection {
	active: bool,
	sub: Option<String>,
	token_type: Option<String>,
	roles: Option<Vec<String>>,
	aud: Option<String>,
	/// The id of an agent key.
	jti: Option<String>,
	exp: Option<i64>,
	/// Only if the client asked for `profile` and the person has set one. Any value, because a wrong one must
	/// not make the answer useless.
	name: Option<serde_json::Value>,
}

/// NyxID did not answer.
#[derive(Clone, Copy, Debug)]
struct Silent;

fn refused(why: &str) -> Fault {
	refuse(ErrorCode::Unauthenticated, why)
}

impl From<Silent> for Fault {
	fn from(_: Silent) -> Self {
		refuse(ErrorCode::IdentityUnavailable, "NyxID does not answer. Try again.")
	}
}

impl NyxId {
	pub fn new(settings: Settings, valkey: Option<Valkey>) -> Result<Self, String> {
		let http = reqwest::Client::builder().timeout(QUESTION).redirect(reqwest::redirect::Policy::none()).no_proxy();
		let http = http.build().map_err(|_| "the HTTP client cannot start")?;
		let client = (settings.client_id.clone(), settings.client_secret.clone());
		let shared = valkey.clone().map(Answers::new);
		Ok(Self {
			memberships: Memberships::new(settings.url.clone(), client, http.clone(), shared),
			settings,
			http,
			answers: valkey.map(Answers::new),
			keys: Keys::default(),
			asking: Mutex::default(),
			agent_keys: Mutex::default(),
			room: Semaphore::new(QUESTIONS_AT_ONCE),
			heard: Mutex::default(),
			away: AtomicBool::new(false),
		})
	}

	pub fn answers(&self) -> bool {
		!matches!(self.contact(), Some(Contact::Silent(_)))
	}

	pub fn url(&self) -> &str {
		&self.settings.url
	}

	/// Sends a form for the web board. None if no answer came.
	pub async fn send_form(&self, path: &str, fields: &[(&str, &str)]) -> Option<(reqwest::StatusCode, Vec<u8>)> {
		let body = serde_urlencoded::to_string(fields).ok()?;
		let request = self.http.post(format!("{}{path}", self.settings.url));
		let request = request.header("content-type", "application/x-www-form-urlencoded").body(body);
		let response = request.send().await.ok()?;
		let status = response.status();
		Some((status, response.bytes().await.ok()?.to_vec()))
	}

	/// The same by their profile, for the web board to show who is signed in.
	pub async fn name(&self, token: &str, subject: &str) -> Option<String> {
		display_name(&self.profile(token, subject).await.ok()??.name?)
	}

	/// None before the first question.
	pub fn contact(&self) -> Option<Contact> {
		let heard = self.heard.lock().expect("no holder panics");
		let silent = heard.silent.iter().flatten().copied().chain(self.memberships.silent_since()).min();
		silent.map(|at| Contact::Silent(at.elapsed())).or(heard.answered.map(|at| Contact::Answered(at.elapsed())))
	}

	pub fn keep_asking(&self, away: bool) {
		self.away.store(away, Ordering::Relaxed);
	}

	/// Asks both kinds of question if NyxID is thought to be away.
	pub async fn ask_if_silent(&self) {
		if self.away.load(Ordering::Relaxed) || !self.answers() {
			let organizations = async {
				if self.memberships.silent_since().is_some() {
					let _ = self.memberships.probe().await;
				}
			};
			let _ = tokio::join!(self.ask("guild-asks-if-nyxid-answers", ""), self.ask_keys(), organizations);
		}
	}

	/// `changes` says that the request writes something. A person who writes is confirmed by NyxID at
	/// that moment.
	pub async fn verify(&self, headers: &HeaderMap, changes: bool) -> Result<Caller, Fault> {
		let text = |name: &str| {
			let mut values = headers.get_all(name).iter();
			match (values.next(), values.next()) {
				(None, _) => Ok(None),
				(Some(value), None) => value.to_str().map(Some).map_err(|_| refused("A sign-in header is not text.")),
				(Some(_), Some(_)) => Err(refused("A sign-in header came twice.")),
			}
		};
		let (assertion, authorization) = (text(ASSERTION_HEADER)?, text("authorization")?);
		if assertion.is_none() && authorization.is_none() {
			return Err(refused("No NyxID token was sent."));
		}
		// Known before any question, so that no answer can be newer than the clear it is stored under.
		let everything = match &self.answers {
			Some(answers) => answers.everything().await.ok(),
			None => None,
		};
		let asserted = match assertion {
			Some(token) => Some(self.assertion(token, everything.as_ref()).await?),
			None => None,
		};
		let Some(authorization) = authorization else {
			return asserted.ok_or_else(|| refused("No NyxID token was sent."));
		};
		let token = authorization.strip_prefix("Bearer ").ok_or_else(|| refused("Only bearer tokens count."))?;
		let mut caller = if AGENT_KEYS.iter().any(|start| token.starts_with(start)) {
			self.agent_key(token, everything.as_ref()).await?
		} else {
			self.access(token, everything.as_ref(), changes).await?
		};
		if let Some(asserted) = asserted {
			let same = match (&asserted.agent_key, &caller.agent_key) {
				(None, None) => asserted.subject == caller.subject,
				(None, Some(key)) => asserted.subject == key.owner,
				// Only the same key may stand beside it, so that an agent never counts as a person.
				(Some(_), _) => asserted.agent_key == caller.agent_key,
			};
			if !same {
				return Err(refused("The two tokens name different callers."));
			}
			caller.expires = caller.expires.min(asserted.expires);
		}
		Ok(caller)
	}

	fn by_key(&self, key: AgentKey, expires: Option<i64>) -> Caller {
		let product = self.settings.service_accounts.contains(&key.owner);
		Caller { product, ..Caller::with_key(key, expires) }
	}

	async fn assertion(&self, token: &str, everything: Option<&Everything>) -> Result<Caller, Fault> {
		let broken = |_| refused("The assertion is not valid.");
		if jsonwebtoken::decode_header(token).map_err(broken)?.typ.is_some_and(|kind| kind != "JWT") {
			return Err(refused("Only an identity assertion counts here."));
		}
		let claims: AssertionClaims = self.claims(token, &self.settings.assertion_audience, everything).await?;
		if claims.nyx_service_id != self.settings.service_id || claims.sub.is_empty() {
			return Err(refused("The assertion was made for another service."));
		}
		let expires = Some(claims.exp);
		match (claims.principal_kind.as_deref(), claims.api_key_id, claims.owner_sub) {
			(Some("agent"), Some(id), Some(owner)) if !id.is_empty() && !owner.is_empty() => {
				Ok(self.by_key(AgentKey { id, owner }, expires))
			}
			(None, None, None) | (Some("person" | "service_account"), None, _) => Ok(Caller {
				product: self.settings.service_accounts.contains(&claims.sub),
				subject: claims.sub,
				name: Called::Nothing,
				person_present: false,
				operator: false,
				expires,
				agent_key: None,
			}),
			// It must never count as the owner of the key instead.
			_ => Err(refused("The assertion does not say which agent key made the call.")),
		}
	}

	async fn access(&self, token: &str, everything: Option<&Everything>, changes: bool) -> Result<Caller, Fault> {
		let claims: AccessClaims = self.claims(token, &self.settings.audience, everything).await?;
		let yes = |flag: Option<bool>| flag == Some(true);
		if claims.token_type != "access" || yes(claims.relay) || yes(claims.assistant_forward) || claims.cnf.is_some() {
			return Err(refused("This kind of token does not count here."));
		}
		let listed = match &claims.client_id {
			_ if yes(claims.sa) => self.settings.service_accounts.contains(&claims.sub),
			Some(client) => self.settings.clients.contains(client),
			None => false,
		};
		if !listed || claims.sub.is_empty() {
			return Err(refused("The token was not issued to a client of this service."));
		}
		let for_people = claims.client_id.as_ref().is_some_and(|id| self.settings.people_clients.contains(id));
		let person = for_people && !yes(claims.sa) && !yes(claims.delegated) && claims.act.is_none();
		let answer = if person && changes {
			self.ask(token, &claims.sub).await?
		} else {
			self.remembered(token, &claims, everything).await?
		};
		let Answer::Active { operator, name } = answer else {
			return Err(refused("NyxID says that the token no longer counts."));
		};
		let person_present = person && changes;
		Ok(Caller {
			product: yes(claims.sa),
			subject: claims.sub,
			name: if person { name } else { Called::Nothing },
			person_present,
			operator: person && operator,
			expires: Some(claims.exp),
			agent_key: None,
		})
	}

	async fn claims<C: DeserializeOwned>(
		&self,
		token: &str,
		audience: &str,
		everything: Option<&Everything>,
	) -> Result<C, Fault> {
		let broken = |_| refused("The token is not valid.");
		let header = jsonwebtoken::decode_header(token).map_err(broken)?;
		let id =
			header.kid.filter(|_| header.alg == Algorithm::RS256).ok_or_else(|| refused("The token is not valid."))?;
		let key = self.key(&id, everything).await?.ok_or_else(|| refused("The token is not valid."))?;
		let mut rules = Validation::new(Algorithm::RS256);
		rules.set_audience(&[audience]);
		rules.set_issuer(&[&self.settings.issuer]);
		rules.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
		// No time is added after the expiry, because the longest time to a withdrawal ends there.
		rules.leeway = 0;
		// The library would still take a token in the second in which it expires.
		rules.reject_tokens_expiring_in_less_than = 1;
		let claims = jsonwebtoken::decode::<Dated<C>>(token, &key, &rules).map_err(broken)?.claims;
		if claims.nbf.is_some_and(|start| start > jiff::Timestamp::now().as_second() as f64 + CLOCK_SKEW) {
			return Err(refused("The token does not count yet."));
		}
		Ok(claims.claims)
	}

	/// The answer that some replica got in the last 30 seconds, or a new one.
	async fn remembered(
		&self,
		token: &str,
		claims: &AccessClaims,
		everything: Option<&Everything>,
	) -> Result<Answer, Fault> {
		let read = match (&self.answers, everything) {
			(Some(answers), Some(all)) => answers.get(all, &claims.sub, token).await.ok().map(|found| (answers, found)),
			_ => None,
		};
		let Some((answers, (place, stored))) = read else {
			return Ok(self.ask_together(token, &claims.sub, "").await?);
		};
		match stored.as_deref() {
			Some(value @ ("operator" | "active")) => {
				metrics::counter!("guild_cache_requests_total", "cache" => "token", "result" => "hit").increment(1);
				return Ok(Answer::Active { operator: value == "operator", name: Called::Unread });
			}
			_ => metrics::counter!("guild_cache_requests_total", "cache" => "token", "result" => "miss").increment(1),
		}
		let asked = Instant::now();
		let answer = self.ask_together(token, &claims.sub, place.generations()).await?;
		if self.remember(answers, &place, &answer, claims.exp, asked).await {
			return Ok(answer);
		}
		// The user was cleared during the question, so the answer may be from before that.
		Ok(self.ask(token, &claims.sub).await?)
	}

	/// Returns false if the answer must not be used.
	async fn remember(&self, answers: &Answers, place: &Place, answer: &Answer, exp: i64, asked: Instant) -> bool {
		// The name stays out, because the cache holds nothing that a person wrote.
		let Answer::Active { operator, .. } = answer else { return true };
		let until_expiry = exp.saturating_mul(1000).saturating_sub(jiff::Timestamp::now().as_millisecond());
		let until_expiry = Duration::from_millis(u64::try_from(until_expiry).unwrap_or_default());
		// Both count from the read before the question, so a slow answer does not live longer. Someone who
		// joined a running question may have come up to one question's time after it began.
		let lives = (ANSWER_LIVES - QUESTION).min(asked.elapsed().saturating_add(until_expiry));
		let value = if *operator { "operator" } else { "active" };
		answers.put(place, value, lives).await.unwrap_or(true)
	}

	/// Requests with the same token share one question. After a clear they start another one.
	async fn ask_together(&self, token: &str, subject: &str, generations: &str) -> Result<Answer, Silent> {
		let key = sha256(&[token.as_bytes(), generations.as_bytes()]);
		let cell = self.asking.lock().expect("no holder panics").entry(key.clone()).or_default().clone();
		let answer = cell.get_or_init(|| self.ask(token, subject)).await.clone();
		self.asking.lock().expect("no holder panics").remove(&key);
		answer
	}

	/// Asks NyxID now.
	async fn ask(&self, token: &str, subject: &str) -> Result<Answer, Silent> {
		let asked_ms = jiff::Timestamp::now().as_millisecond();
		let said = self.introspect(token, &[("token_type_hint", "access_token")]).await?;
		if !said.active || said.sub.as_deref() != Some(subject) || said.token_type.as_deref() != Some("access") {
			return Ok(Answer::Refused);
		}
		let role = self.settings.operator_role.as_ref();
		let operator = role.is_some_and(|role| said.roles.unwrap_or_default().contains(role));
		let name = said.name.as_ref().and_then(serde_json::Value::as_str).and_then(display_name);
		Ok(Answer::Active { operator, name: Called::by(name, asked_ms) })
	}

	/// What the person calls themselves, if NyxID says it now.
	pub async fn named(&self, token: &str, subject: &str) -> Option<Named> {
		match self.ask(token, subject).await {
			Ok(Answer::Active { name: Called::By(named), .. }) => Some(named),
			_ => None,
		}
	}

	async fn introspect(&self, token: &str, more: &[(&str, &str)]) -> Result<Introspection, Silent> {
		let question = async {
			let _room = self.room.acquire().await.map_err(|_| Silent)?;
			let mut form = vec![
				("token", token),
				("client_id", &self.settings.client_id),
				("client_secret", &self.settings.client_secret),
			];
			form.extend(more);
			let body = serde_urlencoded::to_string(form).map_err(|_| Silent)?;
			let request = self.http.post(format!("{}/oauth/introspect", self.settings.url));
			let request = request.header("content-type", "application/x-www-form-urlencoded").body(body);
			let response = request.send().await.map_err(|_| Silent)?;
			if response.status() != reqwest::StatusCode::OK {
				return Err(Silent);
			}
			let bytes = response.bytes().await.map_err(|_| Silent)?;
			serde_json::from_slice::<Introspection>(&bytes).map_err(|_| Silent)
		};
		let said = tokio::time::timeout(QUESTION, question).await.unwrap_or(Err(Silent));
		self.heard(About::Token, said.is_ok());
		let result = said.as_ref().map_or("silent", |said| if said.active { "active" } else { "refused" });
		metrics::counter!("guild_identity_checks_total", "result" => result).increment(1);
		said
	}

	/// An agent that signs in with a key of its own. Which agent it is depends on the workspace.
	async fn agent_key(&self, token: &str, everything: Option<&Everything>) -> Result<Caller, Fault> {
		let hash = sha256(&[token.as_bytes()]);
		let known = self.agent_keys.lock().expect("no holder panics").get(&hash).cloned();
		let mut kept = None;
		if let (Some((key, expires)), Some(answers), Some(all)) = (known, &self.answers, everything)
			&& let Ok((place, stored)) = answers.get(all, &key.owner, token).await
		{
			let hit = stored.is_some();
			let result = if hit { "hit" } else { "miss" };
			metrics::counter!("guild_cache_requests_total", "cache" => "token", "result" => result).increment(1);
			if hit {
				return Ok(self.by_key(key, expires));
			}
			kept = Some((answers, place));
		}
		let asked = Instant::now();
		let (key, expires) = self.ask_key(token).await?;
		self.know(hash, &key, expires);
		if let Some((answers, place)) = kept {
			let active = Answer::Active { operator: false, name: Called::Nothing };
			if !self.remember(answers, &place, &active, expires.unwrap_or(i64::MAX), asked).await {
				// The owner was cleared during the question, so the answer may be from before that.
				let (key, expires) = self.ask_key(token).await?;
				return Ok(self.by_key(key, expires));
			}
		}
		Ok(self.by_key(key, expires))
	}

	async fn ask_key(&self, token: &str) -> Result<(AgentKey, Option<i64>), Fault> {
		let service: &str = &self.settings.service_id;
		let said = self.introspect(token, &[("token_type_hint", "api_key"), ("service_id", service)]).await?;
		let here = said.active && said.token_type.as_deref() == Some("api_key") && said.aud.as_deref() == Some(service);
		match (said.sub, said.jti) {
			(Some(owner), Some(id)) if here && !owner.is_empty() && !id.is_empty() => {
				Ok((AgentKey { id, owner }, said.exp))
			}
			_ => Err(refused(
				"NyxID does not accept this agent key for Guild. The key must be active and allowed to use Guild's \
				 service, and its owner must have signed in to Guild once.",
			)),
		}
	}

	fn know(&self, hash: String, key: &AgentKey, expires: Option<i64>) {
		let mut known = self.agent_keys.lock().expect("no holder panics");
		if known.len() >= KNOWN_KEYS {
			known.clear();
		}
		known.insert(hash, (key.clone(), expires));
	}

	fn heard(&self, about: About, answered: bool) {
		let mut heard = self.heard.lock().expect("no holder panics");
		let before = heard.silent.iter().all(Option::is_none);
		let silent = &mut heard.silent[about as usize];
		if answered {
			*silent = None;
			heard.answered = Some(Instant::now());
		} else {
			silent.get_or_insert_with(Instant::now);
		}
		match (before, heard.silent.iter().all(Option::is_none)) {
			(false, true) => tracing::info!("NyxID answers again"),
			(true, false) => tracing::warn!("NyxID does not answer"),
			_ => {}
		}
	}

	async fn ask_keys(&self) -> Result<JwkSet, Silent> {
		let question = async {
			let response = self.http.get(format!("{}/.well-known/jwks.json", self.settings.url)).send().await;
			let response = response.map_err(|_| Silent)?;
			if response.status() != reqwest::StatusCode::OK {
				return Err(Silent);
			}
			serde_json::from_slice::<JwkSet>(&response.bytes().await.map_err(|_| Silent)?).map_err(|_| Silent)
		};
		let set = question.await;
		self.heard(About::Keys, set.is_ok());
		set
	}

	async fn key(&self, id: &str, everything: Option<&Everything>) -> Result<Option<DecodingKey>, Silent> {
		if let Some(found) = self.keys.find(id, everything) {
			return Ok(found);
		}
		let mut failed = self.keys.asking.lock().await;
		if let Some(found) = self.keys.find(id, everything) {
			return Ok(found);
		}
		// Those who waited for a question that failed do not each wait for one more.
		if failed.is_some_and(|at| at.elapsed() < Duration::from_secs(1)) {
			return Err(Silent);
		}
		let (asked, forgotten) = (Instant::now(), self.keys.forgotten.load(Ordering::SeqCst));
		let set = self.ask_keys().await;
		*failed = set.is_err().then(Instant::now);
		let set = set?;
		let keys =
			set.keys.iter().filter_map(|jwk| Some((jwk.common.key_id.clone()?, DecodingKey::from_jwk(jwk).ok()?)));
		let keys: HashMap<String, DecodingKey> = keys.collect();
		let found = keys.get(id).cloned();
		let set = KeySet { keys, asked, everything: everything.cloned(), forgotten };
		*self.keys.set.lock().expect("no holder panics") = Some(set);
		Ok(found)
	}

	pub fn forget_keys(&self) {
		self.keys.forgotten.fetch_add(1, Ordering::SeqCst);
	}

	/// What the person calls themselves, and their organizations if NyxID tells this client. `token` is
	/// the person's own, and may be one that does not show a profile.
	pub async fn profile(&self, token: &str, subject: &str) -> Result<Option<Profile>, Fault> {
		let question = async {
			let request = self.http.get(format!("{}/oauth/userinfo", self.settings.url)).bearer_auth(token);
			let response = request.send().await.map_err(|_| Silent)?;
			match response.status() {
				reqwest::StatusCode::OK => {}
				reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => return Ok(None),
				_ => return Err(Silent),
			}
			let body = response.bytes().await.map_err(|_| Silent)?;
			serde_json::from_slice::<Profile>(&body).map(Some).map_err(|_| Silent)
		};
		let profile = tokio::time::timeout(QUESTION, question).await.unwrap_or(Err(Silent))?;
		if profile.as_ref().is_some_and(|profile| profile.sub != subject) {
			return Err(refused("The profile is of someone else."));
		}
		Ok(profile)
	}

	/// Clears one user, or everything. Returns false if it must be tried again.
	pub async fn clear(&self, user: Option<&str>) -> bool {
		let Some(answers) = &self.answers else { return true };
		match user {
			Some(user) => answers.clear_user(user).await,
			None => answers.clear_everything().await,
		}
		.is_ok()
	}
}

/// NyxID's public keys, in memory.
#[derive(Default)]
struct Keys {
	set: Mutex<Option<KeySet>>,
	/// Held during a question. When the last one failed, if it did.
	asking: tokio::sync::Mutex<Option<Instant>>,
	/// How often this process was told to forget them.
	forgotten: AtomicU64,
}

struct KeySet {
	keys: HashMap<String, DecodingKey>,
	asked: Instant,
	everything: Option<Everything>,
	forgotten: u64,
}

impl Keys {
	/// None means that NyxID must be asked. `Some(None)` means that there is no such key.
	#[allow(clippy::option_option, reason = "the two cases differ")]
	fn find(&self, id: &str, everything: Option<&Everything>) -> Option<Option<DecodingKey>> {
		let set = self.set.lock().expect("no holder panics");
		let set = set.as_ref()?;
		let current = set.forgotten == self.forgotten.load(Ordering::SeqCst)
			&& set.asked.elapsed() < KEYS_LIVE
			&& (everything.is_none() || set.everything.as_ref() == everything);
		if !current {
			return None;
		}
		match set.keys.get(id) {
			Some(key) => Some(Some(key.clone())),
			None => (set.asked.elapsed() < UNKNOWN_KEY).then_some(None),
		}
	}
}
