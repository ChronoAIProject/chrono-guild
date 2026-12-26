//! Times in which no worker could send a heartbeat, because MongoDB or NyxID was away. MongoDB holds the
//! record, so it is still there when every replica was started again. Whoever ends a lease or an offer
//! reads it in the same transaction.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{
	app::Shared,
	background::{drained, in_time, interval, report},
	cx::Cx,
	docs::{OutageDoc, RunDoc},
	fault::Fault,
	nyxid::Contact,
	store::Tx,
	vault::random,
};

/// Longer than a usual change of the primary.
const GAP_MS: i64 = 10_000;
const RENEW_MS: i64 = 2_000;
const LOOK: Duration = Duration::from_secs(1);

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
	/// When NyxID last answered some replica.
	nyxid_ms: Option<i64>,
	latest: Option<Outage>,
	/// The length of all outages before the latest.
	earlier_ms: i64,
	/// When the last of them ended. None if there was none, or if an older version recorded it.
	#[serde(default)]
	earlier_to_ms: Option<i64>,
}

impl Outage {
	fn length(&self, now: i64) -> i64 {
		self.to_ms.unwrap_or(now) - self.from_ms
	}
}

impl Outages {
	/// Outages that overlap, or have less than the gap between them, are one. A late report can move the start of
	/// the latest back, but never into what `earlier_ms` counts already.
	fn add(&mut self, from: i64, to: Option<i64>) {
		match &mut self.latest {
			Some(latest) if latest.to_ms.is_none_or(|end| from - end < GAP_MS) => {
				let unknown = (self.earlier_ms > 0).then_some(latest.from_ms);
				let counted = self.earlier_to_ms.or(unknown).unwrap_or(i64::MIN);
				latest.from_ms = latest.from_ms.min(from.max(counted));
				latest.to_ms = latest.to_ms.zip(to).map(|(a, b)| a.max(b));
			}
			latest => {
				self.earlier_ms += latest.as_ref().map_or(0, |ended| ended.length(from));
				self.earlier_to_ms = latest.as_ref().and_then(|ended| ended.to_ms);
				let id = random::<8>().iter().map(|byte| format!("{byte:02x}")).collect();
				*latest = Some(Outage { id, from_ms: from, to_ms: to });
			}
		}
	}

	fn gap(&self, now: i64) -> Option<i64> {
		self.reached_ms.filter(|last| now - last > GAP_MS)
	}

	fn open(&self) -> bool {
		self.latest.as_ref().is_some_and(|latest| latest.to_ms.is_none())
	}

	/// Adds what one replica knows. It has just reached MongoDB.
	fn learn(&mut self, now: i64, nyxid: Option<Contact>) {
		if let Some(last) = self.gap(now) {
			self.add(last, Some(now));
		}
		self.reached_ms = Some(now);
		match nyxid {
			Some(Contact::Answered(ago)) => {
				let at = now - milliseconds(ago);
				self.nyxid_ms = self.nyxid_ms.max(Some(at));
				if let Some(latest) = self.latest.as_mut().filter(|o| o.to_ms.is_none() && at > o.from_ms) {
					latest.to_ms = Some(now);
				}
			}
			Some(Contact::Silent(since)) if !self.open() && milliseconds(since) > GAP_MS => {
				let from = self.nyxid_ms.unwrap_or(i64::MIN).max(now - milliseconds(since));
				if now - from > GAP_MS {
					self.add(from, None);
				}
			}
			_ => {}
		}
	}
}

fn milliseconds(time: Duration) -> i64 {
	time.as_millis().try_into().unwrap_or(i64::MAX)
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
		self.outages.reached_ms.is_some() && self.outages.gap(self.now).is_none() && !self.outages.open()
	}

	/// How long ago the latest outage ended. Zero during one, and before it is recorded.
	pub fn steady_ms(&self) -> i64 {
		let ended = self.outages.latest.as_ref().and_then(|latest| latest.to_ms);
		if self.steady() { ended.map_or(i64::MAX, |ended| self.now - ended) } else { 0 }
	}

	/// How long all outages up to now were. The difference of two such numbers is what lies between.
	pub fn total_ms(&self) -> i64 {
		self.outages.earlier_ms + self.outages.latest.as_ref().map_or(0, |latest| latest.length(self.now))
	}

	/// How much longer this run may go on because of the latest outage, and which one that is. A run gets
	/// this for one outage only, until its next heartbeat.
	pub fn extra_lease(&self, run: &RunDoc) -> Option<(i64, String)> {
		let latest = self.outages.latest.as_ref()?;
		let another = run.extra_lease_for.as_ref().is_some_and(|id| *id != latest.id);
		let left = guild_rules::extra_lease_ms(latest.to_ms?, run.lease_seconds?, self.now, another)?;
		Some((left, latest.id.clone()))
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
	let Some(Seen { outages: old, now }) = find(&mut cx.tx).await? else {
		// The database's clock comes with a document, so the first one has no time yet.
		cx.tx.put(&OutageDoc { outages: Outages::default() }).await?;
		return cx.commit().await;
	};
	if !app.identity.client_counts() {
		// It takes no callers. If no other replica runs, that is an outage.
		return Ok(());
	}
	let mut new = old.clone();
	new.learn(now, nyxid.and_then(|n| n.contact()));
	if let Some(nyxid) = nyxid {
		nyxid.keep_asking(new.open());
	}
	let fresh = old.reached_ms.is_some_and(|last| (0..RENEW_MS).contains(&(now - last)));
	if fresh && new.latest == old.latest {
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

/// Asks NyxID once a second while it is silent here, or while the record says that it is away. So the
/// outage also ends when nobody calls.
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
	use std::collections::BTreeSet;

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

	#[test]
	fn a_record_of_an_older_version_goes_on_without_counting_twice() {
		let mut stored = serde_json::to_value(two_outages_of_mongodb()).unwrap();
		assert_eq!(stored.as_object_mut().unwrap().remove("earlier_to_ms"), Some((120 * S).into()));
		let mut outages: Outages = serde_json::from_value(stored).unwrap();
		outages.learn(201 * S, silent(106));
		assert_eq!((latest(&outages), total(&outages, 201 * S)), ((161, None), 20 + 40));
	}
}
