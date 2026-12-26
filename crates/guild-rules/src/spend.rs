//! How reports of spend add up, and what a person's yes to go on past a limit is worth.

#[cfg(verus_only)]
use vstd::prelude::*;

use crate::meters::{Kind, Part, of};

/// A running total after one more report, and how much more it is than before. The same report can come again, and
/// an older one late.
#[cfg_attr(verus_only, verus_spec(new =>
	ensures raised(old, reported, new.0, new.1),
))]
pub fn raise(old: u64, reported: u64) -> (u64, u64) {
	if reported > old { (reported, reported - old) } else { (old, 0) }
}

/// Whether a root and all work below it used up what they may spend together. `yes` is what they had spent when a
/// person last let them go on. An older version stored only how often that was.
#[cfg_attr(verus_only, verus_spec(is_spent =>
	ensures
		yes matches Some(before) ==> (before <= spent < u64::MAX ==> is_spent == stops(spent as int, before as int, most as int)),
		yes is None ==> (spent < u64::MAX ==> is_spent == stops(spent as int, 0, most * (1 + passes))),
))]
pub fn root_is_spent(spent: u64, most: u64, yes: Option<u64>, passes: u32) -> bool {
	let most = match yes {
		Some(before) => before.saturating_add(most),
		None => most.saturating_mul(1 + passes as u64),
	};
	spent >= most
}

/// What the part that was open at this moment has by now, together with all later ones.
#[cfg_attr(verus_only, verus_spec(sum =>
	ensures sum == capped(since(parts@, at_ms as int)),
))]
pub fn spent_since(parts: &[Part], at_ms: i64) -> u64 {
	let mut sum = 0u64;
	let mut at = parts.len();
	#[cfg_attr(verus_only, verus_spec(
		invariant
			at <= parts.len(),
			sum == capped(counted(parts@, Kind::Spend, at_ms as int, 0, at as int)),
		decreases at,
	))]
	while at > 0 {
		at -= 1;
		if parts[at].end_ms > at_ms {
			sum = sum.saturating_add(of(Kind::Spend, parts[at]));
		}
	}
	sum
}

/// Whether work goes on past a limit on a period, because a person let it. `before` is what `spent_since` was at
/// that moment, which is `at_ms`.
#[cfg_attr(verus_only, verus_spec(goes_on =>
	requires
		in_range(parts@, now_ms, period_ms),
		-0x1000_0000_0000_0000 <= at_ms <= 0x1000_0000_0000_0000,
	ensures
		goes_on == lets_on(parts@, at_ms as int, before as int, most, now_ms as int, period_ms as int),
))]
pub fn goes_on(parts: &[Part], at_ms: i64, before: u64, most: u64, now_ms: i64, period_ms: i64) -> bool {
	now_ms < at_ms + period_ms && spent_since(parts, at_ms).saturating_sub(before) < most
}

#[cfg(verus_only)]
verus! {

use crate::meters::{Use, added, capped, counted, covers, in_range};

/// What `raise` promises. The total is the highest one so far.
pub open spec fn raised(old: u64, reported: u64, total: u64, more: u64) -> bool {
	&&& total == if reported > old { reported } else { old }
	&&& total == old + more
}

pub open spec fn highest(reports: Seq<u64>) -> int
	decreases reports.len(),
{
	if reports.len() == 0 {
		0
	} else if reports.last() > highest(reports.drop_last()) {
		reports.last() as int
	} else {
		highest(reports.drop_last())
	}
}

pub open spec fn sum(all: Seq<u64>) -> int
	decreases all.len(),
{
	if all.len() == 0 { 0 } else { sum(all.drop_last()) + all.last() }
}

/// Reports of one run can come in any order and any number of times. What was counted for them adds up to the highest
/// one, so nothing counts twice and nothing is missing.
proof fn a_report_counts_once(reports: Seq<u64>, totals: Seq<u64>, more: Seq<u64>)
	requires
		totals.len() == reports.len() + 1,
		more.len() == reports.len(),
		totals[0] == 0,
		forall|i: int| 0 <= i < reports.len() ==> #[trigger] raised(totals[i], reports[i], totals[i + 1], more[i]),
	ensures
		totals.last() == highest(reports),
		sum(more) == highest(reports),
	decreases reports.len(),
{
	if reports.len() > 0 {
		let last = reports.len() - 1;
		let (before, earlier, less) = (totals.drop_last(), reports.drop_last(), more.drop_last());
		assert forall|i: int| 0 <= i < last implies #[trigger] raised(before[i], earlier[i], before[i + 1], less[i]) by {
			assert(raised(totals[i], reports[i], totals[i + 1], more[i]));
		}
		a_report_counts_once(earlier, before, less);
		assert(raised(totals[last], reports[last], totals[last + 1], more[last]));
	}
}

/// What is in the parts that end after this moment.
pub open spec fn since(parts: Seq<Part>, at: int) -> int {
	counted(parts, Kind::Spend, at, 0, 0)
}

/// Whether a yes still lets work go on. It lasts one period, and `most` can be spent in it. A limit of nothing lets
/// nothing through.
pub open spec fn lets_on(parts: Seq<Part>, at: int, before: int, most: u64, now: int, period: int) -> bool {
	now < at + period && most > 0 && capped(since(parts, at)) < before + most
}

/// Whether a root may spend no more. `before` is what it had spent at the last yes, or nothing.
pub open spec fn stops(spent: int, before: int, most: int) -> bool {
	spent - before >= most
}

/// All that was spent.
pub open spec fn spent(uses: Seq<Use>) -> int
	decreases uses.len(),
{
	if uses.len() == 0 { 0 } else { spent(uses.drop_last()) + uses.last().spend }
}

/// Whatever was used before a yes, the whole limit can be spent after it, and no more. Then the work stops again.
///
/// This is for spend that a replica counts after the yes by its own clock. If its clock is behind, a little of what it
/// counts right after the yes can be missing.
proof fn a_yes_is_worth_the_whole_limit(
	states: Seq<Seq<Part>>,
	uses: Seq<Use>,
	at: int,
	most: u64,
	now: int,
	period: int,
)
	requires
		states.len() == uses.len() + 1,
		forall|i: int| 0 <= i < uses.len() ==> #[trigger] added(states[i], states[i + 1], uses[i], period),
		forall|i: int| 0 <= i < uses.len() ==> at <= (#[trigger] uses[i]).at <= at + period,
		since(states[0], at) + spent(uses) <= u64::MAX,
	ensures
		lets_on(states.last(), at, capped(since(states[0], at)), most, now, period)
			== (now < at + period && spent(uses) < most),
{
	nothing_is_missing(states, uses, at, period);
	never_negative(uses);
}

pub proof fn nothing_is_missing(states: Seq<Seq<Part>>, uses: Seq<Use>, at: int, period: int)
	requires
		states.len() == uses.len() + 1,
		forall|i: int| 0 <= i < uses.len() ==> #[trigger] added(states[i], states[i + 1], uses[i], period),
		forall|i: int| 0 <= i < uses.len() ==> at <= (#[trigger] uses[i]).at <= at + period,
		since(states[0], at) + spent(uses) <= u64::MAX,
	ensures
		since(states.last(), at) == since(states[0], at) + spent(uses),
	decreases uses.len(),
{
	if uses.len() > 0 {
		let last = uses.len() - 1;
		let (before, earlier) = (states.drop_last(), uses.drop_last());
		assert forall|i: int| 0 <= i < last implies #[trigger] added(before[i], before[i + 1], earlier[i], period) by {
			assert(added(states[i], states[i + 1], uses[i], period));
		}
		assert forall|i: int| 0 <= i < last implies at <= (#[trigger] earlier[i]).at <= at + period by {
			assert(earlier[i] == uses[i]);
		}
		nothing_is_missing(before, earlier, at, period);
		assert(added(states[last], states[last + 1], uses[last], period));
		assert(covers(states[last], states[last + 1], uses[last], Kind::Spend, at + period, period));
		a_period_later(states[last], at, period, 0);
		a_period_later(states[last + 1], at, period, 0);
	}
}

pub proof fn never_negative(uses: Seq<Use>)
	ensures spent(uses) >= 0,
	decreases uses.len(),
{
	if uses.len() > 0 {
		never_negative(uses.drop_last());
	}
}

/// What ends after a moment is what still counts one period later.
pub proof fn a_period_later(parts: Seq<Part>, at: int, period: int, from: int)
	requires 0 <= from <= parts.len(),
	ensures counted(parts, Kind::Spend, at + period, period, from) == counted(parts, Kind::Spend, at, 0, from) >= 0,
	decreases parts.len() - from,
{
	if from < parts.len() {
		a_period_later(parts, at, period, from + 1);
	}
}

} // verus!
