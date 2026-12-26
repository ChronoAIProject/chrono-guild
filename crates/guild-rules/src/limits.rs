//! When work stops at a limit on spend, and how far it can go with a person's yes.

#[cfg(verus_only)]
use vstd::prelude::*;

use crate::{
	meters::{Kind, Part, used},
	spend::goes_on,
};

/// The limit on a period, if it is used up now. `yes` is when a person last let the work go on past it, and what
/// `spent_since` was then. An older version stored only how often that was.
#[cfg_attr(verus_only, verus_spec(limit =>
	requires
		in_range(parts@, now_ms, period_ms),
		yes matches Some(yes) ==> -0x1000_0000_0000_0000 <= yes.0 <= 0x1000_0000_0000_0000,
	ensures
		limit is None <==> has_room(parts@, kind, most_after(most, yes, passes), yes, now_ms as int, period_ms as int),
		limit matches Some(limit) ==> {
			&&& limit == most_after(most, yes, passes)
			&&& counted(parts@, kind, now_ms as int, period_ms as int, 0) >= limit
		},
))]
pub fn used_up(
	parts: &[Part],
	kind: Kind,
	most: u64,
	yes: Option<(i64, u64)>,
	passes: u32,
	now_ms: i64,
	period_ms: i64,
) -> Option<u64> {
	let most = match yes {
		Some((at_ms, before)) => {
			if goes_on(parts, at_ms, before, most, now_ms, period_ms) {
				return None;
			}
			most
		}
		None => most.saturating_mul(1 + passes as u64),
	};
	if used(parts, kind, now_ms, period_ms) >= most { Some(most) } else { None }
}

#[cfg(verus_only)]
verus! {

use crate::meters::{Use, added, capped, counted, counted_all, covers, in_range, never_counts_too_little, really};
use crate::spend::{a_period_later, lets_on, never_negative, nothing_is_missing, since, spent, stops};

/// The limit that counts for work with a yes of an older version, which has no moment.
pub open spec fn most_after(most: u64, yes: Option<(i64, u64)>, passes: u32) -> u64 {
	if yes is Some { most } else { capped(most * (1 + passes)) as u64 }
}

/// Whether work goes on under a limit on a period. There is room in the period, or a yes lets it go on.
pub open spec fn has_room(
	parts: Seq<Part>,
	kind: Kind,
	most: u64,
	yes: Option<(i64, u64)>,
	now: int,
	period: int,
) -> bool {
	||| capped(counted(parts, kind, now, period, 0)) < most
	||| yes matches Some(yes) && lets_on(parts, yes.0 as int, yes.1 as int, most, now, period)
}

/// Someone let work go on, after so many uses were counted.
pub struct Asked {
	pub after: int,
	pub at: i64,
}

/// Whether work went on after this use. A yes from before it can be the reason, for this work or for other work under
/// the same limit.
pub open spec fn went_on(
	states: Seq<Seq<Part>>,
	uses: Seq<Use>,
	yeses: Seq<Asked>,
	most: u64,
	period: int,
	i: int,
) -> bool {
	||| has_room(states[i + 1], Kind::Spend, most, None, uses[i].at, period)
	||| exists|j: int| 0 <= j < yeses.len() && #[trigger] lets(states, uses, yeses[j], most, period, i)
}

pub open spec fn lets(states: Seq<Seq<Part>>, uses: Seq<Use>, yes: Asked, most: u64, period: int, i: int) -> bool {
	let before = capped(since(states[yes.after], yes.at as int)) as u64;
	yes.after <= i && has_room(states[i + 1], Kind::Spend, most, Some((yes.at, before)), uses[i].at, period)
}

/// What the first uses spent in the period that ends at this moment, if work went on after them.
pub open spec fn spent_and_went_on(
	states: Seq<Seq<Part>>,
	uses: Seq<Use>,
	yeses: Seq<Asked>,
	most: u64,
	period: int,
	moment: int,
	to: int,
) -> int
	decreases to,
{
	if to <= 0 {
		0
	} else {
		spent_and_went_on(states, uses, yeses, most, period, moment, to - 1)
			+ if uses[to - 1].at + period > moment && went_on(states, uses, yeses, most, period, to - 1) {
				uses[to - 1].spend as int
			} else {
				0
			}
	}
}

/// How many of these yeses there were before the use of this number.
pub open spec fn asked(yeses: Seq<Asked>, these: spec_fn(Asked) -> bool, to: int) -> int
	decreases yeses.len(),
{
	if yeses.len() == 0 {
		0
	} else {
		asked(yeses.drop_last(), these, to) + if yeses.last().after < to && these(yeses.last()) { 1int } else { 0 }
	}
}

/// Those in the period that ends at this moment.
pub open spec fn lately(period: int, moment: int) -> spec_fn(Asked) -> bool {
	|yes: Asked| yes.at + period > moment
}

/// One clock, so what is counted later has no earlier time.
pub open spec fn one_clock(uses: Seq<Use>, yeses: Seq<Asked>) -> bool {
	&&& forall|i: int, j: int| 0 <= i < j < uses.len() ==> (#[trigger] uses[i]).at <= (#[trigger] uses[j]).at
	&&& forall|j: int| 0 <= j < yeses.len() ==> 0 <= (#[trigger] yeses[j]).after <= uses.len()
	&&& forall|i: int, j: int| 0 <= i < uses.len() && 0 <= j < yeses.len() ==>
		if i < (#[trigger] yeses[j]).after { (#[trigger] uses[i]).at <= yeses[j].at } else { yeses[j].at <= uses[i].at }
}

/// As long as work goes on, all that it spends in one period is at most the limit, and the whole limit once more for
/// each time that someone said yes in that period. This is for a limit that stays the same, and by one clock.
///
/// A run reports what it spent, and only then hears that it has to stop. That last report of each run comes on top.
proof fn each_yes_costs_at_most_the_limit(
	states: Seq<Seq<Part>>,
	uses: Seq<Use>,
	yeses: Seq<Asked>,
	most: u64,
	period: int,
	moment: int,
	to: int,
)
	requires
		period > 0,
		counted_all(states, uses, period),
		one_clock(uses, yeses),
		spent(uses) <= u64::MAX,
		0 <= to <= uses.len(),
		forall|i: int| 0 <= i < to ==> (#[trigger] uses[i]).at <= moment,
	ensures
		spent_and_went_on(states, uses, yeses, most, period, moment, to)
			<= most * (1 + asked(yeses, lately(period, moment), to)),
	decreases to,
{
	more_were_asked(yeses, lately(period, moment), 0, to);
	if to > 0 {
		let last = to - 1;
		each_yes_costs_at_most_the_limit(states, uses, yeses, most, period, moment, last);
		more_were_asked(yeses, lately(period, moment), last, to);
		let (n, m) = (asked(yeses, lately(period, moment), last), asked(yeses, lately(period, moment), to));
		once_more(most, n, m);
		once_more(most, 0, m);
		if uses[last].at + period > moment && went_on(states, uses, yeses, most, period, last) {
			if has_room(states[to], Kind::Spend, most, None, uses[last].at, period) {
				in_the_period(states, uses, yeses, most, period, moment, to);
				the_first(states, uses, period, to);
				let (some, those) = (states.subrange(0, to + 1), uses.subrange(0, to));
				never_counts_too_little(some, those, period, Kind::Spend, uses[last].at, moment);
			} else {
				let j = choose|j: int| 0 <= j < yeses.len() && #[trigger] lets(states, uses, yeses[j], most, period, last);
				let yes = yeses[j];
				after_a_yes(states, uses, yes, most, period, to);
				up_to_a_yes(states, uses, yeses, most, period, moment, yes.after, to);
				if yes.at + period > moment {
					each_yes_costs_at_most_the_limit(states, uses, yeses, most, period, moment, yes.after);
					more_were_asked(yeses, lately(period, moment), 0, yes.after);
					one_more_was_asked(yeses, lately(period, moment), yes.after, to, j);
					let k = asked(yeses, lately(period, moment), yes.after);
					once_more(most, k, m);
				} else {
					nothing_so_old(states, uses, yeses, most, period, moment, yes.after);
				}
			}
		}
	}
}

/// What was spent after a yes that still lets work go on.
proof fn after_a_yes(states: Seq<Seq<Part>>, uses: Seq<Use>, yes: Asked, most: u64, period: int, to: int)
	requires
		period > 0,
		counted_all(states, uses, period),
		spent(uses) <= u64::MAX,
		0 <= yes.after < to <= uses.len(),
		forall|i: int| 0 <= i < yes.after ==> (#[trigger] uses[i]).at <= yes.at,
		forall|i: int| yes.after <= i < to ==> yes.at <= (#[trigger] uses[i]).at <= uses[to - 1].at,
		lets(states, uses, yes, most, period, to - 1),
		!has_room(states[to], Kind::Spend, most, None, uses[to - 1].at, period),
	ensures
		spent(uses.subrange(yes.after, to)) < most,
{
	let (from, at) = (yes.after, yes.at as int);
	let (some, those) = (states.subrange(from, to + 1), uses.subrange(from, to));
	assert forall|i: int| 0 <= i < those.len() implies #[trigger] added(some[i], some[i + 1], those[i], period) by {
		assert(added(states[from + i], states[from + i + 1], uses[from + i], period));
	}
	assert forall|i: int| 0 <= i < those.len() implies at <= (#[trigger] those[i]).at <= at + period by {
		assert(those[i] == uses[from + i]);
	}
	counts_no_more_than_spent(states, uses, at, period, from);
	a_period_later(states[from], at, period, 0);
	in_two(uses, from, to);
	in_two(uses, to, uses.len() as int);
	never_negative(uses.subrange(to, uses.len() as int));
	never_negative(those);
	assert(uses.subrange(0, uses.len() as int) == uses);
	nothing_is_missing(some, those, at, period);
}

proof fn counts_no_more_than_spent(states: Seq<Seq<Part>>, uses: Seq<Use>, at: int, period: int, to: int)
	requires
		period > 0,
		counted_all(states, uses, period),
		0 <= to <= uses.len(),
		forall|i: int| 0 <= i < to ==> (#[trigger] uses[i]).at <= at,
	ensures
		since(states[to], at) <= spent(uses.subrange(0, to)),
	decreases to,
{
	a_period_later(states[to], at, period, 0);
	if to > 0 {
		let last = to - 1;
		counts_no_more_than_spent(states, uses, at, period, last);
		a_period_later(states[last], at, period, 0);
		assert(added(states[last], states[last + 1], uses[last], period));
		assert(covers(states[last], states[last + 1], uses[last], Kind::Spend, at + period, period));
		assert(uses.subrange(0, to).drop_last() == uses.subrange(0, last));
	}
}

/// The spend of the first uses and of those that follow them.
proof fn in_two(uses: Seq<Use>, from: int, to: int)
	requires 0 <= from <= to <= uses.len(),
	ensures spent(uses.subrange(0, to)) == spent(uses.subrange(0, from)) + spent(uses.subrange(from, to)),
	decreases to - from,
{
	if from < to {
		in_two(uses, from, to - 1);
		assert(uses.subrange(0, to).drop_last() == uses.subrange(0, to - 1));
		assert(uses.subrange(from, to).drop_last() == uses.subrange(from, to - 1));
	}
}

proof fn up_to_a_yes(
	states: Seq<Seq<Part>>,
	uses: Seq<Use>,
	yeses: Seq<Asked>,
	most: u64,
	period: int,
	moment: int,
	from: int,
	to: int,
)
	requires 0 <= from <= to <= uses.len(),
	ensures
		spent_and_went_on(states, uses, yeses, most, period, moment, to)
			<= spent_and_went_on(states, uses, yeses, most, period, moment, from) + spent(uses.subrange(from, to)),
	decreases to - from,
{
	if from < to {
		up_to_a_yes(states, uses, yeses, most, period, moment, from, to - 1);
		assert(uses.subrange(from, to).drop_last() == uses.subrange(from, to - 1));
	}
}

proof fn in_the_period(
	states: Seq<Seq<Part>>,
	uses: Seq<Use>,
	yeses: Seq<Asked>,
	most: u64,
	period: int,
	moment: int,
	to: int,
)
	requires 0 <= to <= uses.len(), spent(uses) <= u64::MAX,
	ensures
		spent_and_went_on(states, uses, yeses, most, period, moment, to)
			<= really(uses.subrange(0, to), Kind::Spend, moment, period) <= u64::MAX,
	decreases to,
{
	at_most_all(uses.subrange(0, to), period, moment);
	in_two(uses, to, uses.len() as int);
	never_negative(uses.subrange(to, uses.len() as int));
	assert(uses.subrange(0, uses.len() as int) == uses);
	if to > 0 {
		in_the_period(states, uses, yeses, most, period, moment, to - 1);
		assert(uses.subrange(0, to).drop_last() == uses.subrange(0, to - 1));
	}
}

proof fn at_most_all(uses: Seq<Use>, period: int, moment: int)
	ensures really(uses, Kind::Spend, moment, period) <= spent(uses),
	decreases uses.len(),
{
	if uses.len() > 0 {
		at_most_all(uses.drop_last(), period, moment);
	}
}

proof fn the_first(states: Seq<Seq<Part>>, uses: Seq<Use>, period: int, to: int)
	requires counted_all(states, uses, period), 0 <= to <= uses.len(),
	ensures counted_all(states.subrange(0, to + 1), uses.subrange(0, to), period),
{
	let (some, those) = (states.subrange(0, to + 1), uses.subrange(0, to));
	assert forall|i: int| 0 <= i < to implies #[trigger] added(some[i], some[i + 1], those[i], period) by {
		assert(added(states[i], states[i + 1], uses[i], period));
	}
}

proof fn nothing_so_old(
	states: Seq<Seq<Part>>,
	uses: Seq<Use>,
	yeses: Seq<Asked>,
	most: u64,
	period: int,
	moment: int,
	to: int,
)
	requires
		0 <= to <= uses.len(),
		forall|i: int| 0 <= i < to ==> (#[trigger] uses[i]).at + period <= moment,
	ensures
		spent_and_went_on(states, uses, yeses, most, period, moment, to) == 0,
	decreases to,
{
	if to > 0 {
		nothing_so_old(states, uses, yeses, most, period, moment, to - 1);
	}
}

proof fn more_were_asked(yeses: Seq<Asked>, these: spec_fn(Asked) -> bool, to: int, later: int)
	requires to <= later,
	ensures 0 <= asked(yeses, these, to) <= asked(yeses, these, later),
	decreases yeses.len(),
{
	if yeses.len() > 0 {
		more_were_asked(yeses.drop_last(), these, to, later);
	}
}

proof fn one_more_was_asked(yeses: Seq<Asked>, these: spec_fn(Asked) -> bool, to: int, later: int, j: int)
	requires 0 <= j < yeses.len(), to <= yeses[j].after < later, these(yeses[j]),
	ensures asked(yeses, these, to) + 1 <= asked(yeses, these, later),
	decreases yeses.len(),
{
	more_were_asked(yeses.drop_last(), these, to, later);
	if j < yeses.len() - 1 {
		one_more_was_asked(yeses.drop_last(), these, to, later, j);
	}
}

/// What one more yes is worth.
proof fn once_more(most: u64, fewer: int, all: int)
	requires 0 <= fewer <= all,
	ensures
		most * (1 + fewer) <= most * (1 + all),
		fewer < all ==> most * (1 + fewer) + most <= most * (1 + all),
{
	assert(most * (1 + fewer) <= most * (1 + all)) by (nonlinear_arith) requires fewer <= all, most >= 0;
	if fewer < all {
		assert(most * (1 + fewer) + most <= most * (1 + all)) by (nonlinear_arith) requires fewer + 1 <= all, most >= 0;
	}
}

/// What a root and all below it had spent after so many reports.
pub open spec fn total(spends: Seq<u64>, to: int) -> int
	decreases to,
{
	if to <= 0 { 0 } else { total(spends, to - 1) + spends[to - 1] }
}

/// Whether the root went on after this report.
pub open spec fn root_went_on(spends: Seq<u64>, yeses: Seq<Asked>, most: u64, i: int) -> bool {
	||| !stops(total(spends, i + 1), 0, most as int)
	||| exists|j: int| 0 <= j < yeses.len() && 0 <= (#[trigger] yeses[j]).after <= i
		&& !stops(total(spends, i + 1), total(spends, yeses[j].after), most as int)
}

/// What the first reports added, if the root went on after them.
pub open spec fn root_spent_and_went_on(spends: Seq<u64>, yeses: Seq<Asked>, most: u64, to: int) -> int
	decreases to,
{
	if to <= 0 {
		0
	} else {
		root_spent_and_went_on(spends, yeses, most, to - 1)
			+ if root_went_on(spends, yeses, most, to - 1) { spends[to - 1] as int } else { 0 }
	}
}

pub open spec fn every() -> spec_fn(Asked) -> bool {
	|yes: Asked| true
}

/// The same for a root and all below it, for as long as they live. Here each yes counts, whenever it was.
proof fn each_yes_costs_a_root_at_most_the_limit(spends: Seq<u64>, yeses: Seq<Asked>, most: u64, to: int)
	requires 0 <= to <= spends.len(),
	ensures root_spent_and_went_on(spends, yeses, most, to) <= most * (1 + asked(yeses, every(), to)),
	decreases to,
{
	more_were_asked(yeses, every(), 0, to);
	if to > 0 {
		let last = to - 1;
		each_yes_costs_a_root_at_most_the_limit(spends, yeses, most, last);
		more_were_asked(yeses, every(), last, to);
		let (n, m) = (asked(yeses, every(), last), asked(yeses, every(), to));
		once_more(most, n, m);
		if !stops(total(spends, to), 0, most as int) {
			once_more(most, 0, m);
			from_one_to_the_other(spends, yeses, most, 0, to);
		} else if root_went_on(spends, yeses, most, last) {
			let j = choose|j: int| 0 <= j < yeses.len() && 0 <= (#[trigger] yeses[j]).after <= last
				&& !stops(total(spends, to), total(spends, yeses[j].after), most as int);
			let from = yeses[j].after;
			each_yes_costs_a_root_at_most_the_limit(spends, yeses, most, from);
			from_one_to_the_other(spends, yeses, most, from, to);
			more_were_asked(yeses, every(), 0, from);
			one_more_was_asked(yeses, every(), from, to, j);
			let k = asked(yeses, every(), from);
			once_more(most, k, m);
		}
	}
}

proof fn from_one_to_the_other(spends: Seq<u64>, yeses: Seq<Asked>, most: u64, from: int, to: int)
	requires 0 <= from <= to <= spends.len(),
	ensures
		root_spent_and_went_on(spends, yeses, most, to) - root_spent_and_went_on(spends, yeses, most, from)
			<= total(spends, to) - total(spends, from),
	decreases to - from,
{
	if from < to {
		from_one_to_the_other(spends, yeses, most, from, to - 1);
	}
}

} // verus!
