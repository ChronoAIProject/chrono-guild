#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrderNo(pub u32);

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Who(pub u32);

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub enum Val {
	Number(i64),
	Flag(bool),
	Choice(u32),
	Hidden,
	Absent,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub enum What {
	Worked { values: Vec<Val> },
	Checked { of: OrderNo, passed: bool },
	Reviewed { of: OrderNo, approved: bool, by: Who },
	Decided { choice: u32, by: Who },
	Failed,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub struct Event {
	pub order: OrderNo,
	pub issued: u32,
	pub what: What,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Batch {
	pub of: OrderNo,
	pub test: Option<OrderNo>,
	pub first: OrderNo,
	pub second: Option<OrderNo>,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
	Pending,
	No,
	Pass,
	Yes(Who),
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gate {
	pub b: Batch,
	pub t: Mark,
	pub a: Mark,
	pub z: Mark,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rounds {
	pub used: u32,
	pub limit: u32,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step(pub u32);

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Role(pub u32);

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub struct Needs {
	pub values: Vec<Val>,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
	Done,
	Stopped,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub enum Order {
	Work { step: Step, role: Role, after: Vec<OrderNo> },
	Check { step: Step, of: OrderNo },
	Review { step: Step, role: Role, of: OrderNo },
	Decide { step: Step, role: Role, of: OrderNo },
	End { outcome: Outcome, of: Option<OrderNo> },
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub struct Turn<S> {
	pub state: S,
	pub orders: Vec<Order>,
}

#[cfg_attr(verus_only, verus_spec(g =>
	ensures g == blank(b)
))]
pub fn begin(b: Batch) -> Gate {
	Gate { b, t: Mark::Pending, a: Mark::Pending, z: Mark::Pending }
}

#[cfg_attr(verus_only, verus_spec(m =>
	ensures m == slot(old, id, test, of, *e)
))]
pub(crate) fn mark(old: Mark, id: Option<OrderNo>, test: bool, of: OrderNo, e: &Event) -> Mark {
	if !matches!(old, Mark::Pending) || !matches!(id, Some(k) if k.0 == e.order.0) {
		return old;
	}
	match e.what {
		What::Failed => Mark::No,
		What::Checked { of: s, passed } if test && s.0 == of.0 => {
			if passed {
				Mark::Pass
			} else {
				Mark::No
			}
		}
		What::Reviewed { of: s, approved, by } if !test && s.0 == of.0 => {
			if approved {
				Mark::Yes(by)
			} else {
				Mark::No
			}
		}
		_ => old,
	}
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures out == put(g, *e)
))]
pub fn record(g: Gate, e: &Event) -> Gate {
	Gate {
		b: g.b,
		t: mark(g.t, g.b.test, true, g.b.of, e),
		a: mark(g.a, Some(g.b.first), false, g.b.of, e),
		z: mark(g.z, g.b.second, false, g.b.of, e),
	}
}

#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok == complete(g)
))]
pub fn settled(g: Gate) -> bool {
	(g.b.test.is_none() || !matches!(g.t, Mark::Pending))
		&& !matches!(g.a, Mark::Pending)
		&& (g.b.second.is_none() || !matches!(g.z, Mark::Pending))
}

#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok == ready(g), ok ==> complete(g)
))]
pub fn opens(g: Gate) -> bool {
	(g.b.test.is_none() || matches!(g.t, Mark::Pass))
		&& match (g.a, g.z, g.b.second) {
			(Mark::Yes(_), _, None) => true,
			(Mark::Yes(x), Mark::Yes(y), Some(_)) => x.0 != y.0,
			_ => false,
		}
}

#[cfg_attr(verus_only, verus_spec(r =>
	ensures r.used == 0, r.limit == limit
))]
pub fn rounds(limit: u32) -> Rounds {
	Rounds { used: 0, limit }
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures
		out == grant(r),
		out is Some <==> r.used < r.limit,
		out matches Some(s) ==>
			s.limit == r.limit &&
			s.used == r.used + 1 &&
			s.used <= r.limit,
))]
pub fn try_round(r: Rounds) -> Option<Rounds> {
	if r.used < r.limit { Some(Rounds { used: r.used + 1, ..r }) } else { None }
}

#[cfg(verus_only)]
verus! {

pub open spec fn blank(b: Batch) -> Gate {
	Gate {
		b,
		t: Mark::Pending,
		a: Mark::Pending,
		z: Mark::Pending,
	}
}

pub open spec fn slot(
	old: Mark,
	id: Option<OrderNo>,
	test: bool,
	of: OrderNo,
	e: Event,
) -> Mark {
	if !(old is Pending) || id != Some(e.order) {
		old
	} else {
		match e.what {
			What::Failed => Mark::No,
			What::Checked { of: s, passed }
				if test && s == of =>
				if passed { Mark::Pass } else { Mark::No },
			What::Reviewed { of: s, approved, by }
				if !test && s == of =>
				if approved { Mark::Yes(by) } else { Mark::No },
			_ => old,
		}
	}
}

pub open spec fn put(g: Gate, e: Event) -> Gate {
	Gate {
		b: g.b,
		t: slot(g.t, g.b.test, true, g.b.of, e),
		a: slot(g.a, Some(g.b.first), false, g.b.of, e),
		z: slot(g.z, g.b.second, false, g.b.of, e),
	}
}

pub open spec fn complete(g: Gate) -> bool {
	&&& (g.b.test is None || !(g.t is Pending))
	&&& !(g.a is Pending)
	&&& (g.b.second is None || !(g.z is Pending))
}

pub open spec fn ready(g: Gate) -> bool {
	&&& (g.b.test is None || g.t is Pass)
	&&& g.a is Yes
	&&& (g.b.second is None || (g.z is Yes && g.a != g.z))
}

pub open spec fn grant(r: Rounds) -> Option<Rounds> {
	if r.used < r.limit {
		Some(Rounds { used: (r.used + 1) as u32, ..r })
	} else {
		None
	}
}

pub open spec fn tally(xs: Seq<bool>) -> nat
	decreases xs.len(),
{
	if xs.len() == 0 {
		0
	} else {
		tally(xs.drop_last()) +
			if xs.last() { 1nat } else { 0nat }
	}
}

pub open spec fn spent(limit: u32, xs: Seq<bool>) -> Rounds
	decreases xs.len(),
{
	if xs.len() == 0 {
		Rounds { used: 0, limit }
	} else {
		let r = spent(limit, xs.drop_last());
		match grant(r) {
			Some(s) if xs.last() => s,
			_ => r,
		}
	}
}

pub proof fn rounds_law(limit: u32, xs: Seq<bool>)
	ensures
		spent(limit, xs).limit == limit,
		spent(limit, xs).used <= limit,
		spent(limit, xs).used ==
			if tally(xs) < limit {
				tally(xs)
			} else {
				limit as nat
			},
	decreases xs.len(),
{
	if xs.len() > 0 {
		rounds_law(limit, xs.drop_last());
	}
}

pub open spec fn seen(es: Seq<Event>) -> Set<(OrderNo, What)>
	decreases es.len(),
{
	if es.len() == 0 {
		Set::empty()
	} else {
		seen(es.drop_last()).insert(
			(es.last().order, es.last().what)
		)
	}
}

pub proof fn seen_iff(es: Seq<Event>, k: OrderNo, w: What)
	ensures
		seen(es).contains((k, w)) <==>
			(exists|i: int| 0 <= i < es.len()
				&& (#[trigger] es[i]).order == k
				&& es[i].what == w),
	decreases es.len(),
{
	if es.len() > 0 {
		let p = es.drop_last();
		seen_iff(p, k, w);
		let j = es.len() - 1;
		if es[j].order == k && es[j].what == w {
			assert(exists|i: int| 0 <= i < es.len()
				&& (#[trigger] es[i]).order == k
				&& es[i].what == w);
		}
		assert forall|i: int| 0 <= i < es.len()
			&& (#[trigger] es[i]).order == k
			&& es[i].what == w
			implies seen(es).contains((k, w)) by {
				if i < j { assert(p[i] == es[i]); }
			}
		if seen(p).contains((k, w)) {
			let i = choose|i: int| 0 <= i < p.len()
				&& (#[trigger] p[i]).order == k
				&& p[i].what == w;
			assert(p[i] == es[i]);
		}
	}
}

pub open spec fn fold_gate(b: Batch, es: Seq<Event>) -> Gate
	decreases es.len(),
{
	if es.len() == 0 {
		blank(b)
	} else {
		put(fold_gate(b, es.drop_last()), es.last())
	}
}

pub open spec fn backs(g: Gate, es: Seq<Event>) -> bool {
	let of = g.b.of;
	let a = seen(es);
	&&& g.t is Pass ==> g.b.test is Some
		&& a.contains((g.b.test->0,
			What::Checked { of, passed: true }))
	&&& g.a matches Mark::Yes(by) ==>
		a.contains((g.b.first,
			What::Reviewed { of, approved: true, by }))
	&&& g.z matches Mark::Yes(by) ==>
		g.b.second is Some
		&& a.contains((g.b.second->0,
			What::Reviewed { of, approved: true, by }))
}

pub open spec fn certified(b: Batch, es: Seq<Event>) -> bool {
	let of = b.of;
	let a = seen(es);
	&&& b.test is Some ==>
		a.contains((b.test->0,
			What::Checked { of, passed: true }))
	&&& exists|x: Who|
		#[trigger] a.contains((b.first,
			What::Reviewed { of, approved: true, by: x }))
		&& (b.second is None || exists|y: Who| x != y
			&& #[trigger] a.contains((b.second->0,
				What::Reviewed { of, approved: true, by: y })))
}

pub proof fn gate_law(b: Batch, es: Seq<Event>)
	ensures
		fold_gate(b, es).b == b,
		backs(fold_gate(b, es), es),
		ready(fold_gate(b, es)) ==>
			complete(fold_gate(b, es)) && certified(b, es),
	decreases es.len(),
{
	if es.len() > 0 {
		gate_law(b, es.drop_last());
	}
	let g = fold_gate(b, es);
	assert(backs(g, es));
	if ready(g) {
		if let Mark::Yes(x) = g.a {
			assert(seen(es).contains((b.first,
				What::Reviewed {
					of: b.of, approved: true, by: x
				})));
			if b.second is Some {
				if let Mark::Yes(y) = g.z {
					assert(seen(es).contains((b.second->0,
						What::Reviewed {
							of: b.of, approved: true, by: y
						})));
				}
			}
		}
	}
}

}
