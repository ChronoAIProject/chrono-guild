//! Times in which no worker could send a heartbeat, because MongoDB or NyxID was away. MongoDB holds the
//! record, so it is still there when every replica was started again. Whoever ends a lease or an offer
//! reads it in the same transaction.

use std::time::Duration;

use guild_rules::leases::{self, Due, Earlier, Extra, Learned, Lease, Record};
use serde::{Deserialize, Serialize};

use crate::{
	app::Shared,
	background::{drained, in_time, interval, report},
	cx::Cx,
	docs::{OutageDoc, RunDoc},
	fault::Fault,
	nyxid::{Contact, NyxId},
	store::Tx,
	vault::random,
};

const RENEW_MS: i64 = 2_000;
const LOOK: Duration = Duration::from_secs(1);
/// For how long NyxID must leave one replica without an answer before the others take its calls. The answers that they
/// had count for `GAP_MS`, which is far less. So the replica that heard from NyxID last always keeps its calls, also
/// when several decide at the same moment.
const CUT_OFF: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outage {
	pub id: String,
	from_ms: i64,
	/// None while NyxID is away.
	to_ms: Option<i64>,
}

/// All times are by MongoDB's clock.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outages {
	/// When some replica last reached MongoDB. None only before the first time.
	reached_ms: Option<i64>,
	/// When NyxID last answered some replica that takes calls.
	nyxid_ms: Option<i64>,
	latest: Option<Outage>,
	/// The length of all outages before the latest.
	earlier_ms: i64,
	/// When the last of them ended. None if there was none, or if an older version recorded it.
	#[serde(default)]
	earlier_to_ms: Option<i64>,
	/// When some replica last said that NyxID is silent. The others ask NyxID then too, also those that nobody calls.
	#[serde(default)]
	silent_ms: Option<i64>,
}

impl Outages {
	fn record(&self) -> Record {
		let latest = self.latest.as_ref();
		Record {
			reached_ms: self.reached_ms,
			nyxid_ms: self.nyxid_ms,
			latest: latest.map(|o| leases::Outage { from_ms: o.from_ms, to_ms: o.to_ms }),
			earlier: Earlier { sum_ms: self.earlier_ms, to_ms: self.earlier_to_ms },
		}
	}

	/// Somebody moved the clock of the stand-in by this much, and that is no outage.
	#[cfg(feature = "mock")]
	pub fn moved(&mut self, by_ms: i64) {
		let ends = self.latest.as_mut().map(|latest| {
			latest.from_ms += by_ms;
			&mut latest.to_ms
		});
		let known = [&mut self.reached_ms, &mut self.nyxid_ms, &mut self.earlier_to_ms, &mut self.silent_ms];
		for time in known.into_iter().chain(ends).flatten() {
			*time += by_ms;
		}
	}

	/// Whether every replica should ask NyxID now.
	fn in_doubt(&self, now: i64) -> bool {
		leases::open(self.record().latest) || within(leases::GAP_MS, self.silent_ms, now)
	}

	/// Whether this record is worth storing in place of the old one. Each of its times is stored again when the
	/// old one has a certain age, by whichever replica knows a later one.
	fn replaces(&self, old: &Self, now: i64) -> bool {
		let later = |old, new| new > old && !within(RENEW_MS, old, now);
		self.latest != old.latest
			|| !within(RENEW_MS, old.reached_ms, now)
			|| later(old.nyxid_ms, self.nyxid_ms)
			|| later(old.silent_ms, self.silent_ms)
	}

	/// Adds what one replica knows. It has just reached MongoDB.
	fn learn(&mut self, now: i64, nyxid: Option<Contact>) {
		if let Some(Contact::Silent(_)) = nyxid {
			self.silent_ms = Some(now);
		}
		let ago = |time| milliseconds(time).min(now);
		let heard = nyxid.map(|contact| match contact {
			Contact::Answered(time) => leases::Contact::Answered { ago_ms: ago(time) },
			Contact::Silent(time) => leases::Contact::Silent { for_ms: ago(time) },
		});
		let Learned { record, another } = leases::learn(self.record(), now, heard);
		let same = self.latest.take().filter(|_| !another).map(|outage| outage.id);
		self.latest = record.latest.map(|leases::Outage { from_ms, to_ms }| Outage {
			id: same.unwrap_or_else(|| random::<8>().iter().map(|byte| format!("{byte:02x}")).collect()),
			from_ms,
			to_ms,
		});
		(self.reached_ms, self.nyxid_ms) = (record.reached_ms, record.nyxid_ms);
		(self.earlier_ms, self.earlier_to_ms) = (record.earlier.sum_ms, record.earlier.to_ms);
	}
}

fn milliseconds(time: Duration) -> i64 {
	time.as_millis().try_into().unwrap_or(i64::MAX)
}

/// Whether it was less than this long ago. A time that is still to come does not count.
fn within(length: i64, time: Option<i64>, now: i64) -> bool {
	time.is_some_and(|time| (0..length).contains(&(now - time)))
}

/// The record as one transaction sees it.
#[derive(Clone)]
pub struct Seen {
	outages: Outages,
	now: i64,
}

impl Seen {
	/// Whether an end that is due may happen now. During an outage, and before it is recorded, none may.
	pub fn steady(&self) -> bool {
		leases::steady(self.outages.record(), self.now)
	}

	/// Whether the other replicas should take the calls of one that has this contact, because NyxID answers them.
	pub fn others_take_over(&self, contact: Option<Contact>) -> bool {
		let cut_off = matches!(contact, Some(Contact::Silent(time)) if time >= CUT_OFF);
		cut_off && within(leases::GAP_MS, self.outages.nyxid_ms, self.now)
	}

	/// Whether a replica takes calls before NyxID has said that it knows Guild's client. It waits as long as NyxID
	/// answers another one, so an update leaves the old replicas in place if the new ones do not reach NyxID.
	fn may_start(&self, contact: Option<Contact>) -> bool {
		match contact {
			None => false,
			Some(Contact::Answered(_)) => true,
			Some(Contact::Silent(time)) => {
				milliseconds(time) >= leases::GAP_MS && !within(leases::GAP_MS, self.outages.nyxid_ms, self.now)
			}
		}
	}

	/// How long ago the latest outage ended. Zero during one, and before it is recorded.
	pub fn steady_ms(&self) -> i64 {
		let ended = self.outages.latest.as_ref().and_then(|latest| latest.to_ms);
		if self.steady() { ended.map_or(i64::MAX, |ended| self.now - ended) } else { 0 }
	}

	/// How long all outages up to now were. The difference of two such numbers is what lies between.
	pub fn total_ms(&self) -> i64 {
		leases::total_ms(self.outages.record(), self.now)
	}

	/// What happens with the lease of this run, of which this much is left.
	pub fn due(&self, run: &RunDoc, left_ms: i64) -> Due {
		let extra = match &run.extra_lease_for {
			None => Extra::None,
			Some(id) if self.latest() == Some(id) => Extra::Latest,
			Some(_) => Extra::Earlier,
		};
		let lease = Lease { until_ms: self.now + left_ms, seconds: run.lease_seconds.unwrap_or(0), extra };
		leases::due(lease, self.outages.record(), self.now)
	}

	/// The id of the latest outage.
	pub fn latest(&self) -> Option<&String> {
		self.outages.latest.as_ref().map(|latest| &latest.id)
	}
}

async fn find(tx: &mut Tx) -> Result<Option<Seen>, Fault> {
	let found = tx.get_dated::<OutageDoc>(OutageDoc::KEY).await?;
	Ok(found.map(|(doc, now)| Seen { outages: doc.outages, now }))
}

/// Before the first record nothing is steady.
pub async fn read(cx: &mut Cx<'_>) -> Result<Seen, Fault> {
	seen(&mut cx.tx).await
}

pub async fn seen(tx: &mut Tx) -> Result<Seen, Fault> {
	Ok(find(tx).await?.unwrap_or(Seen { outages: Outages::default(), now: 0 }))
}

/// Whether the other replicas take the calls of this one now.
pub async fn others_take_over(app: &Shared) -> bool {
	let read = async { read(&mut Cx::begin(app, None).await?).await };
	app.valkey.as_ref().is_none_or(guild_valkey::Valkey::is_up)
		&& in_time(read).await.is_ok_and(|seen| seen.others_take_over(app.identity.nyxid().and_then(NyxId::contact)))
}

/// Keeps the record until the replica drains.
pub async fn watch(app: Shared) {
	let mut draining = app.draining.subscribe();
	let mut tick = interval(LOOK);
	loop {
		tokio::select! {
			_ = tick.tick() => report("outage", in_time(renew(&app)).await),
			() = drained(&mut draining) => return,
		}
	}
}

async fn renew(app: &Shared) -> Result<(), Fault> {
	let nyxid = app.identity.nyxid();
	let mut cx = Cx::begin(app, None).await?;
	let Some(seen) = find(&mut cx.tx).await? else {
		// The database's clock comes with a document, so the first one has no time yet.
		cx.tx.put(&OutageDoc { outages: Outages::default() }).await?;
		return cx.commit().await;
	};
	if let Some(nyxid) = nyxid
		&& !nyxid.client_counts()
	{
		// It takes no callers. If no other replica runs, that is an outage.
		if nyxid.refuses_client() {
			return Ok(());
		}
		let contact = nyxid.contact();
		if seen.may_start(contact) {
			nyxid.start_without_answer();
		} else if matches!(contact, Some(Contact::Silent(_))) && !within(RENEW_MS, seen.outages.silent_ms, seen.now) {
			// The others ask NyxID because of this. If it answers them, only this replica does not reach it.
			cx.tx.put(&OutageDoc { outages: Outages { silent_ms: Some(seen.now), ..seen.outages } }).await?;
			return cx.commit().await;
		}
		return Ok(());
	}
	let Seen { outages: old, now } = seen;
	// Only the answers that a caller can profit from. The others may rely on this replica.
	let takes_calls = app.answers_by.borrow().is_none() && app.keys.waits_for().is_none();
	let mut new = old.clone();
	new.learn(now, nyxid.filter(|_| takes_calls).and_then(|n| n.contact()));
	if let Some(nyxid) = nyxid {
		nyxid.keep_asking(new.in_doubt(now));
	}
	if !new.replaces(&old, now) {
		return Ok(());
	}
	cx.tx.put(&OutageDoc { outages: new.clone() }).await?;
	cx.commit().await?;
	if new.latest != old.latest
		&& let Some(Outage { id, from_ms, to_ms }) = new.latest
	{
		tracing::warn!(id, from_ms, to_ms, "an outage was recorded");
	}
	Ok(())
}

/// Asks NyxID once a second while it is silent here, or while the record says that it is silent for another
/// replica. So one replica alone makes no outage, and an outage also ends when nobody calls.
pub async fn ask_nyxid(app: Shared) {
	let mut draining = app.draining.subscribe();
	let mut tick = interval(LOOK);
	let Some(nyxid) = app.identity.nyxid() else { return };
	loop {
		tokio::select! {
			_ = tick.tick() => nyxid.ask_if_silent().await,
			() = drained(&mut draining) => return,
		}
	}
}

#[cfg(test)]
mod tests {
	use std::{collections::BTreeSet, ops::Range};

	use super::*;

	const S: i64 = 1000;

	fn silent(seconds: u64) -> Option<Contact> {
		Some(Contact::Silent(Duration::from_secs(seconds)))
	}

	fn answered(seconds: u64) -> Option<Contact> {
		Some(Contact::Answered(Duration::from_secs(seconds)))
	}

	fn latest(outages: &Outages) -> (i64, Option<i64>) {
		let latest = outages.latest.as_ref().expect("an outage was recorded");
		(latest.from_ms / S, latest.to_ms.map(|to| to / S))
	}

	fn total(outages: &Outages, now: i64) -> i64 {
		Seen { outages: outages.clone(), now }.total_ms() / S
	}

	#[test]
	fn only_a_long_gap_is_an_outage() {
		let mut outages = Outages::default();
		for now in [100, 102, 112] {
			outages.learn(now * S, None);
			assert_eq!(outages.latest, None);
		}
		outages.learn(140 * S, None);
		assert_eq!(latest(&outages), (112, Some(140)));
	}

	#[test]
	fn outages_that_are_close_become_one_and_count_once() {
		let mut outages = Outages::default();
		outages.learn(100 * S, None);
		outages.learn(120 * S, None);
		let first = outages.latest.clone().unwrap().id;
		outages.learn(125 * S, None);
		outages.learn(150 * S, None);
		assert_eq!((latest(&outages), total(&outages, 150 * S)), ((100, Some(150)), 50));
		assert_eq!(outages.latest.clone().unwrap().id, first);
		for now in [155, 161, 200] {
			outages.learn(now * S, None);
		}
		assert_eq!((latest(&outages), total(&outages, 200 * S)), ((161, Some(200)), 89));
		assert_ne!(outages.latest.unwrap().id, first);
	}

	#[test]
	fn an_outage_of_nyxid_needs_silence_everywhere_and_ends_at_the_first_answer() {
		let mut outages = Outages::default();
		outages.learn(100 * S, answered(1));
		outages.learn(108 * S, silent(12));
		assert_eq!(outages.latest, None, "another replica had an answer 9 seconds ago");
		outages.learn(112 * S, silent(16));
		assert_eq!(latest(&outages), (99, None));
		outages.learn(113 * S, answered(20));
		assert_eq!(latest(&outages), (99, None), "that answer came before the outage");
		// MongoDB goes away too, and comes back first.
		outages.learn(150 * S, silent(50));
		assert_eq!((latest(&outages), total(&outages, 150 * S)), ((99, None), 51));
		outages.learn(151 * S, answered(0));
		assert_eq!((latest(&outages), total(&outages, 190 * S)), ((99, Some(151)), 52));
	}

	#[test]
	fn a_replica_starts_with_an_answer_or_if_nobody_gets_one() {
		let may_start = |answered_ago: Option<i64>, contact| {
			let outages = Outages { nyxid_ms: answered_ago.map(|ago| (100 - ago) * S), ..Default::default() };
			Seen { outages, now: 100 * S }.may_start(contact)
		};
		assert!(!may_start(None, None), "it has not asked yet");
		assert!(may_start(Some(1), answered(0)));
		for (nobody, ago) in [(true, None), (false, Some(1)), (false, Some(9)), (true, Some(10)), (true, Some(60))] {
			assert_eq!(may_start(ago, silent(10)), nobody, "the last answer to another one was {ago:?} seconds ago");
			assert!(!may_start(ago, silent(9)), "the others may not have asked yet");
		}
	}

	#[test]
	fn nothing_ends_before_the_record_is_complete() {
		let steady = |outages: &Outages, now: i64| Seen { outages: outages.clone(), now: now * S }.steady();
		let mut outages = Outages::default();
		assert!(!steady(&outages, 100));
		outages.learn(100 * S, answered(0));
		assert!(steady(&outages, 110));
		assert!(!steady(&outages, 111), "a gap that nobody recorded yet");
		outages.learn(120 * S, silent(20));
		assert!(!steady(&outages, 120), "NyxID is away");
		outages.learn(121 * S, answered(0));
		assert!(steady(&outages, 121));
	}

	/// MongoDB is away from 100 to 120 and from 161 to 200. Before that, NyxID answered at 90.
	fn two_outages_of_mongodb() -> Outages {
		let mut outages = Outages::default();
		outages.learn(100 * S, answered(10));
		for now in [120, 128, 136, 144, 152, 161, 200] {
			outages.learn(now * S, None);
		}
		assert_eq!((latest(&outages), total(&outages, 200 * S)), ((161, Some(200)), 59));
		outages
	}

	#[test]
	fn a_late_report_counts_only_what_no_earlier_outage_has() {
		let mut outages = two_outages_of_mongodb();
		// A replica that could not write for long says that NyxID has been silent since 95.
		outages.learn(201 * S, silent(106));
		assert_eq!((latest(&outages), total(&outages, 201 * S)), ((120, None), 20 + 81));
		outages.learn(203 * S, answered(0));
		assert_eq!((latest(&outages), total(&outages, 300 * S)), ((120, Some(203)), 20 + 83));
		// NyxID has answered since then, so this one is too old to say anything.
		outages.learn(204 * S, silent(109));
		assert_eq!((latest(&outages), total(&outages, 300 * S)), ((120, Some(203)), 20 + 83));
	}

	#[test]
	fn a_late_report_moves_the_start_back_to_where_the_silence_began() {
		let mut outages = two_outages_of_mongodb();
		outages.learn(201 * S, silent(51));
		assert_eq!((latest(&outages), total(&outages, 201 * S)), ((150, None), 20 + 51));
	}

	#[test]
	fn two_replicas_that_see_other_edges_of_one_outage_count_it_once() {
		// MongoDB is away from 112 to 140. One replica has heard nothing from NyxID since 105, and the other one
		// does not know that.
		for order in [[None, silent(36)], [silent(35), None]] {
			let mut outages = Outages::default();
			outages.learn(104 * S, answered(1));
			outages.learn(112 * S, None);
			for (now, contact) in [140, 141].into_iter().zip(order) {
				outages.learn(now * S, contact);
			}
			assert_eq!((latest(&outages), total(&outages, 141 * S)), ((105, None), 36));
			outages.learn(143 * S, answered(0));
			outages.learn(144 * S, silent(39));
			assert_eq!((latest(&outages), total(&outages, 200 * S)), ((105, Some(143)), 38));
		}
	}

	#[test]
	fn no_moment_counts_twice_whatever_the_replicas_report() {
		const START: i64 = 1_000;
		let mut state = 1_u64;
		let mut below = |end: i64| {
			state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
			(state >> 33) % end as u64
		};
		let mut late = 0;
		for _ in 0..2_000 {
			let (mut outages, mut now) = (Outages::default(), START);
			// Every second that the record ever took for a part of an outage.
			let mut away = BTreeSet::new();
			outages.learn(now * S, None);
			for _ in 0..30 {
				let (before, last) = (outages.latest.clone(), total(&outages, now * S));
				now += [1, 1, 2, 9, 15, 30][below(6) as usize];
				let ago = below(now - START + 1);
				outages.learn(now * S, [None, answered(ago.min(60)), silent(ago)][below(3) as usize]);
				if let Some(outage) = &outages.latest {
					away.extend(outage.from_ms / S..outage.to_ms.map_or(now, |to| to / S));
					let moved = |old: Outage| old.id == outage.id && old.from_ms > outage.from_ms;
					late += usize::from(outages.earlier_ms > 0 && before.is_some_and(moved));
				}
				let total = total(&outages, now * S);
				assert_eq!(total, away.len() as i64, "{outages:?} at {now}");
				assert!((last..=now - START).contains(&total), "{total} after {last} at {now}");
			}
		}
		assert!(late > 200, "only {late} late reports");
	}

	/// One of a few replicas. It looks at the record once a second, and asks NyxID when `ask_if_silent` would.
	#[derive(Default)]
	struct Replica {
		/// When it does not reach NyxID.
		cut_off: Range<i64>,
		/// Before how many of 10 looks somebody calls.
		calls: i64,
		answered: Option<i64>,
		silent: Option<i64>,
		in_doubt: bool,
	}

	impl Replica {
		fn looks(&mut self, stored: &mut Outages, now: i64, called: bool) {
			if called || self.in_doubt || self.silent.is_some() {
				if self.cut_off.contains(&now) {
					self.silent.get_or_insert(now);
				} else {
					(self.answered, self.silent) = (Some(now), None);
				}
			}
			let mut new = stored.clone();
			new.learn(now, self.contact(now));
			self.in_doubt = new.in_doubt(now);
			if new.replaces(stored, now) {
				*stored = new;
			}
		}

		fn contact(&self, now: i64) -> Option<Contact> {
			let ago = |time: i64| Duration::from_millis((now - time) as u64);
			let silent = self.silent.map(|time| Contact::Silent(ago(time)));
			silent.or(self.answered.map(|time| Contact::Answered(ago(time))))
		}

		fn reaches_nyxid(&self, since: i64, now: i64) -> bool {
			self.cut_off.end <= since || now < self.cut_off.start
		}

		fn is_cut_off(&self, since: i64, now: i64) -> bool {
			self.cut_off.start <= since && now < self.cut_off.end
		}
	}

	/// Two to four replicas, each cut off from NyxID for a while or not at all. `check` gets the record before a look
	/// and after it, all replicas, and the time.
	fn simulate(mut check: impl FnMut(&Outages, &Outages, &[Replica], i64)) {
		let mut state = 1_u64;
		let mut below = |end: i64| {
			state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
			(state >> 33) as i64 % end
		};
		for _ in 0..2_000 {
			let mut stored = Outages::default();
			let mut replicas: Vec<_> = (0..2 + below(3))
				.map(|_| {
					let from = (20 + below(20)) * S;
					let calls = [0, 0, 1, 5][below(4) as usize];
					Replica { cut_off: from..from + below(60) * S, calls, ..Replica::default() }
				})
				.collect();
			if below(2) == 0 {
				replicas[0].cut_off = 0..0;
			}
			for look in 0..120 * replicas.len() as i64 {
				let (second, at) = (look / replicas.len() as i64, look as usize % replicas.len());
				let now = (1 + second) * S + at as i64 * 200 + below(100);
				let called = second == 0 || below(10) < replicas[at].calls;
				let before = stored.clone();
				replicas[at].looks(&mut stored, now, called);
				check(&before, &stored, &replicas, now);
			}
		}
	}

	#[test]
	fn nyxid_is_away_only_if_no_replica_reaches_it() {
		let (mut outages, mut spared) = (0, 0);
		let open = |stored: &Outages| leases::open(stored.record().latest);
		simulate(|before, stored, replicas, now| {
			let since = |seconds: i64| now - seconds * S;
			if open(stored) {
				let one_does = replicas.iter().any(|replica| replica.reaches_nyxid(since(3), now));
				assert!(!one_does, "a replica reaches NyxID at {now}: {stored:?}");
			}
			if open(stored) && !open(before) {
				let none_did = replicas.iter().all(|replica| replica.is_cut_off(since(6), since(1)));
				assert!(none_did, "a replica reached NyxID shortly before {now}: {stored:?}");
				outages += 1;
			}
			if replicas.iter().any(|replica| replica.silent.is_some_and(|silent| silent < since(12))) {
				let none_did = replicas.iter().all(|replica| replica.is_cut_off(since(12), now));
				assert!(open(stored) || !none_did, "NyxID is away at {now}: {stored:?}");
				spared += i32::from(!open(stored));
			}
		});
		assert!(outages > 200 && spared > 200, "{outages} outages, and {spared} looks at one replica that is cut off");
	}

	#[test]
	fn replicas_without_nyxid_give_their_calls_only_to_one_that_reaches_it() {
		let (mut one, mut several, mut alone) = (0, 0, 0);
		simulate(|_, stored, replicas, now| {
			let since = |seconds: i64| now - seconds * S;
			let seen = Seen { outages: stored.clone(), now };
			let (gone, stay): (Vec<_>, Vec<_>) =
				replicas.iter().partition(|replica| seen.others_take_over(replica.contact(now)));
			let long = |replica: &Replica| replica.silent.is_some_and(|silent| silent <= since(30));
			assert!(gone.iter().all(|replica| long(replica)), "a short silence counted at {now}: {stored:?}");
			let taken = stay.iter().any(|replica| replica.silent.is_none_or(|silent| silent > since(15)));
			assert!(gone.is_empty() || taken, "nobody is left at {now}: {stored:?}");
			if replicas.iter().any(|replica| replica.reaches_nyxid(since(5), now)) {
				assert!(!stay.iter().any(|replica| long(replica)), "it still takes calls at {now}: {stored:?}");
			}
			one += i32::from(gone.len() == 1);
			several += i32::from(gone.len() > 1);
			alone += i32::from(replicas.iter().all(long));
		});
		assert!(
			one > 200 && several > 200 && alone > 200,
			"{one} times one, {several} several, {alone} nobody reached it"
		);
	}

	#[test]
	fn a_record_of_an_older_version_goes_on_without_counting_twice() {
		let mut stored = serde_json::to_value(two_outages_of_mongodb()).unwrap();
		assert_eq!(stored.as_object_mut().unwrap().remove("earlier_to_ms"), Some((120 * S).into()));
		assert!(stored.as_object_mut().unwrap().remove("silent_ms").is_some());
		let mut outages: Outages = serde_json::from_value(stored).unwrap();
		outages.learn(201 * S, silent(106));
		assert_eq!((latest(&outages), total(&outages, 201 * S)), ((161, None), 20 + 40));
	}
}
