//! How many runs and how much spend count toward a limit on the last `period_ms`.

#[cfg(verus_only)]
use vstd::prelude::*;

/// What was used until this moment, and after the end of the part before. The whole part counts until its
/// end is one period ago.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
	pub end_ms: i64,
	pub runs: u64,
	pub spend: u64,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
	Runs,
	Spend,
}

#[cfg_attr(verus_only, verus_verify(dual_spec(amount)))]
#[cfg_attr(verus_only, verus_spec(used => ensures used == amount(kind, part)))]
pub fn of(kind: Kind, part: Part) -> u64 {
	match kind {
		Kind::Runs => part.runs,
		Kind::Spend => part.spend,
	}
}

/// What counts now. It is the exact sum, or the largest number if the sum does not fit.
#[cfg_attr(verus_only, verus_spec(used =>
	requires in_range(parts@, now_ms, period_ms),
	ensures used == capped(counted(parts@, kind, now_ms as int, period_ms as int, 0)),
))]
pub fn used(parts: &[Part], kind: Kind, now_ms: i64, period_ms: i64) -> u64 {
	let mut sum = 0u64;
	let mut at = parts.len();
	#[cfg_attr(verus_only, verus_spec(
		invariant
			at <= parts.len(),
			in_range(parts@, now_ms, period_ms),
			sum == capped(counted(parts@, kind, now_ms as int, period_ms as int, at as int)),
		decreases at,
	))]
	while at > 0 {
		at -= 1;
		if parts[at].end_ms + period_ms > now_ms {
			sum = sum.saturating_add(of(kind, parts[at]));
		}
	}
	sum
}

/// When there is room again for a limit that is used up now, if nothing more is used. It is the first such
/// moment. There is none if waiting never helps, and that is only so for a limit of 0.
#[cfg_attr(verus_only, verus_spec(room =>
	requires
		in_range(parts@, now_ms, period_ms),
		in_order(parts@),
		counted(parts@, kind, now_ms as int, period_ms as int, 0) >= most,
	ensures
		room is None <==> most == 0,
		room matches Some(at) ==> {
			&&& at > now_ms
			&&& counted(parts@, kind, at as int, period_ms as int, 0) < most
			&&& forall|sooner: int| now_ms <= sooner < at
				==> #[trigger] counted(parts@, kind, sooner, period_ms as int, 0) >= most
		},
))]
pub fn room_at(parts: &[Part], kind: Kind, most: u64, now_ms: i64, period_ms: i64) -> Option<i64> {
	let mut left = 0u64;
	let mut at = parts.len();
	if most == 0 {
		return None;
	}
	#[cfg_attr(verus_only, verus_spec(
		invariant
			at <= parts.len(),
			most > 0,
			in_range(parts@, now_ms, period_ms),
			in_order(parts@),
			counted(parts@, kind, now_ms as int, period_ms as int, 0) >= most,
			left == counted(parts@, kind, now_ms as int, period_ms as int, at as int),
			left < most,
		decreases at,
	))]
	while at > 0 {
		at -= 1;
		if parts[at].end_ms + period_ms > now_ms {
			let with = left.saturating_add(of(kind, parts[at]));
			if with >= most {
				let room = parts[at].end_ms + period_ms;
				#[cfg(verus_only)]
				proof! {
					room_after(parts@, kind, most as int, now_ms as int, period_ms as int, at as int);
				}
				return Some(room);
			}
			left = with;
		}
	}
	None
}

/// When the oldest of what counts now stops counting.
#[cfg_attr(verus_only, verus_spec(next =>
	requires in_range(parts@, now_ms, period_ms), in_order(parts@),
	ensures
		next is None <==> counted(parts@, kind, now_ms as int, period_ms as int, 0) == 0,
		next matches Some(at) ==> {
			&&& at > now_ms
			&&& counted(parts@, kind, at as int, period_ms as int, 0)
				< counted(parts@, kind, now_ms as int, period_ms as int, 0)
			&&& forall|sooner: int| now_ms <= sooner < at
				==> #[trigger] counted(parts@, kind, sooner, period_ms as int, 0)
					== counted(parts@, kind, now_ms as int, period_ms as int, 0)
		},
))]
pub fn next_room_at(parts: &[Part], kind: Kind, now_ms: i64, period_ms: i64) -> Option<i64> {
	let mut at = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			at <= parts.len(),
			in_range(parts@, now_ms, period_ms),
			in_order(parts@),
			forall|i: int| 0 <= i < at ==> !counts(#[trigger] parts@[i], now_ms as int, period_ms as int)
				|| amount(kind, parts@[i]) == 0,
		decreases parts.len() - at,
	))]
	while at < parts.len() {
		if parts[at].end_ms + period_ms > now_ms && of(kind, parts[at]) > 0 {
			#[cfg(verus_only)]
			proof! {
				next_after(parts@, kind, now_ms as int, period_ms as int, at as int);
			}
			return Some(parts[at].end_ms + period_ms);
		}
		at += 1;
	}
	#[cfg(verus_only)]
	proof! {
		nothing_counts(parts@, kind, now_ms as int, period_ms as int, 0, parts@.len() as int);
	}
	None
}

/// A period is counted in so many parts. One counts until all of it is over, so that no period ever has more than
/// the limit. Room can come back late by one part.
#[cfg_attr(verus_only, verus_verify)]
pub const PARTS: i64 = 60;
#[cfg_attr(verus_only, verus_verify)]
pub const SHORTEST_PART_MS: i64 = 1000;

/// The parts after this was used at `now_ms`. Parts that are over for good are gone.
///
/// The clocks of replicas differ a little, so the last part can begin in the future. It counts all the same.
#[cfg_attr(verus_only, verus_spec(new =>
	requires
		in_range(parts@, now_ms, period_ms),
		in_order(parts@),
		-0x0800_0000_0000_0000 <= now_ms <= 0x0800_0000_0000_0000,
	ensures
		in_range(new@, now_ms, period_ms),
		in_order(new@),
		added(parts@, new@, Use { at: now_ms as int, runs, spend }, period_ms as int),
))]
pub fn add(parts: &[Part], runs: u64, spend: u64, now_ms: i64, period_ms: i64) -> Vec<Part> {
	let mut from = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			from <= parts.len(),
			in_range(parts@, now_ms, period_ms),
			forall|i: int| 0 <= i < from ==> !counts(#[trigger] parts@[i], now_ms as int, period_ms as int),
		decreases parts.len() - from,
	))]
	while from < parts.len() && parts[from].end_ms + period_ms <= now_ms {
		from += 1;
	}
	let open = from < parts.len() && parts[parts.len() - 1].end_ms > now_ms;
	let before = if open { parts.len() - 1 } else { parts.len() };
	let last = if open {
		parts[parts.len() - 1]
	} else {
		let length = if period_ms / PARTS > SHORTEST_PART_MS { period_ms / PARTS } else { SHORTEST_PART_MS };
		Part { end_ms: now_ms + length, runs: 0, spend: 0 }
	};
	let mut new = Vec::new();
	let mut at = from;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			from <= at <= before <= parts.len(),
			new@ == parts@.subrange(from as int, at as int),
		decreases before - at,
	))]
	while at < before {
		new.push(parts[at]);
		at += 1;
	}
	let last =
		Part { end_ms: last.end_ms, runs: last.runs.saturating_add(runs), spend: last.spend.saturating_add(spend) };
	new.push(last);
	#[cfg(verus_only)]
	proof! {
		let what = Use { at: now_ms as int, runs, spend };
		assert forall|kind: Kind, moment: int| moment >= now_ms implies
			#[trigger] covers(parts@, new@, what, kind, moment, period_ms as int) by {
			add_covers(parts@, new@, from as int, before as int, last, what, kind, moment, period_ms as int);
		}
	}
	new
}

#[cfg(verus_only)]
verus! {

/// Something that really was used, by the clock of the replica that counted it.
pub struct Use {
	pub at: int,
	pub runs: u64,
	pub spend: u64,
}

pub open spec fn size(kind: Kind, what: Use) -> int {
	match kind {
		Kind::Runs => what.runs as int,
		Kind::Spend => what.spend as int,
	}
}

/// What was really used in the period that ends at this moment.
pub open spec fn really(uses: Seq<Use>, kind: Kind, moment: int, period: int) -> int
	decreases uses.len(),
{
	if uses.len() == 0 {
		0
	} else {
		really(uses.drop_last(), kind, moment, period)
			+ if uses.last().at + period > moment { size(kind, uses.last()) } else { 0 }
	}
}

/// At this moment the new parts count all that the old ones did, and the new use for as long as it is in the
/// period. Then it counts for one more part at most, together with the others of that part.
pub open spec fn covers(old: Seq<Part>, new: Seq<Part>, what: Use, kind: Kind, moment: int, period: int) -> bool {
	let (was, is) = (counted(old, kind, moment, period, 0), counted(new, kind, moment, period, 0));
	&&& is <= was + size(kind, what)
	&&& what.at + period > moment ==> capped(is) == capped(was + size(kind, what))
	&&& capped(is) >= capped(was)
	&&& new.last().end_ms + period <= moment ==> is <= was
}

/// How long a part is.
pub open spec fn length(period: int) -> int {
	if period / PARTS as int > SHORTEST_PART_MS { period / PARTS as int } else { SHORTEST_PART_MS as int }
}

/// What `add` promises. An earlier moment can lack what is over by now.
pub open spec fn added(old: Seq<Part>, new: Seq<Part>, what: Use, period: int) -> bool {
	&&& forall|kind: Kind, moment: int| moment >= what.at ==> #[trigger] covers(old, new, what, kind, moment, period)
	&&& new.len() > 0
	&&& new.last().end_ms > what.at
	&&& new.last().end_ms == what.at + length(period) || old.len() > 0 && new.last().end_ms == old.last().end_ms
}

/// Any number of uses, from an empty meter.
pub open spec fn counted_all(states: Seq<Seq<Part>>, uses: Seq<Use>, period: int) -> bool {
	&&& states.len() == uses.len() + 1
	&&& states[0] == Seq::<Part>::empty()
	&&& forall|i: int| 0 <= i < uses.len() ==> #[trigger] added(states[i], states[i + 1], uses[i], period)
}

/// What counts is never less than what was really used in the period, after any number of uses.
///
/// The clocks of replicas differ a little. This holds for the period that ends at the latest time on any of them,
/// also for a caller whose clock is behind.
proof fn never_counts_too_little(
	states: Seq<Seq<Part>>,
	uses: Seq<Use>,
	period: int,
	kind: Kind,
	now: int,
	latest: int,
)
	requires
		counted_all(states, uses, period),
		now <= latest,
		forall|i: int| 0 <= i < uses.len() ==> (#[trigger] uses[i]).at <= latest,
	ensures
		capped(counted(states.last(), kind, now, period, 0)) >= capped(really(uses, kind, latest, period)),
	decreases uses.len(),
{
	later_is_less(states.last(), kind, now, latest, period, 0);
	if uses.len() > 0 {
		let last = uses.len() - 1;
		let (before, earlier) = (states.drop_last(), uses.drop_last());
		assert forall|i: int| 0 <= i < last implies #[trigger] added(before[i], before[i + 1], earlier[i], period) by {
			assert(added(states[i], states[i + 1], uses[i], period));
		}
		never_counts_too_little(before, earlier, period, kind, latest, latest);
		assert(added(states[last], states[last + 1], uses[last], period));
		assert(covers(states[last], states[last + 1], uses[last], kind, latest, period));
	}
}

/// What counts is never more than what was really used in the period and one part before it. So room comes back late
/// by one part at most, and by the difference if a clock is behind.
proof fn never_counts_too_much(
	states: Seq<Seq<Part>>,
	uses: Seq<Use>,
	period: int,
	kind: Kind,
	moment: int,
	latest: int,
	behind: int,
)
	requires
		counted_all(states, uses, period),
		behind >= 0,
		forall|i: int| 0 <= i < uses.len() ==> (#[trigger] uses[i]).at <= latest,
		forall|i: int, j: int| 0 <= i < j < uses.len() ==> (#[trigger] uses[i]).at <= (#[trigger] uses[j]).at + behind,
		moment >= latest,
	ensures
		counted(states.last(), kind, moment, period, 0)
			<= really(uses, kind, moment - length(period) - behind, period),
		states.last().len() > 0 ==> states.last().last().end_ms <= latest + length(period),
	decreases uses.len(),
{
	if uses.len() > 0 {
		let last = uses.len() - 1;
		let (before, earlier) = (states.drop_last(), uses.drop_last());
		assert forall|i: int| 0 <= i < last implies #[trigger] added(before[i], before[i + 1], earlier[i], period) by {
			assert(added(states[i], states[i + 1], uses[i], period));
		}
		never_counts_too_much(before, earlier, period, kind, moment, latest, behind);
		let near = if uses[last].at + behind < latest { uses[last].at + behind } else { latest };
		assert(uses[last].at <= near);
		never_counts_too_much(before, earlier, period, kind, moment, near, behind);
		assert(added(states[last], states[last + 1], uses[last], period));
		assert(covers(states[last], states[last + 1], uses[last], kind, moment, period));
	}
}

/// If a run starts only while less than the limit counts, no period has more runs than the limit.
proof fn no_period_has_too_many_runs(states: Seq<Seq<Part>>, uses: Seq<Use>, period: int, most: u64, latest: int)
	requires
		uses.len() > 0,
		counted_all(states, uses, period),
		uses.last().runs == 1,
		forall|i: int| 0 <= i < uses.len() ==> (#[trigger] uses[i]).at <= latest,
		capped(counted(states[uses.len() - 1], Kind::Runs, uses.last().at, period, 0)) < most,
	ensures
		really(uses, Kind::Runs, latest, period) <= most,
{
	let last = uses.len() - 1;
	let (before, earlier) = (states.drop_last(), uses.drop_last());
	assert forall|i: int| 0 <= i < last implies #[trigger] added(before[i], before[i + 1], earlier[i], period) by {
		assert(added(states[i], states[i + 1], uses[i], period));
	}
	never_counts_too_little(before, earlier, period, Kind::Runs, uses.last().at, latest);
}

/// Nothing is added by waiting.
proof fn later_is_less(parts: Seq<Part>, kind: Kind, now: int, later: int, period: int, from: int)
	requires now <= later, 0 <= from <= parts.len(),
	ensures counted(parts, kind, now, period, from) >= counted(parts, kind, later, period, from) >= 0,
	decreases parts.len() - from,
{
	if from < parts.len() {
		later_is_less(parts, kind, now, later, period, from + 1);
	}
}

/// The sum over a row of parts that one more is added to.
proof fn one_more(parts: Seq<Part>, part: Part, kind: Kind, moment: int, period: int, from: int)
	requires 0 <= from <= parts.len(),
	ensures
		counted(parts.push(part), kind, moment, period, from) == counted(parts, kind, moment, period, from)
			+ if counts(part, moment, period) { amount(kind, part) as int } else { 0 },
	decreases parts.len() - from,
{
	if from < parts.len() {
		one_more(parts, part, kind, moment, period, from + 1);
		assert(parts.push(part)[from] == parts[from]);
	} else {
		assert(counted(parts.push(part), kind, moment, period, from + 1) == 0);
	}
}

/// The sum over some parts of a row, without those in front of them.
proof fn without_the_first(parts: Seq<Part>, first: int, kind: Kind, moment: int, period: int, from: int)
	requires 0 <= first <= from <= parts.len(),
	ensures
		counted(parts.subrange(first, parts.len() as int), kind, moment, period, from - first)
			== counted(parts, kind, moment, period, from),
	decreases parts.len() - from,
{
	if from < parts.len() {
		without_the_first(parts, first, kind, moment, period, from + 1);
	}
}

proof fn add_covers(
	old: Seq<Part>,
	new: Seq<Part>,
	from: int,
	before: int,
	last: Part,
	what: Use,
	kind: Kind,
	moment: int,
	period: int,
)
	requires
		period > 0,
		moment >= what.at,
		0 <= from <= before <= old.len(),
		before == old.len() || before == old.len() - 1,
		forall|i: int| 0 <= i < from ==> !counts(#[trigger] old[i], what.at, period),
		new == old.subrange(from, before).push(last),
		last.end_ms > what.at,
		before < old.len() ==> last.end_ms == old.last().end_ms,
		({
			let was = if before < old.len() { amount(kind, old.last()) as int } else { 0 };
			amount(kind, last) == capped(was + size(kind, what))
		}),
	ensures
		covers(old, new, what, kind, moment, period),
{
	let kept = old.subrange(from, before);
	one_more(kept, last, kind, moment, period, 0);
	nothing_counts(old, kind, moment, period, 0, from);
	let front = old.subrange(0, before);
	assert(front.subrange(from, before) == kept);
	without_the_first(front, from, kind, moment, period, from);
	no_less(kept, kind, moment, period, 0, 0);
	if before < old.len() {
		assert(front.push(old.last()) == old);
		one_more(front, old.last(), kind, moment, period, from);
	} else {
		assert(front == old);
	}
}

pub open spec fn capped(sum: int) -> int {
	if sum > u64::MAX { u64::MAX as int } else { sum }
}

/// The callers' clocks and periods are far inside of this.
pub open spec fn in_range(parts: Seq<Part>, now: i64, period: i64) -> bool {
	&&& 0 < period <= 0x1000_0000_0000_0000
	&&& forall|i: int| 0 <= i < parts.len()
		==> -0x1000_0000_0000_0000 <= (#[trigger] parts[i]).end_ms <= 0x1000_0000_0000_0000
}

/// Each part ends later than the one before. `add` keeps it so.
pub open spec fn in_order(parts: Seq<Part>) -> bool {
	forall|i: int, j: int| 0 <= i < j < parts.len() ==> (#[trigger] parts[i]).end_ms < (#[trigger] parts[j]).end_ms
}

pub open spec fn counts(part: Part, now: int, period: int) -> bool {
	part.end_ms + period > now
}

/// The exact sum of what counts at this moment, from this part on.
pub open spec fn counted(parts: Seq<Part>, kind: Kind, now: int, period: int, from: int) -> int
	decreases parts.len() - from,
{
	if from < 0 || from >= parts.len() {
		0
	} else {
		(if counts(parts[from], now, period) { amount(kind, parts[from]) as int } else { 0 })
			+ counted(parts, kind, now, period, from + 1)
	}
}

proof fn nothing_counts(parts: Seq<Part>, kind: Kind, now: int, period: int, from: int, to: int)
	requires
		0 <= from <= to <= parts.len(),
		forall|i: int| from <= i < to ==> !counts(#[trigger] parts[i], now, period) || amount(kind, parts[i]) == 0,
	ensures
		counted(parts, kind, now, period, from) == counted(parts, kind, now, period, to),
	decreases to - from,
{
	if from < to {
		nothing_counts(parts, kind, now, period, from + 1, to);
	}
}

proof fn no_less(parts: Seq<Part>, kind: Kind, now: int, period: int, from: int, to: int)
	requires 0 <= from <= to <= parts.len(),
	ensures counted(parts, kind, now, period, from) >= counted(parts, kind, now, period, to) >= 0,
	decreases parts.len() - from,
{
	if from < to {
		no_less(parts, kind, now, period, from + 1, to);
	} else if from < parts.len() {
		no_less(parts, kind, now, period, from + 1, from + 1);
	}
}

/// What counts at two moments, if the same parts do.
proof fn the_same_counts(parts: Seq<Part>, kind: Kind, one: int, other: int, period: int, from: int)
	requires
		0 <= from <= parts.len(),
		forall|i: int| from <= i < parts.len()
			==> counts(#[trigger] parts[i], one, period) == counts(parts[i], other, period),
	ensures
		counted(parts, kind, one, period, from) == counted(parts, kind, other, period, from),
	decreases parts.len() - from,
{
	if from < parts.len() {
		the_same_counts(parts, kind, one, other, period, from + 1);
	}
}

proof fn room_after(parts: Seq<Part>, kind: Kind, most: int, now: int, period: int, at: int)
	requires
		in_order(parts),
		0 <= at < parts.len(),
		counts(parts[at], now, period),
		counted(parts, kind, now, period, at) >= most,
		counted(parts, kind, now, period, at + 1) < most,
	ensures
		counted(parts, kind, parts[at].end_ms + period, period, 0) < most,
		forall|sooner: int| now <= sooner < parts[at].end_ms + period
			==> #[trigger] counted(parts, kind, sooner, period, 0) >= most,
{
	let room = parts[at].end_ms + period;
	nothing_counts(parts, kind, room, period, 0, at + 1);
	the_same_counts(parts, kind, now, room, period, at + 1);
	assert forall|sooner: int| now <= sooner < room implies #[trigger] counted(parts, kind, sooner, period, 0)
		>= most by {
		no_less(parts, kind, sooner, period, 0, at);
		the_same_counts(parts, kind, now, sooner, period, at);
	}
}

proof fn next_after(parts: Seq<Part>, kind: Kind, now: int, period: int, at: int)
	requires
		in_order(parts),
		0 <= at < parts.len(),
		counts(parts[at], now, period),
		amount(kind, parts[at]) > 0,
		forall|i: int| 0 <= i < at ==> !counts(#[trigger] parts[i], now, period) || amount(kind, parts[i]) == 0,
	ensures
		counted(parts, kind, parts[at].end_ms + period, period, 0) < counted(parts, kind, now, period, 0),
		counted(parts, kind, now, period, 0) > 0,
		forall|sooner: int| now <= sooner < parts[at].end_ms + period
			==> #[trigger] counted(parts, kind, sooner, period, 0) == counted(parts, kind, now, period, 0),
{
	let room = parts[at].end_ms + period;
	nothing_counts(parts, kind, now, period, 0, at);
	nothing_counts(parts, kind, room, period, 0, at + 1);
	the_same_counts(parts, kind, now, room, period, at + 1);
	no_less(parts, kind, now, period, at + 1, at + 1);
	assert forall|sooner: int| now <= sooner < room implies #[trigger] counted(parts, kind, sooner, period, 0)
		== counted(parts, kind, now, period, 0) by {
		nothing_counts(parts, kind, sooner, period, 0, at);
		the_same_counts(parts, kind, now, sooner, period, at);
	}
}

} // verus!
