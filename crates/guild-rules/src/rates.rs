//! How many requests a limit lets in. It keeps one moment only, at which its allowance is full again, and each
//! request that gets in puts it off. All times are in microseconds.

#[cfg(verus_only)]
use vstd::prelude::*;

/// The clock of a replica starts with it, so it stays below this for 146,000 years.
#[cfg_attr(verus_only, verus_verify)]
pub const LATEST_US: u64 = 4_611_686_018_427_387_904;

/// The allowance of one limit. One more request gets in each `every_us`, and this many can come at once.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
	pub every_us: u64,
	pub burst: u64,
}

/// What a request finds at one limit.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
	/// The allowance is full again then, if the request gets in.
	pub full_us: u64,
	/// 0 if there is room.
	pub wait_us: u64,
}

/// What each of this many replicas gives when it counts alone. With 1, it is the whole limit.
#[cfg_attr(verus_only, verus_spec(share =>
	requires
		replicas >= 1,
	ensures
		shares(per_second, burst, replicas, share),
))]
pub fn share(per_second: u32, burst: u32, replicas: u32) -> Share {
	let rate = if per_second == 0 { 1 } else { per_second };
	let every_us = if rate > 1_000_000 { 1 } else { 1_000_000 / rate };
	let each = if burst < replicas { 1 } else { burst / replicas };
	#[cfg(verus_only)]
	proof! {
		the_parts_fit(burst as int, replicas as int);
		the_interval_is_right(rate as int);
		the_shares_fit(every_us as int, each as int, replicas as int);
		assert((every_us as u64 * replicas as u64) as u64 == every_us * replicas);
	}
	Share { every_us: every_us as u64 * replicas as u64, burst: each as u64 }
}

/// Looks at one limit. `full_us` is what it kept from the last request that got in.
#[cfg_attr(verus_only, verus_spec(found =>
	requires
		usable(share),
		now_us <= LATEST_US,
		full_us matches Some(at) ==> at <= LATEST_US + MOST_US,
	ensures
		finds(full_us, now_us as int, share, found),
		found.wait_us == 0 ==> found.full_us <= LATEST_US + MOST_US,
))]
pub fn find(full_us: Option<u64>, now_us: u64, share: Share) -> Found {
	let from = match full_us {
		Some(at) if at > now_us => at,
		_ => now_us,
	};
	let full_us = from + share.every_us;
	Found { full_us, wait_us: full_us.saturating_sub(now_us + share.every_us * share.burst) }
}

/// The limit that refuses a request, the one with the longest wait. None if all of them have room.
#[cfg_attr(verus_only, verus_spec(which =>
	ensures
		refuses(found@, which),
))]
pub fn refusing(found: &[Found]) -> Option<usize> {
	let mut which: Option<usize> = None;
	let mut at = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			at <= found.len(),
			which matches Some(i) ==> i < at,
			refuses(found@.take(at as int), which),
		decreases
			found.len() - at,
	))]
	while at < found.len() {
		let longest = match which {
			Some(i) => found[i].wait_us,
			None => 0,
		};
		if found[at].wait_us > longest {
			which = Some(at);
		}
		at += 1;
	}
	#[cfg(verus_only)]
	proof! {
		assert(found@.take(at as int) =~= found@);
	}
	which
}

#[cfg(verus_only)]
verus! {

/// The largest allowance, for the largest settings.
pub spec const MOST_US: int = 1_000_000int * 0xffff_ffff;

pub open spec fn usable(share: Share) -> bool {
	1 <= share.every_us <= MOST_US && share.burst >= 1 && share.every_us * share.burst <= MOST_US
}

/// The time between two requests under the whole limit. It is rounded down to a microsecond.
pub open spec fn interval(per_second: u32) -> int {
	if per_second == 0 {
		1_000_000
	} else if per_second > 1_000_000 {
		1
	} else {
		1_000_000int / per_second as int
	}
}

pub open spec fn larger(a: int, b: int) -> int {
	if a > b { a } else { b }
}

/// What `share` promises.
pub open spec fn shares(per_second: u32, burst: u32, replicas: u32, share: Share) -> bool {
	&&& usable(share)
	&&& share.every_us == interval(per_second) * replicas
	// All of them together have the whole burst at most, or one each where there are more of them.
	&&& share.burst * replicas <= larger(burst as int, replicas as int)
	&&& replicas == 1 ==> share.burst == larger(burst as int, 1)
}

/// What `find` promises.
pub open spec fn finds(full: Option<u64>, now: int, share: Share, found: Found) -> bool {
	let from = if full is Some { larger(full->0 as int, now) } else { now };
	&&& found.full_us == from + share.every_us
	&&& found.wait_us == larger(0, found.full_us - now - share.every_us * share.burst)
}

/// What `refusing` promises.
pub open spec fn refuses(found: Seq<Found>, which: Option<usize>) -> bool {
	match which {
		Some(i) => {
			&&& i < found.len() && found[i as int].wait_us > 0
			&&& forall|other: int| 0 <= other < found.len() ==> #[trigger] found[other].wait_us <= found[i as int].wait_us
		},
		None => forall|other: int| 0 <= other < found.len() ==> #[trigger] found[other].wait_us == 0,
	}
}

proof fn the_parts_fit(burst: int, replicas: int)
	requires
		burst >= 0,
		replicas >= 1,
	ensures
		burst >= replicas ==> 1 <= burst / replicas && (burst / replicas) * replicas <= burst,
		replicas == 1 ==> burst / replicas == burst,
{
	assert(replicas == 1 ==> burst / replicas == burst) by (nonlinear_arith);
	assert(burst >= replicas ==> 1 <= burst / replicas) by (nonlinear_arith) requires replicas >= 1;
	assert((burst / replicas) * replicas <= burst) by (nonlinear_arith) requires replicas >= 1, burst >= 0;
}

proof fn the_interval_is_right(per_second: int)
	ensures
		0 < per_second <= 1_000_000 ==> 1 <= 1_000_000int / per_second <= 1_000_000,
{
	assert(0 < per_second <= 1_000_000 ==> 1 <= 1_000_000int / per_second <= 1_000_000) by (nonlinear_arith);
}

proof fn the_shares_fit(every: int, burst: int, replicas: int)
	requires
		1 <= every <= 1_000_000,
		1 <= replicas <= 0xffff_ffff,
		1 <= burst,
		burst == 1 || burst * replicas <= 0xffff_ffff,
	ensures
		1 <= every * replicas <= MOST_US,
		(every * replicas) * burst <= MOST_US,
{
	assert(1 <= every * replicas <= 1_000_000 * replicas) by (nonlinear_arith)
		requires 1 <= every <= 1_000_000, replicas >= 1;
	assert((every * replicas) * burst == every * (burst * replicas)) by (nonlinear_arith);
	if burst != 1 {
		assert(every * (burst * replicas) <= 1_000_000 * (burst * replicas)) by (nonlinear_arith)
			requires every <= 1_000_000, burst * replicas >= 0;
	}
}

/// What can happen at one limit of one replica.
pub enum Step {
	LetIn(Found),
	Refused(Found),
	/// There was room here, but another limit refused the request.
	RefusedElsewhere,
	/// The replica forgot the limit, because its allowance was full again.
	Forgotten,
}

pub struct Moment {
	pub at: int,
	pub step: Step,
	/// What the replica keeps afterwards.
	pub full: Option<u64>,
}

pub open spec fn before(steps: Seq<Moment>, first: Option<u64>, i: int) -> Option<u64> {
	if i <= 0 { first } else { steps[i - 1].full }
}

pub open spec fn happens(steps: Seq<Moment>, first: Option<u64>, share: Share, i: int) -> bool {
	let (had, now) = (before(steps, first, i), steps[i]);
	&&& 0 <= now.at && (i > 0 ==> steps[i - 1].at <= now.at)
	&&& match now.step {
		Step::LetIn(found) => finds(had, now.at, share, found) && found.wait_us == 0 && now.full == Some(found.full_us),
		Step::Refused(found) => finds(had, now.at, share, found) && found.wait_us > 0 && now.full == had,
		Step::RefusedElsewhere => now.full == had,
		Step::Forgotten => had is Some && had->0 <= now.at && now.full is None,
	}
}

/// Any number of steps in any order, on a clock that never goes back.
pub open spec fn history(steps: Seq<Moment>, first: Option<u64>, share: Share) -> bool {
	forall|i: int| 0 <= i < steps.len() ==> #[trigger] happens(steps, first, share, i)
}

/// How many got in from the step `from` on and before the step `to`.
pub open spec fn let_in(steps: Seq<Moment>, from: int, to: int) -> int
	decreases to - from,
{
	if to <= from { 0 } else { let_in(steps, from, to - 1) + if steps[to - 1].step is LetIn { 1int } else { 0 } }
}

/// In any stretch of time, one replica lets in at most the burst, and one more for each interval.
proof fn never_more_than_the_limit(
	steps: Seq<Moment>,
	first: Option<u64>,
	share: Share,
	from: int,
	to: int,
	start: int,
	end: int,
)
	requires
		usable(share),
		history(steps, first, share),
		0 <= from <= to <= steps.len(),
		start <= end,
		forall|i: int| from <= i < to ==> start <= (#[trigger] steps[i]).at <= end,
	ensures
		let_in(steps, from, to) * share.every_us <= end - start + share.burst * share.every_us,
		// The moment that is kept goes up with each of them. It is forgotten only when it is over.
		from < to ==> start + let_in(steps, from, to) * share.every_us
			<= larger(steps[to - 1].at, if steps[to - 1].full is Some { steps[to - 1].full->0 as int } else { 0 }),
	decreases to - from,
{
	let every = share.every_us as int;
	assert(share.burst * share.every_us == share.every_us * share.burst) by (nonlinear_arith);
	if from < to {
		let last = to - 1;
		never_more_than_the_limit(steps, first, share, from, last, start, end);
		assert(happens(steps, first, share, last));
		let count = let_in(steps, from, last);
		assert((count + 1) * every == count * every + every) by (nonlinear_arith);
		assert(from == last ==> count * every == 0) by (nonlinear_arith) requires from == last ==> count == 0;
		let had = before(steps, first, last);
		let kept = if had is Some { had->0 as int } else { 0 };
		assert(start + count * every <= larger(steps[last].at, kept));
		if steps[last].step is LetIn {
			assert(let_in(steps, from, to) == count + 1);
			assert(let_in(steps, from, to) * every == count * every + every);
			assert(steps[last].full->0 >= start + count * every + every);
		} else {
			assert(let_in(steps, from, to) == count);
		}
	} else {
		assert(0 * every == 0) by (nonlinear_arith);
		assert(share.burst * every >= 0) by (nonlinear_arith) requires share.burst >= 1, every >= 1;
	}
}

/// One replica that counts alone, and some of its steps.
pub struct Alone {
	pub first: Option<u64>,
	pub steps: Seq<Moment>,
	pub from: int,
	pub to: int,
}

pub open spec fn all_let_in(alone: Seq<Alone>, n: int) -> int
	decreases n,
{
	if n <= 0 { 0 } else { all_let_in(alone, n - 1) + let_in(alone[n - 1].steps, alone[n - 1].from, alone[n - 1].to) }
}

/// Without Valkey, all replicas together still keep to the whole limit. Only where there are more replicas than the
/// burst has requests, each of them lets one in.
proof fn together_they_keep_to_the_limit(
	alone: Seq<Alone>,
	per_second: u32,
	burst: u32,
	replicas: u32,
	share: Share,
	start: int,
	end: int,
)
	requires
		alone.len() <= replicas,
		replicas >= 1,
		shares(per_second, burst, replicas, share),
		start <= end,
		forall|r: int| 0 <= r < alone.len() ==> {
			let one = #[trigger] alone[r];
			&&& history(one.steps, one.first, share)
			&&& 0 <= one.from <= one.to <= one.steps.len()
			&&& forall|i: int| one.from <= i < one.to ==> start <= (#[trigger] one.steps[i]).at <= end
		},
	ensures
		all_let_in(alone, alone.len() as int) * interval(per_second)
			<= end - start + larger(burst as int, replicas as int) * interval(per_second),
{
	let (all, n, every) = (all_let_in(alone, alone.len() as int), alone.len() as int, interval(per_second));
	let each = end - start + share.burst * share.every_us;
	the_sum(alone, share, start, end, n);
	assert(each >= 0) by (nonlinear_arith) requires
		each == end - start + share.burst * share.every_us, end >= start, share.burst >= 0, share.every_us >= 0;
	assert(n * each <= replicas * each) by (nonlinear_arith) requires n <= replicas, each >= 0;
	assert(all * share.every_us == replicas * (all * every)) by (nonlinear_arith) requires share.every_us == every * replicas;
	assert(replicas * each == replicas * (end - start + share.burst * share.every_us)) by (nonlinear_arith)
		requires each == end - start + share.burst * share.every_us;
	assert(all * every <= each) by (nonlinear_arith) requires replicas * (all * every) <= replicas * each, replicas >= 1;
	assert(share.burst * share.every_us == (share.burst * replicas) * every) by (nonlinear_arith)
		requires share.every_us == every * replicas;
	assert((share.burst * replicas) * every <= larger(burst as int, replicas as int) * every) by (nonlinear_arith)
		requires share.burst * replicas <= larger(burst as int, replicas as int), every >= 0;
}

proof fn the_sum(alone: Seq<Alone>, share: Share, start: int, end: int, n: int)
	requires
		usable(share),
		start <= end,
		0 <= n <= alone.len(),
		forall|r: int| 0 <= r < alone.len() ==> {
			let one = #[trigger] alone[r];
			&&& history(one.steps, one.first, share)
			&&& 0 <= one.from <= one.to <= one.steps.len()
			&&& forall|i: int| one.from <= i < one.to ==> start <= (#[trigger] one.steps[i]).at <= end
		},
	ensures
		all_let_in(alone, n) * share.every_us <= n * (end - start + share.burst * share.every_us),
	decreases n,
{
	let (every, each) = (share.every_us as int, end - start + share.burst * share.every_us);
	if n > 0 {
		let one = alone[n - 1];
		the_sum(alone, share, start, end, n - 1);
		never_more_than_the_limit(one.steps, one.first, share, one.from, one.to, start, end);
		let (fewer, more) = (all_let_in(alone, n - 1), let_in(one.steps, one.from, one.to));
		assert((fewer + more) * every == fewer * every + more * every) by (nonlinear_arith);
		assert(n * each == (n - 1) * each + each) by (nonlinear_arith);
	} else {
		assert(0 * every == 0 && 0 * each == 0) by (nonlinear_arith);
	}
}

/// A request is refused only if it would be one too many. Then there is an earlier moment from which on more would
/// have come than the burst and one for each interval. So nobody who keeps to the limit is ever refused.
proof fn who_keeps_to_the_limit_gets_in(steps: Seq<Moment>, share: Share, refused: int) -> (since: int)
	requires
		usable(share),
		history(steps, None, share),
		0 <= refused < steps.len(),
		steps[refused].step is Refused,
	ensures
		0 <= since < refused,
		steps[since].step is LetIn,
		(let_in(steps, since, refused) + 1) * share.every_us
			> steps[refused].at - steps[since].at + share.burst * share.every_us,
{
	let every = share.every_us as int;
	assert(happens(steps, None, share, refused));
	assert(share.every_us * share.burst >= share.every_us) by (nonlinear_arith) requires share.burst >= 1, share.every_us >= 1;
	assert(share.burst * share.every_us == share.every_us * share.burst) by (nonlinear_arith);
	let since = used_since(steps, share, refused);
	let count = let_in(steps, since, refused);
	assert((count + 1) * every == count * every + every) by (nonlinear_arith);
	since
}

/// What a limit keeps comes from the requests since the last moment at which its allowance was full.
proof fn used_since(steps: Seq<Moment>, share: Share, n: int) -> (since: int)
	requires
		history(steps, None, share),
		0 <= n <= steps.len(),
	ensures
		before(steps, None, n) matches Some(full) ==> {
			&&& 0 <= since < n
			&&& steps[since].step is LetIn
			&&& full == steps[since].at + let_in(steps, since, n) * share.every_us
		},
	decreases n,
{
	let every = share.every_us as int;
	if n <= 0 {
		return 0;
	}
	let last = n - 1;
	let since = used_since(steps, share, last);
	assert(happens(steps, None, share, last));
	let had = before(steps, None, last);
	if steps[last].step is LetIn && (had is None || had->0 <= steps[last].at) {
		assert(let_in(steps, last, last) == 0);
		assert(1 * every == every) by (nonlinear_arith);
		return last;
	}
	let count = let_in(steps, since, last);
	assert((count + 1) * every == count * every + every) by (nonlinear_arith);
	since
}

/// If nobody else comes in between, a request that waits as long as it was told gets in at every limit, and not
/// before.
proof fn the_wait_is_right(
	fulls: Seq<Option<u64>>,
	shares: Seq<Share>,
	now: int,
	found: Seq<Found>,
	which: usize,
	later: int,
	again: Seq<Found>,
)
	requires
		fulls.len() == found.len() == again.len() == shares.len(),
		forall|i: int| 0 <= i < shares.len() ==> usable(#[trigger] shares[i]),
		forall|i: int| 0 <= i < found.len() ==> finds(fulls[i], now, shares[i], #[trigger] found[i]),
		refuses(found, Some(which)),
		now <= later,
		forall|i: int| 0 <= i < found.len() ==> finds(fulls[i], later, shares[i], #[trigger] again[i]),
	ensures
		refuses(again, None) <==> later >= now + found[which as int].wait_us,
{
	assert forall|i: int| 0 <= i < found.len() implies (#[trigger] again[i].wait_us == 0
		<==> later >= now + found[i].wait_us) by {
		let share = shares[i];
		assert(usable(share));
		assert(finds(fulls[i], now, share, found[i]));
		assert(finds(fulls[i], later, share, again[i]));
		assert(share.every_us * share.burst >= share.every_us) by (nonlinear_arith)
			requires share.burst >= 1, share.every_us >= 1;
	}
	if refuses(again, None) {
		assert(again[which as int].wait_us == 0);
	}
	if later >= now + found[which as int].wait_us {
		assert forall|i: int| 0 <= i < again.len() implies #[trigger] again[i].wait_us == 0 by {
			assert(found[i].wait_us <= found[which as int].wait_us);
		}
	}
}

} // verus!
