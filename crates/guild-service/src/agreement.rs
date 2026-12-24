//! Which replicas agree that MongoDB is away. Only while all of them do, a run goes on without it.
//!
//! MongoDB has the numbered list of the replicas, and Valkey has a copy of it with what each one says. A
//! confirmation counts for one list and needs the word of everyone on it. So a list can support none any
//! more once one of its replicas never speaks for it again, and then we call it dead. Before a replica
//! ends a run, every list without it must be dead, and it takes back its own word for the others.

use std::{
	collections::BTreeMap,
	sync::{
		Mutex,
		atomic::{AtomicBool, Ordering},
	},
	time::{Duration, Instant},
};

use guild_rules::Lists;
use guild_valkey::{Kept, List, Lost, Session, Valkey};
use serde::{Deserialize, Serialize};

use crate::{
	app::Shared,
	background::{drained, in_time, interval, report},
	clock::Moment,
	cx::Cx,
	docs::{AgreementDoc, ReplicaDoc},
	fault::{Fault, unavailable},
	store::Query,
};

const LOOK: Duration = Duration::from_secs(2);
const LONGEST_LOOK: Duration = Duration::from_secs(3);
/// How long a word counts, by Valkey's clock, and how often it is given again.
const WORD: Duration = Duration::from_secs(15);
const SAY_AGAIN: Duration = Duration::from_secs(5);
const SEEN_EVERY_MS: i64 = 20_000;
const GONE_MS: i64 = 60_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Members {
	/// Rises with every change of the list, and never comes twice.
	number: u64,
	/// Every list with a lower number is dead.
	dead_below: u64,
	members: BTreeMap<String, Member>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Member {
	/// The first list that it is on.
	since: u64,
	/// Earlier versions count from here until they may end runs.
	since_ms: i64,
	/// Whether it ever speaks. A list with one that does not is dead from the start.
	speaks: bool,
}

impl Members {
	fn can_confirm(&self) -> bool {
		!self.members.is_empty() && self.members.values().all(|member| member.speaks)
	}

	/// A new list by a replica that has taken back its word. `may_end` says whether that one may end runs.
	fn renew(&mut self, may_end: bool) {
		let lists = Lists { number: self.number, dead_below: self.dead_below };
		Lists { number: self.number, dead_below: self.dead_below } =
			guild_rules::renew(lists, may_end, !self.can_confirm());
	}

	fn join(&mut self, replica: &str, speaks: bool, now_ms: i64) {
		self.renew(false);
		self.members.insert(replica.to_owned(), Member { since: self.number, since_ms: now_ms, speaks });
	}
}

/// What a transaction ends.
pub enum Ended {
	These(Vec<String>),
	/// A workspace with all its runs.
	Unnamed,
}

/// What this replica knows and has said.
pub struct Agreement {
	valkey: Option<Valkey>,
	/// How many copies the Valkey server has. With none, this replica never speaks.
	copies: u32,
	replica: String,
	/// It belongs to a command that runs while no replica does.
	alone: bool,
	/// A word on its way and taking it back must reach Valkey one after the other.
	speaking: tokio::sync::RwLock<()>,
	/// Whether it has had a whole round on the list since it started.
	took_part: AtomicBool,
	state: Mutex<State>,
}

struct State {
	session: Option<Session>,
	/// The list in Valkey that this replica may speak for.
	list: Option<List>,
	/// It never speaks for lists up to this one again.
	silent_up_to: u64,
	/// The newest list that a transaction saw which ended a run here.
	ended_under: u64,
	/// When its last word has ended for certain. None if it has none that counts.
	word_ends: Option<Instant>,
	said: Option<Instant>,
	/// When MongoDB last answered it.
	reached: Instant,
	/// From before it sent its last read of the list that counts. A read counts if the same transaction wrote
	/// and a majority has that. Otherwise the answer can be from a server that is no longer the primary, and lack
	/// a newer list.
	read_at: Option<Moment>,
	/// The first list that it is on, and a moment after a majority had it.
	joined: Option<(u64, Moment)>,
}

impl State {
	/// Whether it may say that MongoDB is away, and rely on it if everyone does.
	fn may_speak(&self) -> bool {
		let (Some(list), Some(read_at)) = (&self.list, self.read_at) else { return false };
		let silent = self.reached.elapsed().as_secs();
		guild_rules::may_speak(list.number, self.silent_up_to, silent, read_at.seconds_since())
	}
}

/// Valkey has confirmed a run while everyone says that MongoDB is away.
pub struct Confirmed {
	pub note: String,
	lease_seconds: u32,
	asked: Moment,
	read_at: Moment,
}

impl Confirmed {
	/// The seconds of the lease, if the answer may still leave. Ask right before it does, because this replica
	/// may have stood still since it asked Valkey.
	pub fn lease_seconds(&self) -> Option<u32> {
		guild_rules::may_answer(self.read_at.seconds_since(), self.asked.seconds_since()).then_some(self.lease_seconds)
	}
}

impl Agreement {
	pub fn new(valkey: Option<Valkey>, copies: u32, replica: String) -> Self {
		let reached = Instant::now();
		let state = State {
			session: None,
			list: None,
			silent_up_to: 0,
			ended_under: 0,
			word_ends: None,
			said: None,
			reached,
			read_at: None,
			joined: None,
		};
		Self {
			valkey: valkey.filter(|_| copies > 0),
			copies,
			replica,
			alone: false,
			speaking: Default::default(),
			took_part: Default::default(),
			state: Mutex::new(state),
		}
	}

	/// For a command on a database that no replica serves.
	pub fn alone() -> Self {
		Self { alone: true, ..Self::new(None, 0, String::new()) }
	}

	fn state(&self) -> std::sync::MutexGuard<'_, State> {
		self.state.lock().expect("no holder panics")
	}

	/// Take it before a transaction. A run that the transaction shows is then kept for no later list.
	pub fn list(&self) -> Option<List> {
		self.state().list.clone()
	}

	fn session(&self) -> Option<(Session, List)> {
		let state = self.state();
		state.session.clone().zip(state.list.clone())
	}

	/// The next server may lack what this one had. So nothing that was said or marked there counts any more.
	fn lose_session(&self) {
		let mut state = self.state();
		state.silent_up_to =
			state.silent_up_to.max(state.ended_under).max(state.list.as_ref().map_or(0, |list| list.number));
		(state.session, state.list) = (None, None);
	}

	/// An answer that did not come back from all copies says nothing. The server may be an old one.
	fn heard<T>(&self, answer: Result<T, Lost>) -> Option<T> {
		if matches!(answer, Err(Lost::Session)) {
			self.lose_session();
		}
		answer.ok()
	}

	/// Whether this replica has no word any more that counts anywhere. It takes back what it can.
	pub async fn take_back(&self) -> bool {
		let _quiet = self.speaking.read().await;
		if self.state().word_ends.is_none_or(|ends| ends <= Instant::now()) {
			return true;
		}
		let Some((session, list)) = self.session() else { return false };
		let done = self.heard(session.take_back(&list).await).is_some();
		if done {
			self.state().word_ends = None;
		}
		done
	}

	/// Whether this replica may end runs, by a list that it read.
	fn may_end(&self, seen: &Members) -> bool {
		let joined = self.state().joined;
		seen.members.get(&self.replica).is_some_and(|me| {
			let waited = joined.filter(|(since, _)| *since == me.since).map(|(_, at)| at.seconds_since());
			guild_rules::may_end(seen.dead_below, me.since, waited)
		})
	}

	/// Call it before the commit that ends these runs. `seen` is what that transaction read. After this,
	/// nobody goes on with them without MongoDB.
	pub async fn before_end(&self, seen: Option<Members>, ended: &Ended) -> Result<(), Fault> {
		if self.alone {
			return Ok(());
		}
		let Some(seen) = seen.filter(|seen| self.may_end(seen)) else {
			return Err(unavailable("This replica has not joined the others yet."));
		};
		if self.valkey.is_none() {
			return Ok(());
		}
		let _quiet = self.speaking.read().await;
		{
			let mut state = self.state();
			state.ended_under = state.ended_under.max(seen.number);
		}
		if let (Ended::These(runs), Some((session, _))) = (ended, self.session())
			&& self.heard(session.end(runs).await).is_some()
		{
			self.state().word_ends = None;
			return Ok(());
		}
		// Valkey may still show the runs. So this replica speaks again only for a list that is newer than
		// this transaction, because a run is kept for that one only by whoever sees the end.
		self.lose_session();
		if self.state().word_ends.is_some_and(|ends| ends > Instant::now()) {
			return Err(unavailable("This replica waits until its word about the database has ended."));
		}
		Ok(())
	}

	/// Keeps a run in Valkey as a commit has shown it.
	pub async fn keep(&self, list: List, kept: Kept) {
		let Some((session, now)) = self.session() else { return };
		if now == list && self.heard(session.keep(&list, &kept).await).is_none() {
			tracing::debug!(kept.run, "a run was not kept in Valkey");
		}
	}

	/// MongoDB has just answered. While the guard lives, this replica says nothing else.
	pub async fn reached(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
		let quiet = self.speaking.read().await;
		self.state().reached = Instant::now();
		quiet
	}

	/// Whether MongoDB has been silent here for long enough, and not for too long.
	pub fn is_away(&self) -> bool {
		self.state().may_speak()
	}

	/// The lease of the run, if it goes on.
	pub async fn confirm(&self, run: &str, caller: &str, fence: u64) -> Option<Confirmed> {
		let asked = Moment::now();
		let (session, read_at) = {
			let state = self.state();
			state.session.clone().zip(state.read_at).filter(|_| state.may_speak())?
		};
		let (lease_seconds, note) = self.heard(session.confirm(run, caller, fence).await)?;
		Some(Confirmed { lease_seconds, note, asked, read_at })
	}

	/// Before this, the replica refuses to end any run. Afterwards that happens only while Valkey is away.
	pub fn took_part(&self) -> bool {
		self.took_part.load(Ordering::Relaxed)
	}

	pub async fn all_away(&self) -> bool {
		match self.session() {
			Some((session, _)) => self.heard(session.all_away().await) == Some(true),
			None => false,
		}
	}

	/// Whether someone went on with a run without MongoDB since it was last kept. If nobody knows, it
	/// counts as a yes.
	pub async fn may_be_confirmed(&self, run: &str) -> bool {
		if self.valkey.is_none() {
			return false;
		}
		match self.session() {
			Some((session, _)) => session.was_confirmed(run).await != Some(false),
			None => true,
		}
	}

	async fn say_away(&self) {
		let _speaking = self.speaking.write().await;
		// Before the check, so that a word which was held up after it ends no later.
		let now = Instant::now();
		let (session, list) = {
			let mut state = self.state();
			if !state.may_speak() || state.said.is_some_and(|at| now - at < SAY_AGAIN) {
				return;
			}
			let Some(known) = state.session.clone().zip(state.list.clone()) else { return };
			// It counts from before the server hears it, whether or not an answer comes. The server's clock
			// may run a little slower than this one.
			state.word_ends = Some(now + WORD + LOOK);
			state.said = Some(now);
			known
		};
		self.heard(session.say_away(&list, now, WORD).await);
	}

	/// Gives Valkey the newest list, over a new connection if the last one is lost. Returns it if the server and
	/// all its copies have it.
	async fn put_list(&self, seen: &Members) -> Option<List> {
		let valkey = self.valkey.as_ref()?;
		if let Some((session, list)) = self.session().filter(|(_, list)| list.number == seen.number) {
			return match self.heard(session.has_list(&list).await)? {
				true => Some(list),
				false => {
					self.lose_session();
					None
				}
			};
		}
		let session = self.connect(valkey).await?;
		let members: Vec<&str> = seen.members.keys().map(String::as_str).collect();
		self.heard(session.put_list(seen.number, &members).await)
	}

	/// The list was still the newest after the server had it. Without that check the server could have lost a newer
	/// one just before, and others may count on it that nobody speaks for an older one then.
	fn adopt(&self, list: List) {
		let mut state = self.state();
		if state.session.is_some() {
			state.list = Some(list);
		}
	}

	async fn connect(&self, valkey: &Valkey) -> Option<Session> {
		let known = self.state().session.clone();
		if known.is_some() {
			return known;
		}
		let session = Session::open(valkey, self.copies, &self.replica).await.ok()?;
		self.state().session = Some(session.clone());
		Some(session)
	}

	/// Whether it could speak again if there were a newer list.
	async fn needs_new_list(&self, seen: &Members) -> bool {
		let Some(valkey) = &self.valkey else { return false };
		self.state().silent_up_to >= seen.number && self.connect(valkey).await.is_some()
	}

	/// Whoever knows of this list never speaks for an older one again.
	fn never_speak_below(&self, number: u64) {
		let mut state = self.state();
		state.silent_up_to = guild_rules::after_read(state.silent_up_to, number);
	}

	/// A transaction that began at this moment saw this list, and a majority has what it wrote.
	fn has_read(&self, began: Moment, seen: &Members) {
		let mut state = self.state();
		state.read_at = Some(began);
		if let Some(me) = seen.members.get(&self.replica)
			&& state.joined.is_none_or(|(since, _)| since != me.since)
		{
			state.joined = Some((me.since, Moment::now()));
		}
	}
}

pub async fn read(cx: &mut Cx<'_>) -> Result<Option<Members>, Fault> {
	Ok(cx.tx.get::<AgreementDoc>(AgreementDoc::KEY).await?.map(|doc| doc.members))
}

/// Whether this replica may end runs, by what this transaction sees.
pub async fn may_end(cx: &mut Cx<'_>) -> Result<bool, Fault> {
	Ok(read(cx).await?.is_some_and(|seen| cx.app.agreement.may_end(&seen)))
}

/// Keeps this replica on the list until it stops, and says when MongoDB is away.
pub async fn watch(app: Shared) {
	let mut draining = app.draining.subscribe();
	let rounds = async {
		let mut tick = interval(LOOK);
		loop {
			tick.tick().await;
			let took = tokio::time::timeout(LONGEST_LOOK, take_part(&app)).await;
			match took.unwrap_or(Err(Fault::Unreachable)) {
				Err(Fault::Unreachable) => app.agreement.say_away().await,
				took => report("agreement", took),
			}
		}
	};
	// A round can take longer than the time between two, so stopping does not wait for one.
	tokio::select! {
		() = drained(&mut draining) => {}
		() = rounds => {}
	}
	// Here and not later, because everything else may wait for MongoDB now. One slow copy must not leave
	// the word standing.
	for _ in 0..20 {
		if app.agreement.take_back().await {
			return;
		}
		tokio::time::sleep(Duration::from_millis(200)).await;
	}
}

async fn take_part(app: &Shared) -> Result<(), Fault> {
	let agreement = &app.agreement;
	let me = agreement.replica.as_str();
	let began = Moment::now();
	let mut cx = Cx::begin(app, None).await?;
	let old = read(&mut cx).await?.unwrap_or_default();
	drop(agreement.reached().await);
	// Also if this round ends early.
	agreement.never_speak_below(old.number);
	if !agreement.take_back().await {
		return Ok(());
	}
	let now = cx.now_ms();
	let mut new = old.clone();
	if new.members.get(me).is_none_or(|member| member.speaks != agreement.valkey.is_some()) {
		new.members.remove(me);
		new.join(me, agreement.valkey.is_some(), now);
	}
	let replicas: Vec<ReplicaDoc> = cx.tx.find(Query::default()).await?;
	let seen = |id: &str| replicas.iter().find(|replica| replica.id == id).map(|replica| replica.seen_ms);
	// One that is on the list has said that it is here, in the same transaction.
	let gone = new.members.keys().filter(|id| *id != me && seen(id).is_none_or(|at| now - at > GONE_MS));
	let gone: Vec<String> = gone.cloned().collect();
	if !gone.is_empty() {
		new.renew(agreement.may_end(&new));
		new.members.retain(|id, _| !gone.contains(id));
		gone.iter().for_each(|id| cx.tx.delete::<ReplicaDoc>(id));
	}
	if new.number == old.number && agreement.needs_new_list(&new).await {
		new.renew(agreement.may_end(&new));
	}
	if agreement.may_end(&new) {
		new.dead_below = new.number;
	}
	if seen(me).is_none_or(|at| now - at >= SEEN_EVERY_MS) {
		cx.tx.put(&ReplicaDoc { id: me.to_owned(), seen_ms: now }).await?;
	}
	let wrote = cx.tx.wrote() || new != old;
	store(cx, &old, &new).await?;
	if wrote {
		agreement.has_read(began, &new);
	}
	if let Some(put) = agreement.put_list(&new).await
		&& (put.number > new.dead_below || agreement.list().as_ref() != Some(&put))
	{
		let began = Moment::now();
		let mut cx = Cx::begin(app, None).await?;
		let old = read(&mut cx).await?.unwrap_or_default();
		agreement.never_speak_below(old.number);
		// No server with an older list can support anything now.
		let new = Members { dead_below: old.dead_below.max(put.number), ..old.clone() };
		cx.tx.put(&ReplicaDoc { id: me.to_owned(), seen_ms: cx.now_ms() }).await?;
		store(cx, &old, &new).await?;
		agreement.has_read(began, &new);
		if put.number == new.number {
			agreement.adopt(put);
		}
	}
	agreement.took_part.store(true, Ordering::Relaxed);
	Ok(())
}

async fn store(mut cx: Cx<'_>, old: &Members, new: &Members) -> Result<(), Fault> {
	let agreement = &cx.app.agreement;
	if new != old {
		cx.tx.put(&AgreementDoc { members: new.clone() }).await?;
		// Also if it never hears that the commit worked.
		if new.dead_below > old.dead_below {
			agreement.never_speak_below(new.dead_below);
		}
	}
	cx.commit().await
}

/// Puts this replica on the list when it starts. Until then it ends nothing and records no outage.
pub async fn join(app: &Shared) {
	let joined = async {
		while let Err(Fault::Conflict) = take_part(app).await {
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
	};
	// The watch goes on trying, and says what is wrong.
	let _ = tokio::time::timeout(LONGEST_LOOK, joined).await;
}

/// Takes this replica off the list when it stops. Otherwise the others wait until it was silent for long.
pub async fn leave(app: &Shared) {
	for _ in 0..5 {
		match in_time(try_to_leave(app)).await {
			Err(Fault::Conflict) => tokio::time::sleep(Duration::from_millis(50)).await,
			left => return report("agreement", left),
		}
	}
}

async fn try_to_leave(app: &Shared) -> Result<(), Fault> {
	let me = app.agreement.replica.as_str();
	if !app.agreement.take_back().await {
		return Ok(());
	}
	let mut cx = Cx::begin(app, None).await?;
	let old = read(&mut cx).await?.unwrap_or_default();
	if !old.members.contains_key(me) {
		return Ok(());
	}
	let mut new = old.clone();
	new.renew(app.agreement.may_end(&old));
	new.members.remove(me);
	cx.tx.delete::<ReplicaDoc>(me);
	store(cx, &old, &new).await
}

#[cfg(test)]
mod tests {
	use super::*;

	fn joined(names: &[(&str, bool)]) -> Members {
		let mut members = Members::default();
		names.iter().for_each(|(name, speaks)| members.join(name, *speaks, 0));
		members
	}

	fn replica(name: &str) -> Agreement {
		Agreement::new(None, 0, name.into())
	}

	#[test]
	fn the_first_replica_may_end_runs_at_once() {
		assert!(replica("a").may_end(&joined(&[("a", true)])));
	}

	#[test]
	fn a_new_one_waits_until_the_lists_without_it_are_dead() {
		let mut members = joined(&[("a", true), ("b", true)]);
		let (a, b) = (replica("a"), replica("b"));
		assert!(a.may_end(&members) && !b.may_end(&members));
		b.has_read(Moment::now(), &members);
		assert!(!b.may_end(&members));
		let joined = |minutes: i64| b.state().joined = Some((2, Moment::now().before(minutes * 60 + 1)));
		joined(79);
		assert!(!b.may_end(&members));
		joined(80);
		assert!(b.may_end(&members));
		// It was taken off the list and joined again.
		members.join("b", true, 0);
		assert!(!b.may_end(&members));
		b.has_read(Moment::now(), &members);
		assert!(!b.may_end(&members));
		// The first one never speaks for an older list again, and says so.
		members.dead_below = members.number;
		assert!(b.may_end(&members));
	}

	#[test]
	fn a_list_with_one_that_never_speaks_makes_nobody_wait() {
		let members = joined(&[("a", false), ("b", false), ("c", true)]);
		assert!(["a", "b", "c"].iter().all(|name| replica(name).may_end(&members)));
		assert!(!replica("d").may_end(&members), "it is not on the list");
	}

	#[test]
	fn one_that_waits_cannot_declare_a_list_dead() {
		let mut members = joined(&[("a", true), ("b", true)]);
		members.renew(replica("b").may_end(&members));
		members.members.remove("a");
		assert_eq!((members.number, members.dead_below), (3, 1));
		assert!(!replica("b").may_end(&members));
	}

	#[test]
	fn a_late_answer_does_not_leave() {
		let said = |asked: i64, read: i64| {
			let (asked, read_at) = (Moment::now().before(asked), Moment::now().before(read));
			Confirmed { lease_seconds: 120, note: String::new(), asked, read_at }.lease_seconds().is_some()
		};
		assert!(said(0, 3599) && said(9, 3608));
		assert!(!said(11, 60) && !said(0, 3611));
	}
}
