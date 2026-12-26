//! When a run that sent no heartbeat ends. While MongoDB or NyxID is away nobody can send one, so the service
//! keeps a record of such outages and gives time back for them.

#[cfg(verus_only)]
use vstd::prelude::*;

/// Longer than a usual change of the primary. Whatever lasts longer is an outage.
#[cfg_attr(verus_only, verus_verify)]
pub const GAP_MS: i64 = 10_000;

/// The last millisecond of the year 9999. The database's clock gives no later time.
#[cfg_attr(verus_only, verus_verify)]
pub const LAST_MS: i64 = 253_402_300_799_999;

/// A time in which nobody could send a heartbeat.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outage {
	pub from_ms: i64,
	/// None while NyxID is away.
	pub to_ms: Option<i64>,
}

/// What all replicas together know. All times are by the database's clock.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
	/// When some replica last wrote this record. None only before the first time.
	pub reached_ms: Option<i64>,
	/// When NyxID last answered some replica.
	pub nyxid_ms: Option<i64>,
	pub latest: Option<Outage>,
	pub earlier: Earlier,
}

/// All outages before the latest.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Earlier {
	/// How long they were together.
	pub sum_ms: i64,
	/// When the last of them ended. None if there was none, or if nobody noted it.
	pub to_ms: Option<i64>,
}

/// What one replica last heard from NyxID.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contact {
	/// How long ago the last answer came.
	Answered { ago_ms: i64 },
	/// For how long some question has got no answer.
	Silent { for_ms: i64 },
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Learned {
	pub record: Record,
	/// Whether the latest outage is another one than before.
	pub another: bool,
}

/// Which outage a run got more time for, since its last heartbeat.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extra {
	None,
	Latest,
	Earlier,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lease {
	pub until_ms: i64,
	pub seconds: u32,
	pub extra: Extra,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
	/// The lease is not over, or this is not the time to end one.
	Wait,
	/// Because of the latest outage, it goes on for this long from now.
	Extend {
		left_ms: i64,
	},
	End,
}

/// Outages that overlap, or have less than the gap between them, are one. A late report can move the start of the
/// latest back, but never into what counts for the earlier ones.
#[cfg_attr(verus_only, verus_spec(to =>
	requires
		known(latest),
		known(Some(Outage { from_ms, to_ms })),
		apart(earlier, latest, 0),
	ensures
		known(Some(to.0)),
		// It begins with the first of the two, or where an earlier one ended.
		to.0.from_ms <= from_ms || latest is Some && !free(earlier, latest->0, to.0.from_ms - 1),
		to.0.from_ms >= from_ms || latest is Some && to.0.from_ms == latest->0.from_ms,
		no_earlier(Some(to.0), Some(Outage { from_ms, to_ms })),
		no_earlier(Some(to.0), latest),
		is_open(Some(to.0)) ==> is_open(latest) || to_ms is None,
		forall|now: int| ended_by(latest, now) && ended_by(Some(Outage { from_ms, to_ms }), now)
			==> #[trigger] ended_by(Some(to.0), now),
		// A part of it, or one that goes on in it.
		!to.1 ==> latest is Some && to.0.from_ms <= latest->0.from_ms,
		!to.1 ==> to.2 == earlier,
		to.1 ==> to.0 == (Outage { from_ms, to_ms }) && !is_open(latest),
		to.1 && latest is Some ==> to.2.to_ms == latest->0.to_ms,
		forall|start: int| #[trigger] apart(earlier, latest, start) && start <= from_ms ==> apart(to.2, Some(to.0), start),
		forall|now: int| from_ms <= now && ended_by(latest, now)
			==> #[trigger] sum(to.2, Some(to.0), now) >= sum(earlier, latest, now),
))]
fn add(earlier: Earlier, latest: Option<Outage>, from_ms: i64, to_ms: Option<i64>) -> (Outage, bool, Earlier) {
	match latest {
		Some(Outage { from_ms: before, to_ms: None }) => {
			(Outage { from_ms: start(earlier, before, from_ms), to_ms: None }, false, earlier)
		}
		Some(Outage { from_ms: before, to_ms: Some(end) }) if from_ms - end < GAP_MS => {
			let to_ms = match to_ms {
				Some(to) if to < end => Some(end),
				_ => to_ms,
			};
			(Outage { from_ms: start(earlier, before, from_ms), to_ms }, false, earlier)
		}
		Some(Outage { from_ms: before, to_ms: Some(end) }) => {
			let earlier = Earlier { sum_ms: earlier.sum_ms + (end - before), to_ms: Some(end) };
			(Outage { from_ms, to_ms }, true, earlier)
		}
		None => (Outage { from_ms, to_ms }, true, earlier),
	}
}

/// When the latest outage began, if someone reports that a part of it began at another time.
#[cfg_attr(verus_only, verus_spec(from =>
	requires
		earlier.to_ms matches Some(end) ==> end <= before,
	ensures
		from <= before,
		from <= reported || !free(earlier, Outage { from_ms: before, to_ms: None }, from - 1),
		from == before || from >= reported,
		earlier.to_ms matches Some(end) ==> end <= from,
		earlier.to_ms is None && earlier.sum_ms > 0 ==> from == before,
))]
fn start(earlier: Earlier, before: i64, reported: i64) -> i64 {
	if before <= reported {
		return before;
	}
	match earlier.to_ms {
		Some(end) if reported < end => end,
		None if earlier.sum_ms > 0 => before,
		_ => reported,
	}
}

/// How long all outages up to now were. The difference of two such numbers is what lies between.
#[cfg_attr(verus_only, verus_spec(to =>
	requires
		sound(record),
		0 <= now_ms <= LAST_MS,
	ensures
		to == sum(record.earlier, record.latest, now_ms as int),
))]
pub fn total_ms(record: Record, now_ms: i64) -> i64 {
	let latest = match record.latest {
		Some(Outage { from_ms, to_ms: Some(to) }) => to - from_ms,
		Some(Outage { from_ms, to_ms: None }) => now_ms - from_ms,
		None => 0,
	};
	record.earlier.sum_ms + latest
}

/// Adds what one replica knows. It has just reached the database.
#[cfg_attr(verus_only, verus_spec(to =>
	requires
		sound(old),
		0 <= now_ms <= LAST_MS,
		contact matches Some(Contact::Answered { ago_ms }) ==> 0 <= ago_ms <= now_ms,
		contact matches Some(Contact::Silent { for_ms }) ==> 0 <= for_ms <= now_ms,
	ensures
		sound(to.record),
		learns(old, now_ms as int, contact, to),
))]
pub fn learn(old: Record, now_ms: i64, contact: Option<Contact>) -> Learned {
	let mut latest = old.latest;
	let mut earlier = old.earlier;
	let mut another = false;
	match old.reached_ms {
		Some(last) if now_ms - last > GAP_MS => {
			let (outage, new, before) = add(earlier, latest, last, Some(now_ms));
			latest = Some(outage);
			earlier = before;
			another = new;
		}
		_ => {}
	}
	let mut nyxid_ms = old.nyxid_ms;
	match contact {
		Some(Contact::Answered { ago_ms }) => {
			let at = now_ms - ago_ms;
			nyxid_ms = match nyxid_ms {
				Some(before) if before > at => Some(before),
				_ => Some(at),
			};
			latest = match latest {
				Some(Outage { from_ms, to_ms: None }) if at > from_ms => Some(Outage { from_ms, to_ms: Some(now_ms) }),
				_ => latest,
			};
		}
		Some(Contact::Silent { for_ms }) if !open(latest) => {
			let since = now_ms - for_ms;
			let from_ms = match nyxid_ms {
				Some(at) if at > since => at,
				_ => since,
			};
			if now_ms - from_ms > GAP_MS {
				let (outage, new, before) = add(earlier, latest, from_ms, None);
				latest = Some(outage);
				earlier = before;
				another = another || new;
			}
		}
		_ => {}
	}
	Learned { record: Record { reached_ms: Some(now_ms), nyxid_ms, latest, earlier }, another }
}

/// Whether NyxID is away, as far as the record knows.
#[cfg_attr(verus_only, verus_verify(dual_spec(is_open)))]
#[cfg_attr(verus_only, verus_spec(open =>
	ensures
		open == is_open(latest),
		open <==> latest is Some && latest->0.to_ms is None,
))]
pub fn open(latest: Option<Outage>) -> bool {
	matches!(latest, Some(Outage { to_ms: None, .. }))
}

/// Whether the record is fresh and knows of no outage that still lasts. Without that, nothing ends because of time.
#[cfg_attr(verus_only, verus_spec(steady =>
	requires
		0 <= now_ms <= LAST_MS,
		record.reached_ms matches Some(at) ==> 0 <= at <= LAST_MS,
	ensures
		steady == is_steady(record, now_ms as int),
))]
pub fn steady(record: Record, now_ms: i64) -> bool {
	match record.reached_ms {
		Some(last) => now_ms - last <= GAP_MS && !open(record.latest),
		None => false,
	}
}

/// What happens with a lease now. After an outage, a run gets one whole lease from its end, so that its worker can
/// come back. It gets this for one outage only, until its next heartbeat.
#[cfg_attr(verus_only, verus_spec(due =>
	requires
		0 <= now_ms <= LAST_MS,
		known(record.latest),
		record.reached_ms matches Some(at) ==> 0 <= at <= LAST_MS,
	ensures
		looks(lease, record, now_ms as int, due),
))]
pub fn due(lease: Lease, record: Record, now_ms: i64) -> Due {
	if now_ms < lease.until_ms || !steady(record, now_ms) {
		return Due::Wait;
	}
	match (record.latest, lease.extra) {
		(Some(Outage { to_ms: Some(end), .. }), Extra::None | Extra::Latest) => {
			let left_ms = end + lease.seconds as i64 * 1000 - now_ms;
			if left_ms > 0 { Due::Extend { left_ms } } else { Due::End }
		}
		_ => Due::End,
	}
}

#[cfg(verus_only)]
verus! {

/// The times are ones that the database's clock can give, and no outage ends before it begins.
pub open spec fn known(latest: Option<Outage>) -> bool {
	latest matches Some(outage) ==> {
		&&& 0 <= outage.from_ms <= LAST_MS
		&&& outage.to_ms matches Some(to) ==> outage.from_ms <= to <= LAST_MS
	}
}

/// What `learn` returns, and what a new record is.
pub open spec fn sound(record: Record) -> bool {
	&&& known(record.latest)
	&&& record.reached_ms matches Some(at) ==> 0 <= at <= LAST_MS
	&&& record.nyxid_ms matches Some(at) ==> 0 <= at <= LAST_MS
	&&& apart(record.earlier, record.latest, 0)
}

/// The outages lie one after the other, and none began before `start`.
pub open spec fn apart(earlier: Earlier, latest: Option<Outage>, start: int) -> bool {
	&&& earlier.sum_ms >= 0
	&&& match latest {
		None => earlier.sum_ms == 0 && earlier.to_ms is None,
		Some(outage) => {
			&&& earlier.sum_ms <= outage.from_ms - start
			&&& earlier.to_ms matches Some(end) ==> end <= outage.from_ms && earlier.sum_ms <= end - start
		},
	}
}

/// Whether this moment before the latest outage counts for none of the earlier ones, as far as one can know.
pub open spec fn free(earlier: Earlier, latest: Outage, time: int) -> bool {
	match earlier.to_ms {
		Some(end) => time >= end,
		None => earlier.sum_ms == 0 || time >= latest.from_ms,
	}
}

/// How long all outages up to now were.
pub open spec fn sum(earlier: Earlier, latest: Option<Outage>, now: int) -> int {
	earlier.sum_ms + match latest {
		None => 0,
		Some(outage) => match outage.to_ms {
			Some(to) => to - outage.from_ms,
			None => now - outage.from_ms,
		},
	}
}

/// Nothing that the record knows, and nothing that a replica says now, is from before `start`.
pub open spec fn all_after(record: Record, now: int, contact: Option<Contact>, start: int) -> bool {
	&&& start <= now
	&&& record.reached_ms matches Some(at) ==> start <= at
	&&& contact matches Some(Contact::Silent { for_ms }) ==> start <= now - for_ms
}

pub open spec fn is_steady(record: Record, now: int) -> bool {
	&&& record.reached_ms matches Some(last) && now - last <= GAP_MS
	&&& !is_open(record.latest)
}

/// The latest outage lasts until this time or longer.
pub open spec fn lasts(latest: Option<Outage>, until: int) -> bool {
	latest matches Some(outage) && (outage.to_ms matches Some(to) ==> to >= until)
}

/// The latest outage has not ended later than now.
pub open spec fn ended_by(latest: Option<Outage>, now: int) -> bool {
	latest matches Some(outage) ==> outage.to_ms matches Some(to) ==> to <= now
}

/// The latest outage was longer than a usual change of the primary.
pub open spec fn is_long(record: Record) -> bool {
	record.latest matches Some(outage) ==> match outage.to_ms {
		Some(to) => to - outage.from_ms > GAP_MS,
		None => record.reached_ms matches Some(last) && last - outage.from_ms > GAP_MS,
	}
}

/// The one outage does not end before the other one.
pub open spec fn no_earlier(latest: Option<Outage>, other: Option<Outage>) -> bool {
	other matches Some(other) ==> match other.to_ms {
		Some(to) => lasts(latest, to as int),
		None => is_open(latest),
	}
}

pub open spec fn silent_for_long(record: Record, now: int, contact: Option<Contact>) -> bool {
	&&& contact matches Some(Contact::Silent { for_ms }) && for_ms > GAP_MS
	&&& record.nyxid_ms matches Some(at) ==> now - at > GAP_MS
}

/// What `learn` promises.
pub open spec fn learns(old: Record, now: int, contact: Option<Contact>, to: Learned) -> bool {
	let new = to.record;
	&&& new.reached_ms matches Some(at) && at == now
	// If nobody reached the database for long, that is in the record.
	&&& (old.reached_ms matches Some(last) && now - last > GAP_MS) ==> lasts(new.latest, now)
	// It keeps the last answer of NyxID that any replica had.
	&&& match (contact, new.nyxid_ms) {
		(Some(Contact::Answered { ago_ms }), Some(last)) => {
			&&& last == now - ago_ms || old.nyxid_ms == Some(last)
			&&& last >= now - ago_ms && (old.nyxid_ms matches Some(at) ==> last >= at)
		},
		(Some(Contact::Answered { .. }), None) => false,
		_ => new.nyxid_ms == old.nyxid_ms,
	}
	// An outage of NyxID begins when no replica heard from it for long, as far as the record knows.
	&&& is_open(new.latest) && !is_open(old.latest) ==> silent_for_long(old, now, contact)
	&&& silent_for_long(old, now, contact) ==> is_open(new.latest)
	// It ends with the first answer that came after it began.
	&&& contact matches Some(Contact::Answered { ago_ms }) ==> is_open(new.latest) ==> now - ago_ms
		<= new.latest->0.from_ms
	&&& is_open(old.latest) && !is_open(new.latest) ==> {
		&&& contact matches Some(Contact::Answered { ago_ms }) && now - ago_ms > new.latest->0.from_ms
		&&& new.latest->0.to_ms matches Some(at) && at == now
	}
	// What the record knew about the end of an outage stays.
	&&& old.latest matches Some(before) ==> before.to_ms matches Some(at) ==> lasts(new.latest, at as int)
	&&& ended_by(old.latest, now) ==> ended_by(new.latest, now)
	// Nothing short is called an outage, as long as the clock does not go back.
	&&& is_long(old) && ended_by(old.latest, now) && (old.reached_ms matches Some(last) ==> last <= now) ==> is_long(new)
	// The outages stay apart, so no moment counts twice. Their sum never goes down.
	&&& forall|start: int| #[trigger] apart(old.earlier, old.latest, start) && all_after(old, now, contact, start)
		==> apart(new.earlier, new.latest, start)
	&&& ended_by(old.latest, now) ==> sum(new.earlier, new.latest, now) >= sum(old.earlier, old.latest, now)
	// Silence counts from its beginning, except for what an earlier outage has.
	&&& is_open(new.latest) && !is_open(old.latest) ==> {
		let from = new.latest->0.from_ms;
		||| contact matches Some(Contact::Silent { for_ms }) && from <= now - for_ms
		||| old.nyxid_ms matches Some(at) && from <= at
		||| !free(new.earlier, new.latest->0, from - 1)
	}
	&&& !to.another ==> new.earlier == old.earlier
	&&& to.another && old.latest is Some ==> new.earlier.to_ms == old.latest->0.to_ms
	&&& to.another ==> new.latest is Some && !is_open(old.latest)
	&&& !to.another ==> (new.latest is Some <==> old.latest is Some)
}

/// What `due` promises.
pub open spec fn looks(lease: Lease, record: Record, now: int, due: Due) -> bool {
	let whole = lease.seconds * 1000;
	match due {
		Due::Wait => now < lease.until_ms || !is_steady(record, now),
		Due::Extend { left_ms } => {
			&&& now >= lease.until_ms && is_steady(record, now)
			&&& !(lease.extra is Earlier) && left_ms > 0
			&&& record.latest matches Some(outage) && outage.to_ms matches Some(to) && now + left_ms == to + whole
		},
		Due::End => {
			&&& now >= lease.until_ms && is_steady(record, now)
			&&& lease.extra is Earlier || !lasts(record.latest, now - whole + 1)
		},
	}
}

/// One run, and what all replicas know.
pub struct World {
	pub now: int,
	pub record: Record,
	pub lease: Lease,
	/// Which outage the latest is.
	pub number: nat,
}

pub enum Event {
	/// A replica wrote the record.
	Learned(Option<Contact>),
	/// The worker claimed the work or sent a heartbeat.
	Beat,
	/// A replica looked whether the lease is over.
	Looked(Due),
}

pub open spec fn happens(from: World, event: Event, to: World) -> bool {
	&&& from.now <= to.now
	&&& match event {
		Event::Learned(contact) => exists|learned: Learned| {
			&&& #[trigger] learns(from.record, to.now, contact, learned)
			&&& to.record == learned.record
			&&& to.number == from.number + if learned.another { 1nat } else { 0 }
			&&& to.lease == Lease {
				extra: if learned.another && from.lease.extra is Latest { Extra::Earlier } else { from.lease.extra },
				..from.lease
			}
		},
		Event::Beat => {
			&&& to.record == from.record && to.number == from.number
			&&& to.lease.extra is None
			&&& to.lease.until_ms == to.now + to.lease.seconds * 1000
		},
		Event::Looked(due) => {
			&&& looks(from.lease, from.record, to.now, due)
			&&& to.record == from.record && to.number == from.number
			&&& to.lease.seconds == from.lease.seconds
			&&& match due {
				Due::Extend { left_ms } => to.lease.extra is Latest && to.lease.until_ms == to.now + left_ms,
				_ => to.lease == from.lease,
			}
		},
	}
}

pub open spec fn history(worlds: Seq<World>, events: Seq<Event>) -> bool {
	&&& worlds.len() == events.len() + 1
	&&& ended_by(worlds[0].record.latest, worlds[0].now)
	&&& forall|i: int| 0 <= i < events.len() ==> #[trigger] happens(worlds[i], events[i], worlds[i + 1])
}

/// The worker sent its last heartbeat with this event.
pub open spec fn last_beat(events: Seq<Event>, beat: int) -> bool {
	&&& 0 <= beat < events.len() && events[beat] is Beat
	&&& forall|i: int| beat < i < events.len() ==> !(#[trigger] events[i] is Beat)
}

/// Nobody wrote the record for long before this event.
pub open spec fn after_a_gap(worlds: Seq<World>, events: Seq<Event>, i: int) -> bool {
	&&& events[i] is Learned
	&&& worlds[i].record.reached_ms matches Some(last) && worlds[i + 1].now - last > GAP_MS
}

/// The clock did not go back, and no outage ended later than it says.
proof fn in_order(worlds: Seq<World>, events: Seq<Event>, i: int, j: int)
	requires
		history(worlds, events),
		0 <= i <= j < worlds.len(),
	ensures
		worlds[i].now <= worlds[j].now,
		ended_by(worlds[j].record.latest, worlds[j].now),
	decreases j,
{
	if i < j {
		in_order(worlds, events, i, j - 1);
		assert(happens(worlds[j - 1], events[j - 1], worlds[j - 1 + 1]));
	} else if j > 0 {
		in_order(worlds, events, 0, j - 1);
		assert(happens(worlds[j - 1], events[j - 1], worlds[j - 1 + 1]));
	}
}

/// What was an outage at some time is still known later.
proof fn stays_known(worlds: Seq<World>, events: Seq<Event>, i: int, j: int, time: int)
	requires
		history(worlds, events),
		0 <= i <= j < worlds.len(),
		time <= worlds[i].now,
		lasts(worlds[i].record.latest, time),
	ensures
		lasts(worlds[j].record.latest, time),
	decreases j - i,
{
	if i < j {
		stays_known(worlds, events, i, j - 1, time);
		in_order(worlds, events, i, j - 1);
		assert(happens(worlds[j - 1], events[j - 1], worlds[j - 1 + 1]));
	}
}

/// No replica says that NyxID was already silent before `start`.
pub open spec fn no_silence_before(start: int, event: Event, now: int) -> bool {
	event matches Event::Learned(Some(Contact::Silent { for_ms })) ==> start <= now - for_ms
}

/// All outages together are never longer than the time that has passed, whatever the replicas report and in whatever
/// order. Their sum never goes down.
proof fn no_moment_counts_twice(worlds: Seq<World>, events: Seq<Event>, start: int, i: int, j: int)
	requires
		history(worlds, events),
		0 <= i <= j < worlds.len(),
		start <= worlds[0].now,
		worlds[0].record.reached_ms matches Some(at) ==> start <= at,
		apart(worlds[0].record.earlier, worlds[0].record.latest, start),
		forall|k: int| 0 <= k < events.len() ==> no_silence_before(start, #[trigger] events[k], worlds[k + 1].now),
	ensures
		({
			let total = |n: int| sum(worlds[n].record.earlier, worlds[n].record.latest, worlds[n].now);
			total(i) <= total(j) <= worlds[j].now - start
		}),
{
	outages_stay_apart(worlds, events, start, j);
	in_order(worlds, events, 0, j);
	the_sum_grows(worlds, events, i, j);
}

proof fn outages_stay_apart(worlds: Seq<World>, events: Seq<Event>, start: int, j: int)
	requires
		history(worlds, events),
		0 <= j < worlds.len(),
		start <= worlds[0].now,
		worlds[0].record.reached_ms matches Some(at) ==> start <= at,
		apart(worlds[0].record.earlier, worlds[0].record.latest, start),
		forall|k: int| 0 <= k < events.len() ==> no_silence_before(start, #[trigger] events[k], worlds[k + 1].now),
	ensures
		apart(worlds[j].record.earlier, worlds[j].record.latest, start),
		worlds[j].record.reached_ms matches Some(at) ==> start <= at,
	decreases j,
{
	if j > 0 {
		outages_stay_apart(worlds, events, start, j - 1);
		in_order(worlds, events, 0, j);
		assert(happens(worlds[j - 1], events[j - 1], worlds[j - 1 + 1]));
	}
}

proof fn the_sum_grows(worlds: Seq<World>, events: Seq<Event>, i: int, j: int)
	requires
		history(worlds, events),
		0 <= i <= j < worlds.len(),
	ensures
		sum(worlds[i].record.earlier, worlds[i].record.latest, worlds[i].now)
			<= sum(worlds[j].record.earlier, worlds[j].record.latest, worlds[j].now),
	decreases j - i,
{
	if i < j {
		the_sum_grows(worlds, events, i, j - 1);
		in_order(worlds, events, i, j - 1);
		assert(happens(worlds[j - 1], events[j - 1], worlds[j - 1 + 1]));
	}
}

/// The end of a lease lies one lease after the last heartbeat. If it lies later, it is not more than one lease after
/// the end of an outage.
proof fn the_end_of_a_lease(worlds: Seq<World>, events: Seq<Event>, beat: int, j: int)
	requires
		history(worlds, events),
		last_beat(events, beat),
		beat < j < worlds.len(),
	ensures
		({
			let (first, lease, whole) = (worlds[beat + 1], worlds[j].lease, worlds[j].lease.seconds * 1000);
			&&& lease.seconds == first.lease.seconds
			&&& lease.until_ms >= first.now + whole
			&&& lease.until_ms == first.now + whole || lasts(worlds[j].record.latest, lease.until_ms - whole)
			&&& lease.until_ms - whole <= worlds[j].now
		}),
	decreases j - beat,
{
	assert(happens(worlds[j - 1], events[j - 1], worlds[j - 1 + 1]));
	in_order(worlds, events, 0, j);
	in_order(worlds, events, 0, j - 1);
	if j > beat + 1 {
		the_end_of_a_lease(worlds, events, beat, j - 1);
		assert(!(events[j - 1] is Beat));
	}
}

/// A run ends only after a whole lease without a heartbeat in which nothing kept its worker from sending one. In
/// this time, the record was never old and knew of no outage. The one exception is a run that already got more time
/// for an outage before the latest one.
proof fn a_worker_had_a_whole_lease(worlds: Seq<World>, events: Seq<Event>, beat: int)
	requires
		history(worlds, events),
		last_beat(events, beat),
		events.last() == Event::Looked(Due::End),
	ensures
		({
			let (end, lease) = (worlds.last().now, worlds.last().lease);
			let start = end - lease.seconds * 1000;
			&&& worlds[beat + 1].now <= start
			&&& worlds.last().record.reached_ms matches Some(last) && end - last <= GAP_MS
			&&& lease.extra is Earlier || {
				&&& forall|i: int| 0 <= i < events.len() && #[trigger] after_a_gap(worlds, events, i)
					==> worlds[i + 1].now <= start
				&&& forall|i: int| 0 <= i < worlds.len() && #[trigger] is_open(worlds[i].record.latest)
					==> worlds[i].now <= start
			}
		}),
{
	let last = events.len() - 1;
	assert(happens(worlds[last], events[last], worlds[last + 1]));
	the_end_of_a_lease(worlds, events, beat, last + 1);
	let (end, lease) = (worlds.last().now, worlds.last().lease);
	let start = end - lease.seconds * 1000;
	if !(lease.extra is Earlier) {
		assert forall|i: int| 0 <= i < events.len() && #[trigger] after_a_gap(worlds, events, i) implies worlds[i
			+ 1].now <= start by {
			assert(happens(worlds[i], events[i], worlds[i + 1]));
			stays_known(worlds, events, i + 1, last + 1, worlds[i + 1].now);
		}
		assert forall|i: int| 0 <= i < worlds.len() && #[trigger] is_open(worlds[i].record.latest) implies worlds[i].now
			<= start by {
			stays_known(worlds, events, i, last + 1, worlds[i].now);
		}
	}
}

/// A lease that nobody confirms ends. Whoever looks one lease after the last heartbeat and after the latest outage
/// ends it, unless the record is old or knows of an outage that still lasts.
proof fn a_lost_run_ends(worlds: Seq<World>, events: Seq<Event>, beat: int, due: Due)
	requires
		history(worlds, events),
		last_beat(events, beat),
		events.last() == Event::Looked(due),
		is_steady(worlds.last().record, worlds.last().now),
		worlds[beat + 1].now + worlds.last().lease.seconds * 1000 <= worlds.last().now,
		!lasts(worlds.last().record.latest, worlds.last().now - worlds.last().lease.seconds * 1000 + 1),
	ensures
		due is End,
{
	let last = events.len() - 1;
	assert(happens(worlds[last], events[last], worlds[last + 1]));
	assert(beat < last);
	the_end_of_a_lease(worlds, events, beat, last);
}

/// Between two heartbeats, a run gets more time for one outage only.
proof fn more_time_for_one_outage(worlds: Seq<World>, events: Seq<Event>, i: int, j: int)
	requires
		history(worlds, events),
		0 <= i < j < events.len(),
		events[i] matches Event::Looked(due) && due is Extend,
		events[j] matches Event::Looked(due) && due is Extend,
		forall|k: int| i < k < j ==> !(#[trigger] events[k] is Beat),
	ensures
		worlds[i].number == worlds[j].number,
{
	assert(happens(worlds[i], events[i], worlds[i + 1]));
	given_once(worlds, events, i, j);
	assert(happens(worlds[j], events[j], worlds[j + 1]));
}

proof fn given_once(worlds: Seq<World>, events: Seq<Event>, i: int, j: int)
	requires
		history(worlds, events),
		0 <= i < j < worlds.len(),
		events[i] matches Event::Looked(due) && due is Extend,
		forall|k: int| i < k < j ==> !(#[trigger] events[k] is Beat),
	ensures
		worlds[j].lease.extra is Earlier || (worlds[j].lease.extra is Latest && worlds[j].number == worlds[i].number),
	decreases j - i,
{
	assert(happens(worlds[j - 1], events[j - 1], worlds[j - 1 + 1]));
	if j > i + 1 {
		given_once(worlds, events, i, j - 1);
		assert(!(events[j - 1] is Beat));
	}
}

} // verus!
