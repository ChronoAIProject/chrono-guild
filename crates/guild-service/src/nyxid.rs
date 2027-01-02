//! Which callers count for Guild, and what Guild remembers of NyxID's answers about them. The library
//! `nyxid-client` checks tokens and asks NyxID, which is the only authority on who someone is. Guild
//! remembers a yes for at most 30 seconds, and a clear ends that at once.
//!
//! `settings.rs` sets the library up once. All of Guild uses that one, because it keeps NyxID's public keys and
//! holds the connections. This is where Guild calls it:
//!
//! | Question | Call of the library | Place |
//! |---|---|---|
//! | Did NyxID make this token for Guild? | `access_token` | [`NyxId::own`] |
//! | Does the token still count, and who is it? | `confirm` | [`NyxId::ask`] |
//! | Is the token for one approved call? | `AccessToken::details` | [`NyxId::own`] |
//! | Who made this call through NyxID? | `identity` | [`NyxId::assertion`] |
//! | Which agent has this key? | `agent_key` | [`NyxId::ask_key`] |
//! | What does the person call themselves, and what are their organizations? | `profile` | [`NyxId::profile`] |
//! | Does NyxID know Guild's own client? | `check_client` | [`NyxId::look_at_client`] |
//! | Which role has someone in an organization? | `memberships` | `memberships.rs` |
//! | Sign in to the board, renew, sign out | `start_sign_in`, `finish_sign_in`, `refresh`, `revoke` | `board.rs` |
//!
//! Most of the rest of this file decides what an answer means. [`NyxId::checked`] and [`NyxId::counted`] tell a
//! token that does not count from a NyxID that does not answer.

use std::{
	collections::{BTreeSet, HashMap, VecDeque},
	net::IpAddr,
	sync::{
		Arc, Mutex,
		atomic::{AtomicBool, Ordering},
	},
	time::{Duration, Instant},
};

use axum::http::HeaderMap;
use guild_contract::{
	confirmation::{ConfirmedAnswer, ConfirmedRequest},
	error::ErrorCode,
	org::MyOrganization,
};
use guild_valkey::{Answers, Everything, Place, Valkey};
use nyxid_client::{
	Accepted, AccessToken, Agent, AgentKey, Client, Error, Holder, Refusal, Service, bearer, identity_token,
	is_agent_key,
};
use tokio::sync::{Notify, OnceCell, OwnedSemaphorePermit, watch};

use self::room::{Guesses, Places, Refusals};
use crate::{
	app::Shared,
	auth::{Approved, Called, Caller, Named, Profile, display_name},
	fault::{Fault, refuse},
	limits::Counts,
	memberships::{Memberships, role},
	vault::sha256,
};

pub(crate) mod room;

/// How long the library gives one question.
const QUESTION: Duration = Duration::from_secs(5);
const ANSWER_LIVES: Duration = Duration::from_secs(30);
const KNOWN_KEYS: usize = 10_000;
const SEEN: usize = 8;

pub struct Settings {
	/// Guild's own service in NyxID, with the audience that is set there for the assertion.
	pub service: Service,
	/// The confidential client with which Guild asks.
	pub client: Client,
	/// Only tokens that were issued to these count. It lets through those that are good for certain things only, and
	/// [`NyxId::own`] decides about them.
	pub accepted: Accepted,
	/// Those of the clients that sign people in and get tokens in no other way.
	pub people_clients: BTreeSet<String>,
	/// Those of the clients whose delegated tokens can carry an answer that a person confirmed.
	pub confirming_clients: BTreeSet<String>,
	/// Clients whose delegated tokens can carry one request approved on a page.
	pub request_clients: BTreeSet<String>,
	/// The NyxID role of a platform administrator.
	pub operator_role: Option<String>,
}

pub struct NyxId {
	settings: Settings,
	/// It knows where NyxID is, and every name that NyxID has in its tokens. It keeps NyxID's public keys and
	/// nothing else.
	pub library: nyxid_client::NyxId,
	answers: Option<Arc<Answers>>,
	pub memberships: Memberships,
	/// The public keys were asked for after the newest of these clears.
	cleared: Mutex<VecDeque<Everything>>,
	/// One question at a time about one token.
	asking: Mutex<HashMap<String, Question>>,
	/// Whose each agent key is, by its hash. This never changes, and it does not say that the key still counts.
	agent_keys: Mutex<HashMap<String, KnownKey>>,
	refusals: Refusals,
	wrong_keys: Guesses,
	/// Those who come back from NyxID to the board with nothing that counts.
	pub wrong_sign_ins: Guesses,
	people: Places,
	/// Apart from the owners themselves, so that their agents take no place of theirs.
	owners: Places,
	client: OwnClient,
	heard: Mutex<Heard>,
	/// Some replica finds NyxID away.
	away: AtomicBool,
}

/// What NyxID says about Guild's own client. Only [`watch_client`] asks, so a caller who hangs up starts no
/// other question.
#[derive(Default)]
struct OwnClient {
	last: watch::Sender<Option<Look>>,
	/// Something came from NyxID since the last look that a client with a wrong secret hears too.
	doubt: Notify,
	/// NyxID knew it once, or the replica may start without an answer.
	counted: AtomicBool,
}

#[derive(Clone, Copy)]
struct Look {
	asked: Instant,
	ended: Instant,
	refused: bool,
}

impl Look {
	fn is_fresh(&self) -> bool {
		self.ended.elapsed() < LOOK
	}
}

/// Whether this was not among the last few. Requests that run side by side can bring an older one after a newer one.
fn is_new<T: Clone + PartialEq>(seen: &mut VecDeque<T>, this: &T) -> bool {
	if seen.contains(this) {
		return false;
	}
	seen.truncate(SEEN - 1);
	seen.push_front(this.clone());
	true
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

/// The key and when it expires.
type KnownKey = (AgentKey, Option<i64>);
type KeySaid = Result<KnownKey, Refusal>;

type Question = Arc<OnceCell<Result<Answer, NoAnswer>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
	Refused,
	Active { operator: bool, name: Called },
}

#[derive(Clone, Copy, Debug)]
enum NoAnswer {
	/// NyxID did not answer.
	Silent,
	/// NyxID was not asked, because too many questions are open, about this caller or on this replica. It says
	/// nothing about NyxID.
	Crowded,
}

fn refused(why: &str) -> Fault {
	refuse(ErrorCode::Unauthenticated, why)
}

/// What went wrong on the way to NyxID, for the log. It names a kind and no more, so it holds no address, no token
/// and nothing of an answer.
pub fn reason(error: &Error) -> String {
	match error {
		Error::Unavailable(why) => why.to_string(),
		_ => error.to_string(),
	}
}

impl NoAnswer {
	fn crowded() -> Self {
		metrics::counter!("guild_limited_total", "limit" => "questions_to_nyxid").increment(1);
		Self::Crowded
	}
}

impl From<NoAnswer> for Fault {
	fn from(why: NoAnswer) -> Self {
		let why = match why {
			NoAnswer::Silent => "NyxID does not answer. Try again.",
			NoAnswer::Crowded => "Too many requests wait for NyxID. Try again.",
		};
		refuse(ErrorCode::IdentityUnavailable, why)
	}
}

/// The reason is for whoever runs Guild. The caller hears only that it does not count.
fn not_counted(why: Refusal) -> Fault {
	tracing::info!(%why, "a sign-in does not count");
	refused("The sign-in does not count here. It must be a valid token that NyxID made for Guild.")
}

impl NyxId {
	pub fn new(library: nyxid_client::NyxId, settings: Settings, valkey: Option<Valkey>) -> Self {
		let answers = valkey.map(|valkey| Arc::new(Answers::new(valkey)));
		Self {
			memberships: Memberships::new(library.clone(), settings.client.clone(), answers.clone()),
			settings,
			library,
			answers,
			cleared: Mutex::default(),
			asking: Mutex::default(),
			agent_keys: Mutex::default(),
			refusals: Refusals::default(),
			wrong_keys: Guesses::of("wrong_agent_keys"),
			wrong_sign_ins: Guesses::of("wrong_sign_ins"),
			people: Places::default(),
			owners: Places::default(),
			client: OwnClient::default(),
			heard: Mutex::default(),
			away: AtomicBool::new(false),
		}
	}

	pub fn answers(&self) -> bool {
		!matches!(self.contact(), Some(Contact::Silent(_)))
	}

	/// Once NyxID accepted the client, this stays true. If NyxID refuses it later, that is an outage.
	pub fn client_counts(&self) -> bool {
		self.client.counted.load(Ordering::Relaxed)
	}

	pub fn refuses_client(&self) -> bool {
		self.client.last.borrow().is_some_and(|look| look.refused)
	}

	/// The replica takes calls from now on, although NyxID has not said that it knows the client.
	pub fn start_without_answer(&self) {
		self.client.counted.store(true, Ordering::Relaxed);
	}

	/// Whether NyxID refused the token, and not Guild's client. An older NyxID gives a client with a wrong
	/// secret the same answer. A look counts for 5 seconds, so many refused tokens cost one more question in
	/// that time. If something changed since the look, the next one finds out and ends the refusals that were
	/// remembered.
	async fn means_the_token(&self, asked: Instant) -> bool {
		let mut looks = self.client.last.subscribe();
		if looks.borrow().is_none_or(|look| !look.is_fresh() || look.asked < asked) {
			self.client.doubt.notify_one();
		}
		let look = looks.wait_for(|look| look.is_some_and(|look| look.is_fresh()));
		let look = tokio::time::timeout(QUESTION, look).await;
		!look.is_ok_and(|look| look.is_ok_and(|look| look.is_some_and(|look| look.refused)))
	}

	/// Asks NyxID whether it knows Guild's client. No answer changes nothing, except for a replica that has asked
	/// nothing yet. Then it may be long until somebody calls and finds out.
	async fn look_at_client(&self) -> Result<(), Error> {
		let asked = Instant::now();
		let said = self.library.check_client(&self.settings.client).await;
		let before = self.refuses_client();
		let refused = said == Err(Error::Misconfigured) || said.is_err() && before;
		self.client.last.send_replace(Some(Look { asked, ended: Instant::now(), refused }));
		if refused {
			self.heard(About::Token, Some(&Error::Misconfigured));
			self.refusals.forget();
		} else if let Err(error) = &said
			&& self.contact().is_none()
		{
			self.heard(About::Token, Some(error));
		}
		match (before, refused) {
			(false, true) => tracing::error!(
				"NyxID refuses Guild's own client, so nobody can sign in. Check GUILD_NYXID_CLIENT_ID and \
				 GUILD_NYXID_CLIENT_SECRET"
			),
			(true, false) => tracing::info!("NyxID knows Guild's client again"),
			_ => {}
		}
		said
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
			let _ = tokio::join!(self.ask_key("guild-asks-if-nyxid-answers"), self.ask_keys(), organizations);
		}
	}

	/// `changes` says that the request writes something. A person who writes is confirmed by NyxID at
	/// that moment. `from` is the address of the caller, if Guild can tell it.
	///
	/// A request that `counts` is counted as soon as Guild knows whose it is, and NyxID is asked only after that.
	/// So whoever is over a limit causes no question.
	pub async fn verify(
		&self,
		headers: &HeaderMap,
		from: Option<IpAddr>,
		changes: bool,
		counts: Option<&Counts<'_>>,
	) -> Result<Caller, Fault> {
		let assertion = identity_token(headers).map_err(not_counted)?;
		let token = bearer(headers).map_err(not_counted)?;
		// Known before any question, so that no answer can be newer than the clear it is stored under.
		let everything = match &self.answers {
			Some(answers) if assertion.or(token).is_some() => answers.everything().await.ok(),
			_ => None,
		};
		self.follow(everything.as_ref());
		let asserted = match assertion {
			Some(assertion) => Some(self.assertion(assertion).await?),
			None => None,
		};
		let Some(token) = token else {
			let caller = asserted.ok_or_else(|| refused("No NyxID token was sent."))?;
			Door { asserted: None, counts }.pass(&caller).await?;
			return Ok(caller);
		};
		let door = Door { asserted: asserted.as_ref(), counts };
		let mut caller = if is_agent_key(token) {
			self.agent_key(token, from, everything.as_ref(), &door).await?
		} else {
			self.access(token, everything.as_ref(), changes, &door).await?
		};
		if let Some(asserted) = asserted {
			caller.expires = caller.expires.min(asserted.expires);
			// Beside an agent key, the identity is that of the owner, and the agent acts.
			caller.app = asserted.app.filter(|_| caller.agent_key.is_none());
		}
		Ok(caller)
	}

	/// The public keys are in the memory of each replica, so each one drops them after a clear of everything.
	fn follow(&self, everything: Option<&Everything>) {
		if everything.is_some_and(|all| is_new(&mut self.cleared.lock().expect("no holder panics"), all)) {
			self.forget();
		}
	}

	/// To check a token, NyxID is asked for its public keys at most.
	fn checked<T>(&self, said: Result<T, Error>) -> Result<T, Fault> {
		if said.as_ref().err() == Some(&Error::Busy) {
			return Err(NoAnswer::crowded().into());
		}
		self.heard_keys(&said);
		said.map_err(|error| match error {
			Error::Refused(why) => not_counted(why),
			_ => NoAnswer::Silent.into(),
		})
	}

	fn by_key(&self, key: AgentKey, expires: Option<i64>) -> Caller {
		let product = self.settings.accepted.service_accounts.contains(&key.owner);
		Caller { product, ..Caller::with_key(key, expires) }
	}

	async fn assertion(&self, token: &str) -> Result<Caller, Fault> {
		let services = std::slice::from_ref(&self.settings.service);
		// It may come again. NyxID repeats a read with the same token, and a repeated change does nothing a
		// second time, because of its `Idempotency-Key`, its fence or what it says.
		let said = self.checked(self.library.identity(services, token).await)?.repeatable();
		let expires = Some(said.expires);
		match said.caller {
			nyxid_client::Caller::Agent(Agent { key: Some(key), .. }) => Ok(self.by_key(key, expires)),
			// It must never count as the owner of the key instead.
			nyxid_client::Caller::Agent(Agent { key: None, .. }) => {
				Err(refused("The assertion does not say which agent key made the call."))
			}
			// The same, because an agent's call names its owner too.
			nyxid_client::Caller::Unstated => Err(refused(
				"The assertion does not say who made the call. `identity_include_principal` must be on for this service in NyxID.",
			)),
			nyxid_client::Caller::Person | nyxid_client::Caller::ServiceAccount => Ok(Caller {
				product: self.settings.accepted.service_accounts.contains(&said.subject),
				subject: said.subject,
				app: said.app,
				name: Called::Nothing,
				person_present: false,
				operator: false,
				expires,
				agent_key: None,
				confirmed: None,
			}),
		}
	}

	/// A token that NyxID made for Guild, and the approval that it carries if it is limited to that. A token with
	/// any other limit never gets further.
	async fn own(&self, token: &str) -> Result<(AccessToken, Option<Approved>), Fault> {
		let token = self.checked(self.library.access_token(&self.settings.accepted, token).await)?;
		if token.details.is_empty() {
			return Ok((token, None));
		}
		let listed = |clients: &BTreeSet<String>| {
			token.holder == Holder::Delegated && token.client.as_ref().is_some_and(|id| clients.contains(id))
		};
		let approved = if listed(&self.settings.request_clients)
			&& let Ok(request) = ConfirmedRequest::read(token.details.clone())
		{
			Approved::Request(request)
		} else if listed(&self.settings.confirming_clients)
			&& let Ok(Some(answer)) = ConfirmedAnswer::read(token.details.clone())
		{
			Approved::Answer(answer)
		} else {
			return Err(refused(
				"This Guild needs one known approval from a client listed for it. See `authorization_details`.",
			));
		};
		Ok((token, Some(approved)))
	}

	async fn access(
		&self,
		token: &str,
		everything: Option<&Everything>,
		changes: bool,
		door: &Door<'_>,
	) -> Result<Caller, Fault> {
		let (token, confirmed) = self.own(token).await?;
		let ended = || refused("NyxID says that the token no longer counts.");
		if self.refusals.holds(&hash_of(token.token().expose())) {
			return Err(ended());
		}
		let caller = Caller {
			product: token.holder == Holder::ServiceAccount,
			subject: token.subject.clone(),
			app: None,
			name: Called::Nothing,
			person_present: false,
			operator: false,
			expires: Some(token.expires),
			agent_key: None,
			confirmed,
		};
		door.pass(&caller).await?;
		let for_people = token.client.as_ref().is_some_and(|id| self.settings.people_clients.contains(id));
		let person = for_people && token.person().is_some();
		let now = changes && (person || caller.confirmed.is_some());
		let answer = if now { self.ask(&token).await? } else { self.remembered(&token, everything).await? };
		match answer {
			Answer::Refused => Err(ended()),
			Answer::Active { operator, name } if person => {
				Ok(Caller { name, person_present: changes, operator, ..caller })
			}
			Answer::Active { operator, name } if now && caller.approved_request().is_some() => {
				Ok(Caller { operator, name, ..caller })
			}
			Answer::Active { .. } => Ok(caller),
		}
	}

	/// The answer that some replica got in the last 30 seconds, or a new one.
	async fn remembered(&self, token: &AccessToken, everything: Option<&Everything>) -> Result<Answer, Fault> {
		let (subject, text) = (&token.subject, token.token().expose());
		let read = match (&self.answers, everything) {
			(Some(answers), Some(all)) => answers.get(all, subject, text).await.ok().map(|found| (answers, found)),
			_ => None,
		};
		let Some((answers, (place, stored))) = read else {
			return Ok(self.ask_together(token, "").await?);
		};
		match stored.as_deref() {
			Some(value @ ("operator" | "active")) => {
				metrics::counter!("guild_cache_requests_total", "cache" => "token", "result" => "hit").increment(1);
				return Ok(Answer::Active { operator: value == "operator", name: Called::Unread });
			}
			_ => metrics::counter!("guild_cache_requests_total", "cache" => "token", "result" => "miss").increment(1),
		}
		let asked = Instant::now();
		let answer = self.ask_together(token, place.generations()).await?;
		if self.remember(answers, &place, &answer, token.expires, asked).await {
			return Ok(answer);
		}
		// The user was cleared during the question, so the answer may be from before that.
		Ok(self.ask(token).await?)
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
	async fn ask_together(&self, token: &AccessToken, generations: &str) -> Result<Answer, NoAnswer> {
		let key = sha256(&[token.token().expose().as_bytes(), generations.as_bytes()]);
		let cell = self.asking.lock().expect("no holder panics").entry(key.clone()).or_default().clone();
		let answer = cell.get_or_init(|| self.ask(token)).await.clone();
		self.asking.lock().expect("no holder panics").remove(&key);
		answer
	}

	/// A product acts for many people, so its own tokens take no place.
	async fn place(&self, token: &AccessToken) -> Result<Option<OwnedSemaphorePermit>, NoAnswer> {
		match token.holder {
			Holder::ServiceAccount => Ok(None),
			Holder::Person | Holder::Delegated => self.people.take(&token.subject).await.map(Some),
		}
	}

	/// Asks NyxID now.
	async fn ask(&self, token: &AccessToken) -> Result<Answer, NoAnswer> {
		let _place = self.place(token).await?;
		let hash = hash_of(token.token().expose());
		// The refusal may have come while this one waited for a place.
		if self.refusals.holds(&hash) {
			return Ok(Answer::Refused);
		}
		let (asked, asked_ms) = (Instant::now(), jiff::Timestamp::now().as_millisecond());
		let said = self.library.confirm(&self.settings.client, token).await;
		let Ok(said) = self.counted(asked, said).await? else {
			self.refusals.note(hash, asked);
			return Ok(Answer::Refused);
		};
		let operator = self.settings.operator_role.as_ref().is_some_and(|role| said.roles.contains(role));
		let name = said.name.and_then(|name| display_name(&name));
		Ok(Answer::Active { operator, name: Called::by(name, asked_ms) })
	}

	/// Notes whether NyxID answered a question about a token. It was asked at this moment.
	async fn counted<T>(&self, asked: Instant, said: Result<T, Error>) -> Result<Result<T, Refusal>, NoAnswer> {
		let said = match said {
			Ok(yes) => Ok(Ok(yes)),
			Err(Error::Refused(Refusal::Inactive)) if !self.means_the_token(asked).await => Err(Error::Misconfigured),
			Err(Error::Refused(why)) => Ok(Err(why)),
			Err(Error::Busy) => return Err(NoAnswer::crowded()),
			Err(error @ (Error::Unavailable(_) | Error::Store | Error::Misconfigured)) => {
				self.client.doubt.notify_one();
				Err(error)
			}
		};
		self.heard(About::Token, said.as_ref().err());
		let result = match &said {
			Ok(Ok(_)) => "active",
			Ok(Err(_)) => "refused",
			Err(_) => "silent",
		};
		metrics::counter!("guild_identity_checks_total", "result" => result).increment(1);
		said.map_err(|_| NoAnswer::Silent)
	}

	/// What the person calls themselves, if NyxID says it now.
	pub async fn named(&self, token: &str) -> Option<Named> {
		let (token, None) = self.own(token).await.ok()? else { return None };
		match self.ask(&token).await {
			Ok(Answer::Active { name: Called::By(named), .. }) => Some(named),
			_ => None,
		}
	}

	/// An agent that signs in with a key of its own. Which agent it is depends on the workspace.
	async fn agent_key(
		&self,
		token: &str,
		from: Option<IpAddr>,
		everything: Option<&Everything>,
		door: &Door<'_>,
	) -> Result<Caller, Fault> {
		let hash = hash_of(token);
		if self.refusals.holds(&hash) {
			return Err(wrong_key());
		}
		let known = self.agent_keys.lock().expect("no holder panics").get(&hash).cloned();
		if let Some((key, expires)) = &known {
			door.pass(&self.by_key(key.clone(), *expires)).await?;
		}
		let new = known.is_none();
		let (key, expires) = self.confirmed_key(token, &hash, known, from, everything).await?;
		let caller = self.by_key(key, expires);
		if new {
			// Only the answer says whose it is. Until then, the limit for its address stands in.
			door.pass(&caller).await?;
		}
		Ok(caller)
	}

	async fn confirmed_key(
		&self,
		token: &str,
		hash: &str,
		known: Option<KnownKey>,
		from: Option<IpAddr>,
		everything: Option<&Everything>,
	) -> Result<KnownKey, Fault> {
		// A new key counts for itself, because only the answer says whose it is.
		let whose = known.as_ref().map_or(hash, |(key, _)| &key.owner).to_owned();
		// A key that counted before is no guess.
		let from = from.filter(|_| known.is_none());
		let mut kept = None;
		if let (Some((key, expires)), Some(answers), Some(all)) = (known, &self.answers, everything)
			&& let Ok((place, stored)) = answers.get(all, &key.owner, token).await
		{
			let hit = stored.is_some();
			let result = if hit { "hit" } else { "miss" };
			metrics::counter!("guild_cache_requests_total", "cache" => "token", "result" => result).increment(1);
			if hit {
				return Ok((key, expires));
			}
			kept = Some((answers, place));
		}
		if let Some(from) = from {
			self.wrong_keys.take(from)?;
		}
		let asked = Instant::now();
		let said = self.ask_key_of(&whose, hash, token).await;
		if let Some(from) = from.filter(|_| !matches!(said, Ok(Err(_)))) {
			self.wrong_keys.give_back(from);
		}
		let (key, expires) = said?.map_err(|_| wrong_key())?;
		self.know(hash.to_owned(), &key, expires);
		if let Some((answers, place)) = kept {
			let active = Answer::Active { operator: false, name: Called::Nothing };
			if !self.remember(answers, &place, &active, expires.unwrap_or(i64::MAX), asked).await {
				// The owner was cleared during the question, so the answer may be from before that.
				return self.ask_key_of(&whose, hash, token).await?.map_err(|_| wrong_key());
			}
		}
		Ok((key, expires))
	}

	async fn ask_key_of(&self, whose: &str, hash: &str, token: &str) -> Result<KeySaid, NoAnswer> {
		let _place = match self.settings.accepted.service_accounts.contains(whose) {
			true => None,
			false => Some(self.owners.take(whose).await?),
		};
		// The refusal may have come while this one waited for a place.
		if self.refusals.holds(hash) {
			return Ok(Err(Refusal::Inactive));
		}
		let asked = Instant::now();
		let said = self.ask_key(token).await?;
		if said.is_err() {
			self.refusals.note(hash.to_owned(), asked);
			self.agent_keys.lock().expect("no holder panics").remove(hash);
		}
		Ok(said)
	}

	async fn ask_key(&self, token: &str) -> Result<KeySaid, NoAnswer> {
		let asked = Instant::now();
		let said = self.library.agent_key(&self.settings.client, &self.settings.service, token).await;
		let said = self.counted(asked, said).await?;
		Ok(said.and_then(|said| Ok((said.agent.key.ok_or(Refusal::Malformed)?, said.expires))))
	}

	fn know(&self, hash: String, key: &AgentKey, expires: Option<i64>) {
		let mut known = self.agent_keys.lock().expect("no holder panics");
		if known.len() >= KNOWN_KEYS {
			known.clear();
		}
		known.insert(hash, (key.clone(), expires));
	}

	/// Notes that NyxID answered such a question, or what went wrong. The log gets one line when an outage begins
	/// and one when it ends, and none for each question.
	fn heard(&self, about: About, wrong: Option<&Error>) {
		let mut heard = self.heard.lock().expect("no holder panics");
		let before = heard.silent.iter().all(Option::is_none);
		let silent = &mut heard.silent[about as usize];
		match (wrong, about) {
			(None, About::Token) => {
				*silent = None;
				heard.answered = Some(Instant::now());
			}
			// Perhaps with keys from an earlier answer, so it is not one from now.
			(None, About::Keys) => *silent = None,
			(Some(_), _) => drop(silent.get_or_insert_with(Instant::now)),
		}
		match (before, wrong) {
			(true, Some(error)) => tracing::warn!(why = reason(error), "NyxID does not answer"),
			(false, None) if heard.silent.iter().all(Option::is_none) => tracing::info!("NyxID answers again"),
			_ => {}
		}
	}

	/// The same for its public keys. A token that does not count says nothing about them.
	fn heard_keys<T>(&self, said: &Result<T, Error>) {
		self.heard(About::Keys, said.as_ref().err().filter(|error| matches!(error, Error::Unavailable(_))));
	}

	/// Whether NyxID gives its public keys. The library asks for them only to check a token.
	async fn ask_keys(&self) {
		self.heard_keys(&self.library.check_keys().await);
	}

	/// What only this replica remembers of NyxID, and what a clear has to end.
	pub fn forget(&self) {
		self.library.forget_keys();
		self.refusals.forget();
	}

	/// The name of the person, and their organizations if NyxID tells this client. `token` is the person's
	/// own, and may be one that does not show a profile.
	pub async fn profile(&self, token: &str) -> Result<Option<Profile>, Fault> {
		let (token, None) = self.own(token).await? else { return Ok(None) };
		let _place = self.place(&token).await?;
		match self.library.profile(&token).await {
			Ok(said) => {
				let organizations = said.organizations.map(|all| all.into_iter().map(mine).collect());
				Ok(Some(Profile { name: said.name, organizations }))
			}
			Err(Error::Refused(Refusal::Inactive)) => Ok(None),
			Err(Error::Refused(why)) => Err(not_counted(why)),
			Err(Error::Busy) => Err(NoAnswer::crowded().into()),
			Err(Error::Unavailable(_) | Error::Store | Error::Misconfigured) => Err(NoAnswer::Silent.into()),
		}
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

fn mine(said: nyxid_client::Membership) -> MyOrganization {
	MyOrganization { id: said.organization_id, name: said.organization_name, role: role(said.role) }
}

fn wrong_key() -> Fault {
	refused(
		"NyxID does not accept this agent key for Guild. The key must be active and allowed to use Guild's service, \
		 and its owner must have signed in to Guild once. Guild asks NyxID again after 30 seconds.",
	)
}

fn hash_of(token: &str) -> String {
	sha256(&[token.as_bytes()])
}

/// What must hold for a caller before NyxID is asked about them.
struct Door<'a> {
	/// The caller whom the other token of the request names.
	asserted: Option<&'a Caller>,
	counts: Option<&'a Counts<'a>>,
}

impl Door<'_> {
	async fn pass(&self, caller: &Caller) -> Result<(), Fault> {
		let same = |asserted: &Caller| match (&asserted.agent_key, &caller.agent_key) {
			(None, None) => asserted.subject == caller.subject,
			(None, Some(key)) => asserted.subject == key.owner,
			// Only the same key may stand beside it, so that an agent never counts as a person.
			(Some(_), _) => asserted.agent_key == caller.agent_key,
		};
		if !self.asserted.is_none_or(same) {
			return Err(refused("The two tokens name different callers."));
		}
		match self.counts {
			Some(counts) => counts.request(caller).await,
			None => Ok(()),
		}
	}
}

const LOOK: Duration = Duration::from_secs(5);

/// Asks NyxID about Guild's client until it knows it, and later whenever there is a doubt. If NyxID does not answer,
/// [`crate::outage`] says when the replica takes calls all the same.
pub async fn watch_client(app: Shared) {
	let Some(nyxid) = app.identity.nyxid() else { return };
	let mut accepted = false;
	loop {
		let said = nyxid.look_at_client().await;
		accepted |= said.is_ok();
		if accepted || said == Err(Error::Misconfigured) {
			nyxid.client.counted.store(accepted, Ordering::Relaxed);
		}
		tokio::time::sleep(LOOK).await;
		if said.is_ok() {
			nyxid.client.doubt.notified().await;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// A Guild whose NyxID has nobody at its address.
	fn alone() -> NyxId {
		let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
		let library = nyxid_client::NyxId::new(format!("http://{nobody}")).unwrap();
		let settings = Settings {
			service: Service { id: "guild".into(), audience: "guild.test".into() },
			client: Client::confidential("guild", "secret"),
			accepted: Accepted::default(),
			people_clients: BTreeSet::new(),
			confirming_clients: BTreeSet::new(),
			request_clients: BTreeSet::new(),
			operator_role: None,
		};
		NyxId::new(library, settings, None)
	}

	#[test]
	fn an_older_clear_that_comes_late_is_nothing_new() {
		let mut seen = VecDeque::new();
		assert_eq!([1, 2, 1, 2, 3, 2].map(|clear| is_new(&mut seen, &clear)), [true, true, false, false, true, false]);
		assert_eq!((4..100).filter(|clear| is_new(&mut seen, clear)).count(), 96);
		assert_eq!(seen.len(), SEEN);
	}

	/// The library says that such a question was not sent. That is an outage, and a question that found no room is none.
	#[tokio::test]
	async fn a_nyxid_that_takes_no_connection_does_not_answer() {
		let nyxid = alone();
		assert!(nyxid.contact().is_none());
		assert!(matches!(nyxid.ask_key("nyxid_ag_someone").await, Err(NoAnswer::Silent)));
		assert!(matches!(nyxid.contact(), Some(Contact::Silent(_))));
		assert_eq!(nyxid.memberships.probe().await, Err(crate::memberships::Missing::Silent));

		let nyxid = alone();
		nyxid.ask_keys().await;
		assert!(matches!(nyxid.contact(), Some(Contact::Silent(_))));
	}
}
