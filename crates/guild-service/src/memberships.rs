//! What NyxID says about who belongs to an organization, and as what.
//!
//! A transaction never waits for NyxID. It stops with [`Fault::Membership`], the checks that it needs are
//! made outside it, and it runs again. [`Fault::Wish`] does the same for what the transaction can do without.

use std::{
	collections::{BTreeMap, BTreeSet, HashMap},
	sync::{
		Arc, Mutex,
		atomic::{AtomicU8, Ordering},
	},
	time::{Duration, Instant},
};

use guild_contract::{
	error::ErrorCode,
	org::{OrganizationRole, Role},
};
use guild_rules::roles;
use guild_valkey::{Answers, Place};
use nyxid_client::{Client, Error, NyxId};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::{
	app::Shared,
	background::{drained, in_time, interval, report},
	cx::{Call, Cx},
	docs::DirectoryDoc,
	fault::{Fault, refuse},
	nyxid::reason,
};

const QUESTION: Duration = Duration::from_secs(5);
/// It counts from the question. With the way through memory and the last look of a stream, a role counts for
/// less than 60 seconds.
const LIVES: Duration = Duration::from_secs(50);
/// NyxID sends no event when somebody joins, so "no role" counts only for a moment. It still answers an outsider
/// who asks again and again.
const NO_ROLE_LIVES: Duration = Duration::from_secs(5);
/// How long an answer waits in memory for the transaction that needs it.
const CARRIED: Duration = Duration::from_secs(2);
const CHECKS_AT_ONCE: usize = 100;
/// It has the form of an id, and nobody has it.
const NOBODY: &str = "00000000-0000-0000-0000-000000000000";
const QUESTIONS_AT_ONCE: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Check {
	pub organization_id: String,
	pub subject: String,
}

/// None if NyxID knows no such membership.
pub type Held = Option<OrganizationRole>;

pub fn role(said: nyxid_client::Role) -> OrganizationRole {
	match said {
		nyxid_client::Role::Admin => OrganizationRole::Admin,
		nyxid_client::Role::Member => OrganizationRole::Member,
		nyxid_client::Role::Viewer => OrganizationRole::Viewer,
	}
}

/// The highest role in Guild that someone with this role in the organization can have. None is no access.
pub fn highest(held: Held) -> Option<Role> {
	match held? {
		OrganizationRole::Admin => Some(Role::Owner),
		OrganizationRole::Member => Some(Role::Member),
		OrganizationRole::Viewer => Some(Role::Viewer),
		OrganizationRole::Unknown => None,
	}
}

/// The same in `guild_rules`, where it is decided which one counts.
pub fn rule(role: Role) -> roles::Role {
	match role {
		Role::Viewer => roles::Role::Viewer,
		Role::Member => roles::Role::Member,
		Role::Admin => roles::Role::Admin,
		Role::Owner => roles::Role::Owner,
	}
}

/// The role that counts, from the one that Guild stores and the highest that the organization allows. None is no
/// access.
pub fn role_here(stored: Option<Role>, most: Option<Role>) -> Option<Role> {
	Some(match roles::role_here(stored.map(rule), most.map(rule))? {
		roles::Role::Viewer => Role::Viewer,
		roles::Role::Member => Role::Member,
		roles::Role::Admin => Role::Admin,
		roles::Role::Owner => Role::Owner,
	})
}

/// Whether someone with this role can do work, and own agents that do.
pub fn can_work(role: Option<Role>) -> bool {
	roles::can_work(role.map(rule))
}

/// What changes members, owners, connections, keys or the workspace itself. NyxID is asked for each.
const CHANGES_ACCESS: &[&str] = &[
	"createWorkspace",
	"updateWorkspace",
	"recoverWorkspace",
	"putMember",
	"removeMember",
	"createInvitation",
	"acceptInvitation",
	"putConnection",
	"removeConnection",
	"createAgent",
	"putAgent",
	"updateAgent",
	"moveAgent",
	"putAgentKey",
	"removeAgentKey",
];

/// The moment from which an answer of NyxID counts for this call, if it needs a new one.
pub fn since(call: &Call) -> Option<Instant> {
	CHANGES_ACCESS.contains(&call.operation.id).then_some(call.received)
}

/// Why there is no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
	/// NyxID did not answer. It says nothing about any membership.
	Silent,
	/// NyxID was not asked, because too many questions of this replica are open.
	Crowded,
	/// This NyxID has no such question, or this client may not ask it.
	Unapproved,
}

impl From<Error> for Missing {
	fn from(error: Error) -> Self {
		match error {
			Error::Misconfigured => Self::Unapproved,
			Error::Busy => Self::Crowded,
			Error::Unavailable(_) | Error::Store | Error::Refused(_) => Self::Silent,
		}
	}
}

impl From<Missing> for Fault {
	fn from(_: Missing) -> Self {
		refuse(ErrorCode::IdentityUnavailable, "NyxID does not say who belongs to the organization. Try again.")
	}
}

/// Whether organization workspaces follow NyxID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Source {
	/// This replica has not read yet what the others know.
	Unread,
	/// NyxID never answered such a question. Guild's own list counts alone.
	Never,
	/// NyxID answered once. From then on, no answer is never a reason to let someone in.
	Confirmed,
}

struct Known {
	held: Held,
	/// When NyxID was asked for it. None if it came from the shared cache.
	asked: Option<Instant>,
	learned: Instant,
}

pub struct Memberships {
	asker: Arc<Asker>,
	answers: Option<Arc<Answers>>,
	carried: Mutex<HashMap<Check, Known>>,
	/// Who can still sign in, and when NyxID was asked for it.
	people: Mutex<HashMap<String, (bool, Instant)>>,
	source: AtomicU8,
}

impl Memberships {
	pub fn new(nyxid: NyxId, client: Client, answers: Option<Arc<Answers>>) -> Self {
		Self::of(Way::NyxId(nyxid, client), Source::Unread, answers)
	}

	fn of(way: Way, source: Source, answers: Option<Arc<Answers>>) -> Self {
		let asker = Asker { way, waiting: Mutex::default(), silent: Mutex::default() };
		let source = AtomicU8::new(source as u8);
		Self { asker: Arc::new(asker), answers, carried: Mutex::default(), people: Mutex::default(), source }
	}

	pub fn source(&self) -> Source {
		match self.source.load(Ordering::Relaxed) {
			0 => Source::Unread,
			1 => Source::Never,
			_ => Source::Confirmed,
		}
	}

	/// Since when NyxID leaves such questions without an answer. Before the first answer, silence is no outage.
	pub fn silent_since(&self) -> Option<Instant> {
		let silent = *self.asker.silent.lock().expect("no holder panics");
		silent.filter(|_| self.source() == Source::Confirmed)
	}

	/// Once confirmed, it stays so.
	pub fn set_source(&self, source: Source) {
		self.source.fetch_max(source as u8, Ordering::Relaxed);
	}

	/// The answer that was fetched for this transaction. `since` asks for one from after that moment.
	pub fn carried(&self, check: &Check, since: Option<Instant>) -> Option<Held> {
		let carried = self.carried.lock().expect("no holder panics");
		let known = carried.get(check).filter(|known| known.learned.elapsed() < CARRIED)?;
		since.is_none_or(|since| known.asked.is_some_and(|asked| asked >= since)).then_some(known.held)
	}

	/// What this replica or the shared cache remembers. This asks NyxID nothing, so a transaction can wait for it.
	pub async fn remembered(&self, check: &Check) -> Option<Held> {
		match self.carried(check, None) {
			Some(held) => Some(held),
			None => self.look(check).await?.1,
		}
	}

	/// Those of these people who can sign in. None if NyxID was not asked for all of them after that moment.
	pub fn people(&self, people: &BTreeSet<String>, since: Instant) -> Option<BTreeSet<String>> {
		let known = self.people.lock().expect("no holder panics");
		let mut here = BTreeSet::new();
		for subject in people {
			let (yes, _) = known.get(subject).filter(|(_, asked)| *asked >= since)?;
			here.extend(yes.then(|| subject.clone()));
		}
		Some(here)
	}

	/// Asks NyxID now whether these people can sign in. Nothing of it goes into the shared cache.
	pub async fn learn_people(&self, people: &BTreeSet<String>) -> Result<(), Missing> {
		let asked = Instant::now();
		for some in people.iter().collect::<Vec<_>>().chunks(CHECKS_AT_ONCE) {
			let said = self.asker.about_people(some).await?;
			let mut known = self.people.lock().expect("no holder panics");
			known.retain(|_, (_, asked)| asked.elapsed() < CARRIED + QUESTION);
			known.extend(some.iter().zip(said).map(|(subject, yes)| ((*subject).clone(), (yes, asked))));
		}
		Ok(())
	}

	/// Finds out what these checks need. `fresh` asks NyxID now, whatever is remembered.
	pub async fn learn(&self, checks: &BTreeSet<Check>, fresh: bool) -> Result<(), Missing> {
		let begun = Instant::now();
		let looks = checks.iter().map(async |check| (check, self.look(check).await));
		let mut places: BTreeMap<&Check, Place> = BTreeMap::new();
		let mut found = Vec::new();
		let mut open = BTreeSet::new();
		for (check, looked) in futures_util::future::join_all(looks).await {
			match looked {
				Some((_, Some(held))) if !fresh => found.push((check.clone(), held)),
				Some((place, _)) => {
					places.insert(check, place);
					open.insert(check.clone());
				}
				None => drop(open.insert(check.clone())),
			}
		}
		let asked = Instant::now();
		let mut said = Said::new();
		if !open.is_empty() {
			said = self.asker.ask(&open).await?;
			let cleared = self.remember(&places, &said).await;
			if !cleared.is_empty() {
				// These were cleared during the question, so the answer may be from before that.
				said.extend(self.asker.ask(&cleared).await?);
			}
		}
		let mut carried = self.carried.lock().expect("no holder panics");
		carried.retain(|_, known| known.learned.elapsed() < CARRIED);
		for (check, held) in found {
			// It can be cleared since then, so the time of the question does not make it newer.
			carried.entry(check).or_insert(Known { held, asked: None, learned: begun });
		}
		let learned = Instant::now();
		carried.extend(said.into_iter().map(|(check, held)| (check, Known { held, asked: Some(asked), learned })));
		Ok(())
	}

	/// The place in the shared cache, and what is there. None without a cache.
	async fn look(&self, check: &Check) -> Option<(Place, Option<Held>)> {
		let answers = self.answers.as_ref()?;
		let all = answers.everything().await.ok()?;
		// So a clear of the person clears this too, although it lies with the organization.
		let person = answers.get(&all, &check.subject, "").await.ok()?.0;
		let entry = format!("{} {}", check.subject, person.generations());
		let (place, stored) = answers.get(&all, &organization(&check.organization_id), &entry).await.ok()?;
		let held = match stored.as_deref() {
			Some("admin") => Some(Some(OrganizationRole::Admin)),
			Some("member") => Some(Some(OrganizationRole::Member)),
			Some("viewer") => Some(Some(OrganizationRole::Viewer)),
			Some("none") => Some(None),
			_ => None,
		};
		let result = if held.is_some() { "hit" } else { "miss" };
		metrics::counter!("guild_cache_requests_total", "cache" => "membership", "result" => result).increment(1);
		Some((place, held))
	}

	/// Returns what was cleared since the question.
	async fn remember(&self, places: &BTreeMap<&Check, Place>, said: &Said) -> BTreeSet<Check> {
		let Some(answers) = &self.answers else { return BTreeSet::new() };
		let puts = places.iter().filter_map(|(check, place)| {
			let (value, lives) = match said.get(*check)? {
				Some(OrganizationRole::Admin) => ("admin", LIVES),
				Some(OrganizationRole::Member) => ("member", LIVES),
				Some(OrganizationRole::Viewer) => ("viewer", LIVES),
				_ => ("none", NO_ROLE_LIVES),
			};
			Some(async move { (*check, answers.put(place, value, lives).await.unwrap_or(true)) })
		});
		let put = futures_util::future::join_all(puts).await;
		put.into_iter().filter(|(_, counts)| !counts).map(|(check, _)| check.clone()).collect()
	}

	/// Clears everyone in one organization. Returns false if it must be tried again.
	pub async fn clear(&self, organization_id: &str) -> bool {
		self.carried.lock().expect("no holder panics").clear();
		match &self.answers {
			Some(answers) => answers.clear_user(&organization(organization_id)).await.is_ok(),
			None => true,
		}
	}

	/// Asks something that nobody can be, to see whether NyxID answers such questions at all.
	pub async fn probe(&self) -> Result<(), Missing> {
		let nobody = Check { organization_id: NOBODY.into(), subject: NOBODY.into() };
		self.asker.ask(&BTreeSet::from([nobody])).await.map(|_| ())
	}
}

/// No subject of a person contains a slash.
fn organization(id: &str) -> String {
	format!("organization/{id}")
}

type Said = BTreeMap<Check, Held>;
type Answered = Result<Said, Missing>;

/// Who answers.
enum Way {
	NyxId(NyxId, Client),
	/// Whatever a developer said. For the local mock and for tests.
	#[cfg(feature = "mock")]
	Local(Mutex<BTreeMap<Check, OrganizationRole>>),
}

#[cfg(feature = "mock")]
impl Default for Memberships {
	/// Until a developer names the first role, it is like a NyxID that has no such question.
	fn default() -> Self {
		Self::of(Way::Local(Mutex::default()), Source::Never, None)
	}
}

#[cfg(feature = "mock")]
impl Memberships {
	pub fn pretend(&self, check: Check, held: Held) {
		let Way::Local(all) = &self.asker.way else { return };
		let mut all = all.lock().expect("no holder panics");
		match held {
			Some(role) => drop(all.insert(check, role)),
			None => drop(all.remove(&check)),
		}
		drop(all);
		self.carried.lock().expect("no holder panics").clear();
		self.set_source(Source::Confirmed);
	}

	/// The organizations of one person.
	pub fn pretended(&self, subject: &str) -> Vec<(String, OrganizationRole)> {
		let Way::Local(all) = &self.asker.way else { return vec![] };
		let all = all.lock().expect("no holder panics");
		all.iter().filter(|(c, _)| c.subject == subject).map(|(c, role)| (c.organization_id.clone(), *role)).collect()
	}
}

struct Asker {
	way: Way,
	waiting: Mutex<Waiting>,
	silent: Mutex<Option<Instant>>,
}

/// Checks that came while questions were under way go together into the next one.
#[derive(Default)]
struct Waiting {
	checks: BTreeMap<Check, Vec<oneshot::Sender<Result<Held, Missing>>>>,
	/// Nobody asks for one of these a second time meanwhile. Whoever needs it waits for the question after, unless
	/// this one gets no answer.
	asked: BTreeSet<Check>,
	asking: usize,
}

impl Asker {
	/// The answers are never from before this call.
	async fn ask(self: &Arc<Self>, checks: &BTreeSet<Check>) -> Answered {
		let answers = {
			let mut waiting = self.waiting.lock().expect("no holder panics");
			let answers: Vec<_> = checks
				.iter()
				.map(|check| {
					let (tell, told) = oneshot::channel();
					waiting.checks.entry(check.clone()).or_default().push(tell);
					async move { (check, told.await.unwrap_or(Err(Missing::Silent))) }
				})
				.collect();
			if waiting.asking < QUESTIONS_AT_ONCE {
				waiting.asking += 1;
				tokio::spawn(self.clone().work());
			}
			answers
		};
		let answers = futures_util::future::join_all(answers).await;
		answers.into_iter().map(|(check, held)| Ok((check.clone(), held?))).collect()
	}

	/// Asks until nobody waits. It belongs to no request, so a caller who leaves does not stop it.
	async fn work(self: Arc<Self>) {
		loop {
			let mut batch = {
				let mut waiting = self.waiting.lock().expect("no holder panics");
				let Waiting { checks, asked, asking } = &mut *waiting;
				let next: Vec<Check> =
					checks.keys().filter(|check| !asked.contains(check)).take(CHECKS_AT_ONCE).cloned().collect();
				if next.is_empty() {
					*asking -= 1;
					return;
				}
				asked.extend(next.iter().cloned());
				let batch: BTreeMap<_, _> = next.into_iter().filter_map(|check| checks.remove_entry(&check)).collect();
				batch
			};
			let checks: Vec<&Check> = batch.keys().collect();
			let said = self.question(&checks).await;
			let wrong = said.as_ref().err().copied();
			let said = said.map_err(Missing::from);
			let result = match &said {
				Ok(_) => "answered",
				Err(Missing::Silent) => "silent",
				Err(Missing::Unapproved) => "unapproved",
				Err(Missing::Crowded) => "not_asked",
			};
			if result != "not_asked" {
				self.heard(wrong.filter(|_| result == "silent"));
			}
			metrics::counter!("guild_membership_questions_total", "result" => result).increment(1);
			{
				let mut waiting = self.waiting.lock().expect("no holder panics");
				waiting.asked.retain(|check| !batch.contains_key(check));
				if result == "silent" {
					// The next question would leave whoever waits for it without an answer just as long.
					for (check, tells) in &mut batch {
						tells.extend(waiting.checks.remove(check).unwrap_or_default());
					}
				}
			}
			for (at, tells) in batch.into_values().enumerate() {
				let held = said.as_ref().map(|held| held[at]).map_err(|missing| *missing);
				for tell in tells {
					let _ = tell.send(held);
				}
			}
		}
	}

	/// Notes that NyxID answered such a question, or what went wrong.
	fn heard(&self, wrong: Option<Error>) {
		let mut silent = self.silent.lock().expect("no holder panics");
		match (wrong, silent.is_some()) {
			(Some(error), false) => {
				tracing::warn!(why = reason(&error), "NyxID does not say who belongs to an organization");
				*silent = Some(Instant::now());
			}
			(None, true) => {
				tracing::info!("NyxID says again who belongs to an organization");
				*silent = None;
			}
			_ => {}
		}
	}

	/// The answers are in the order of the checks.
	async fn question(&self, checks: &[&Check]) -> Result<Vec<Held>, Error> {
		match &self.way {
			Way::NyxId(nyxid, client) => {
				let ask = |check: &&Check| nyxid_client::Check {
					organization_id: check.organization_id.clone(),
					subject: check.subject.clone(),
				};
				let said = nyxid.memberships(client, &checks.iter().map(ask).collect::<Vec<_>>()).await?;
				Ok(said.into_iter().map(|held| held.map(role)).collect())
			}
			#[cfg(feature = "mock")]
			Way::Local(all) => {
				let all = all.lock().expect("no holder panics");
				Ok(checks.iter().map(|check| all.get(*check).copied()).collect())
			}
		}
	}

	/// The answers are in the order of the people.
	async fn about_people(&self, people: &[&String]) -> Result<Vec<bool>, Missing> {
		match &self.way {
			Way::NyxId(nyxid, client) => {
				let people: Vec<&str> = people.iter().map(|subject| subject.as_str()).collect();
				Ok(nyxid.can_sign_in(client, &people).await?)
			}
			#[cfg(feature = "mock")]
			Way::Local(_) => Ok(vec![true; people.len()]),
		}
	}
}

/// For a transaction that starts again each time NyxID has said what it was missing.
#[derive(Default)]
pub struct Rounds(usize);

impl Rounds {
	/// Each round learns something that the one before could not know that it needs.
	const MOST: usize = 10;

	pub async fn learn(&mut self, app: &Shared, call: Option<&Call>, checks: &BTreeSet<Check>) -> Result<(), Fault> {
		self.0 += 1;
		if self.0 > Self::MOST {
			return Err(Missing::Silent.into());
		}
		learn(app, call, checks).await
	}
}

/// Whether NyxID is known to say nothing at present. Whoever can do without its answer does not wait for it then.
pub fn silent(app: &Shared) -> bool {
	app.identity.memberships().is_some_and(|memberships| memberships.silent_since().is_some())
}

pub async fn learn(app: &Shared, call: Option<&Call>, checks: &BTreeSet<Check>) -> Result<(), Fault> {
	let memberships = app.identity.memberships().ok_or(Missing::Unapproved)?;
	Ok(memberships.learn(checks, call.and_then(since).is_some()).await?)
}

pub async fn learn_people(app: &Shared, people: &BTreeSet<String>) -> Result<(), Fault> {
	let memberships = app.identity.memberships().ok_or(Missing::Unapproved)?;
	memberships.learn_people(people).await.map_err(|missing| {
		let why = match missing {
			Missing::Silent | Missing::Crowded => "NyxID does not say who can still sign in. Try again.",
			Missing::Unapproved => {
				"This NyxID does not tell Guild who can still sign in, so nobody can become the owner."
			}
		};
		refuse(ErrorCode::IdentityUnavailable, why)
	})
}

const LOOK: Duration = Duration::from_secs(5);
const PROBE: Duration = Duration::from_secs(60);

/// Finds out whether NyxID answers such questions. The database keeps the first yes for all replicas.
pub async fn watch(app: Shared) {
	let Some(nyxid) = app.identity.nyxid() else { return };
	let memberships = &nyxid.memberships;
	let mut draining = app.draining.subscribe();
	let mut tick = interval(LOOK);
	let mut probed: Option<Instant> = None;
	let mut told = None;
	while memberships.source() != Source::Confirmed {
		tokio::select! {
			_ = tick.tick() => {}
			() = drained(&mut draining) => return,
		}
		let known = in_time(async { app.store.look().await?.get::<DirectoryDoc>(DirectoryDoc::KEY).await });
		match known.await {
			Ok(Some(_)) => {
				tracing::info!("organization workspaces follow NyxID");
				memberships.set_source(Source::Confirmed);
				return;
			}
			Ok(None) => memberships.set_source(Source::Never),
			Err(fault) => {
				report("organizations", Err(fault));
				continue;
			}
		}
		if probed.is_some_and(|at| at.elapsed() < PROBE) {
			continue;
		}
		probed = Some(Instant::now());
		match memberships.probe().await {
			Ok(()) => {
				let confirmed = in_time(async {
					let mut cx = Cx::begin(&app, None).await?;
					cx.tx.put(&DirectoryDoc { confirmed_ms: cx.now_ms() }).await?;
					cx.commit().await
				});
				// The next look finds it, whichever replica stored it.
				report("organizations", confirmed.await);
			}
			Err(why) if why != Missing::Crowded && told != Some(why) => {
				told = Some(why);
				let why = if why == Missing::Silent { "it does not answer" } else { "it does not allow the question" };
				tracing::warn!(
					why,
					"NyxID does not tell this client who belongs to an organization. Until it does, only a \
					platform administrator creates workspaces for organizations, and Guild's member list counts alone"
				);
			}
			Err(_) => {}
		}
	}
}
