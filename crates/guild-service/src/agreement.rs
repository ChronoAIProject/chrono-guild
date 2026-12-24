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

use guild_valkey::{Kept, List, Lost, Session, Valkey};
use serde::{Deserialize, Serialize};

use crate::{
	app::Shared,
	background::{drained, in_time, interval, report},
	cx::Cx,
	docs::{AgreementDoc, ReplicaDoc},
	fault::{Fault, unavailable},
	store::Query,
};

const LOOK: Duration = Duration::from_secs(2);
const LONGEST_LOOK: Duration = Duration::from_secs(3);
/// How long a word counts, and how often it is given again.
const WORD: Duration = Duration::from_secs(15);
const SAY_AGAIN: Duration = Duration::from_secs(5);
/// The word of a replica that nobody has seen for this long has ended, and so has the longest lease.
const FORGOTTEN_MS: i64 = 80 * 60_000;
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
	since_ms: i64,
	/// Whether it ever speaks. A list with one that does not is dead from the start.
	speaks: bool,
}

impl Members {
	fn can_confirm(&self) -> bool {
		!self.members.is_empty() && self.members.values().all(|member| member.speaks)
	}

	/// Whether this replica may end runs.
	fn may_end(&self, replica: &str, now_ms: i64) -> bool {
		self.members.get(replica).is_some_and(|me| self.dead_below >= me.since || now_ms - me.since_ms > FORGOTTEN_MS)
	}

	/// A new list. The caller has taken back its word and never speaks for an older one again.
	fn renew(&mut self, replica: &str, now_ms: i64) {
		let all_dead = self.may_end(replica, now_ms) || self.dead_below == self.number && !self.can_confirm();
		self.number += 1;
		if all_dead {
			self.dead_below = self.number;
		}
	}

	fn join(&mut self, replica: &str, speaks: bool, now_ms: i64) {
		self.renew(replica, now_ms);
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
}

impl Agreement {
	pub fn new(valkey: Option<Valkey>, copies: u32, replica: String) -> Self {
		let reached = Instant::now();
		let state =
			State { session: None, list: None, silent_up_to: 0, ended_under: 0, word_ends: None, said: None, reached };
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

	/// Call it before the commit that ends these runs. `seen` is what that transaction read. After this,
	/// nobody goes on with them without MongoDB.
	pub async fn before_end(&self, seen: Option<Members>, now_ms: i64, ended: &Ended) -> Result<(), Fault> {
		if self.alone {
			return Ok(());
		}
		let Some(seen) = seen.filter(|seen| seen.may_end(&self.replica, now_ms)) else {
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

	/// Whether MongoDB has been silent here for long enough.
	pub fn is_away(&self) -> bool {
		let state = self.state();
		state.list.is_some() && away(state.reached.elapsed())
	}

	/// The seconds of its lease, if the run goes on.
	pub async fn confirm(&self, run: &str, caller: &str, fence: u64) -> Option<(u32, String)> {
		let (session, _) = self.session()?;
		self.heard(session.confirm(run, caller, fence).await)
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
		let now = Instant::now();
		{
			let state = self.state();
			if !away(state.reached.elapsed()) || state.said.is_some_and(|at| now - at < SAY_AGAIN) {
				return;
			}
		}
		let Some((session, list)) = self.session() else { return };
		{
			let mut state = self.state();
			if state.list.as_ref() != Some(&list) || list.number <= state.silent_up_to {
				return;
			}
			// It counts from before the server hears it, whether or not an answer comes. The server's clock
			// may run a little slower than this one.
			state.word_ends = Some(now + WORD + LOOK);
			state.said = Some(now);
		}
		self.heard(session.say_away(&list, WORD).await);
	}

	/// Gives Valkey the newest list, over a new connection if the last one is lost. Returns its number if
	/// the server and all its copies have it.
	async fn put_list(&self, seen: &Members) -> Option<u64> {
		let valkey = self.valkey.as_ref()?;
		if let Some((session, list)) = self.session().filter(|(_, list)| list.number == seen.number) {
			return match self.heard(session.has_list(&list).await)? {
				true => Some(seen.number),
				false => {
					self.lose_session();
					None
				}
			};
		}
		let session = self.connect(valkey).await?;
		let members: Vec<&str> = seen.members.keys().map(String::as_str).collect();
		let list = self.heard(session.put_list(seen.number, &members).await)?;
		let mut state = self.state();
		if seen.number > state.silent_up_to && state.session.is_some() {
			state.list = Some(list);
		}
		Some(seen.number)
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

	/// Whoever says that older lists are dead never speaks for one again.
	fn never_speak_below(&self, number: u64) {
		let mut state = self.state();
		state.silent_up_to = state.silent_up_to.max(number.saturating_sub(1));
	}
}

fn away(silent: Duration) -> bool {
	guild_rules::database_away(silent.as_secs())
}

pub async fn read(cx: &mut Cx<'_>) -> Result<Option<Members>, Fault> {
	Ok(cx.tx.get::<AgreementDoc>(AgreementDoc::KEY).await?.map(|doc| doc.members))
}

/// Whether this replica may end runs, by what this transaction sees.
pub async fn may_end(cx: &mut Cx<'_>) -> Result<bool, Fault> {
	let now = cx.now_ms();
	Ok(read(cx).await?.is_some_and(|seen| seen.may_end(&cx.app.agreement.replica, now)))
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
	let mut cx = Cx::begin(app, None).await?;
	let old = read(&mut cx).await?.unwrap_or_default();
	drop(agreement.reached().await);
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
		new.renew(me, now);
		new.members.retain(|id, _| !gone.contains(id));
		gone.iter().for_each(|id| cx.tx.delete::<ReplicaDoc>(id));
	}
	if new.number == old.number && agreement.needs_new_list(&new).await {
		new.renew(me, now);
	}
	if new.may_end(me, now) {
		new.dead_below = new.number;
	}
	if seen(me).is_none_or(|at| now - at >= SEEN_EVERY_MS) {
		cx.tx.put(&ReplicaDoc { id: me.to_owned(), seen_ms: now }).await?;
	}
	store(cx, &old, &new).await?;
	if agreement.put_list(&new).await.is_some_and(|put| put > new.dead_below) {
		// No server with an older list can support anything now.
		let mut cx = Cx::begin(app, None).await?;
		let old = read(&mut cx).await?.unwrap_or_default();
		if old.dead_below < new.number {
			new = Members { dead_below: new.number, ..old.clone() };
			store(cx, &old, &new).await?;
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
	new.renew(me, cx.now_ms());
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

	#[test]
	fn the_first_replica_may_end_runs_at_once() {
		assert!(joined(&[("a", true)]).may_end("a", 0));
	}

	#[test]
	fn a_new_one_waits_until_the_lists_without_it_are_dead() {
		let mut members = joined(&[("a", true), ("b", true)]);
		assert!(members.may_end("a", 0) && !members.may_end("b", 0));
		assert!(!members.may_end("b", FORGOTTEN_MS) && members.may_end("b", FORGOTTEN_MS + 1));
		// The first one never speaks for an older list again, and says so.
		members.dead_below = members.number;
		assert!(members.may_end("b", 0));
	}

	#[test]
	fn a_list_with_one_that_never_speaks_makes_nobody_wait() {
		let members = joined(&[("a", false), ("b", false), ("c", true)]);
		assert!(["a", "b", "c"].iter().all(|name| members.may_end(name, 0)));
		assert!(!members.may_end("d", 0), "it is not on the list");
	}

	#[test]
	fn one_that_waits_cannot_declare_a_list_dead() {
		let mut members = joined(&[("a", true), ("b", true)]);
		members.renew("b", 0);
		members.members.remove("a");
		assert_eq!((members.number, members.dead_below), (3, 1));
		assert!(!members.may_end("b", 0));
	}
}
