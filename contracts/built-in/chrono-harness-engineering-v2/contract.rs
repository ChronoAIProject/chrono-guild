#[cfg(verus_only)]
use vstd::prelude::*;
use crate::kit::*;
use crate::outline::*;
use crate::trace::*;
use crate::reviewed::*;

// promise outline
// promise plan_accepted
// promise all_required
// promise repairs
// promise on_red
// promise confirmed
// promise frontier
// promise progress

#[cfg(verus_only)]
verus! {
pub open spec fn initial(n: Needs, t: Turn<State>) -> bool {
	first_plan(reviewed_ids(), t)
}

pub open spec fn reacts(n: Needs, s: State, e: Event, t: Turn<State>) -> bool {
	if e.issued > 200 || s.phase is Done || s.phase is Stopped { stopped_turn(t) }
	else { route(reviewed_ids(), n, s, e, t) }
}
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures one(out, phase, z, o)
))]
fn single(phase: Phase, z: Rounds, o: Order) -> Turn<State> {
	let mut orders = Vec::new();
	orders.push(o);
	Turn { state: State { phase, rounds: z }, orders }
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures initial(n, out)
))]
pub fn start(n: Needs) -> Turn<State> {
	single(Phase::Planning, rounds(2), Order::Work { step: Step(1), role: Role(1), after: Vec::new() })
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures stuck(ids(), delegated, out, z, q)
))]
fn ask(delegated: bool, z: Rounds, q: OrderNo) -> Turn<State> {
	if delegated { return stop(z); }
	single(Phase::Asking, z, Order::Decide { step: Step(16), role: Role(6), of: q })
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures stopped_turn(out), out.state.rounds == z
))]
fn stop(z: Rounds) -> Turn<State> {
	single(Phase::Stopped, z, Order::End { outcome: Outcome::Stopped, of: None })
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures repair_or_stop(ids(), delegated, out, z, q, after@)
))]
fn repair(delegated: bool, z: Rounds, q: OrderNo, after: Vec<OrderNo>) -> Turn<State> {
	match try_round(z) {
		Some(r) => single(Phase::Repairing, r, Order::Work { step: Step(9), role: Role(3), after }),
		None => ask(delegated, z, q),
	}
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures ballot(ids(), out, z, q)
))]
fn vote(z: Rounds, q: OrderNo) -> Turn<State> {
	single(Phase::Deciding(q), z, Order::Decide { step: Step(11), role: Role(6), of: q })
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures advance(ids(), out, z, q)
))]
fn merge(z: Rounds, q: OrderNo) -> Turn<State> {
	let mut after = Vec::new();
	after.push(q);
	single(Phase::Merging(q), z, Order::Work { step: Step(12), role: Role(7), after })
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures drain_group(ids(), delegated, out, z, g)
))]
fn drain_or_ask(delegated: bool, z: Rounds, g: Gate) -> Turn<State> {
	if settled(g) { ask(delegated, z, g.b.of) }
	else { Turn { state: State { phase: Phase::Draining(g), rounds: z }, orders: Vec::new() } }
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures plan_response(reviewed_ids(), show, delegated, out, z, q, e)
))]
fn consider(show: bool, delegated: bool, z: Rounds, q: OrderNo, e: Event) -> Turn<State> {
	let mut after = Vec::new();
	after.push(q);
	after.push(e.order);
	#[cfg(verus_only)]
	proof! { assert(after@ =~= seq![q, e.order]); }
	match e.what {
		What::Reviewed { approved: true, .. } if show =>
			single(Phase::PlanDecision(q), z, Order::Decide { step: Step(17), role: Role(6), of: q }),
		What::Reviewed { approved: true, .. } =>
			single(Phase::Building, rounds(3), Order::Work { step: Step(3), role: Role(3), after }),
		What::Reviewed { approved: false, .. } => match try_round(z) {
			Some(r) => single(Phase::Planning, r, Order::Work { step: Step(1), role: Role(1), after }),
			None => ask(delegated, z, q),
		},
		_ => ask(delegated, z, q),
	}
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures decision_answer(reviewed_ids(), delegated, out, z, q, e)
))]
fn decide_plan(delegated: bool, z: Rounds, q: OrderNo, e: Event) -> Turn<State> {
	if q.0 > 200 { return stop(z); }
	let mut after = Vec::new();
	after.push(q);
	after.push(OrderNo(q.0 + 1));
	after.push(e.order);
	#[cfg(verus_only)]
	proof! { assert(after@ =~= seq![q, at_offset(q, 1), e.order]); }
	match e.what {
		What::Decided { choice: 2, .. } =>
			single(Phase::Building, rounds(3), Order::Work { step: Step(3), role: Role(3), after }),
		What::Decided { choice: 3, .. } => match try_round(z) {
			Some(r) => single(Phase::Planning, r, Order::Work { step: Step(1), role: Role(1), after }),
			None => ask(delegated, z, q),
		},
		_ => stop(z),
	}
}

#[cfg_attr(verus_only, verus_spec(out =>
	requires e.issued <= 200,
	ensures check_group_response(reviewed_ids(), delegated, out, z, g, e, last)
))]
fn checked_group(delegated: bool, z: Rounds, g: Gate, e: Event, last: bool) -> Turn<State> {
	let x = record_checks(g, &e);
	let q = g.b.of;
	if let What::Failed = e.what { return drain_or_ask(delegated, z, x); }
	if !settled(x) {
		let phase = if last { Phase::Confirming(x) } else { Phase::Checking(x) };
		return Turn { state: State { phase, rounds: z }, orders: Vec::new() };
	}
	if !all_passed(x) { return repair(delegated, z, q, dependencies(g.b)); }
	if last { return single(Phase::Trying(q), z, Order::Review { step: Step(15), role: Role(8), of: q }); }
	let (pair, orders) = review_batch(q, e.issued, (Step(7), Role(4)), (Step(8), Role(5)));
	Turn { state: State { phase: Phase::Reviewing(pair), rounds: z }, orders }
}

#[cfg_attr(verus_only, verus_spec(out =>
	requires e.issued <= 200,
	ensures reviews_answer(ids(), n, delegated, Step(19), out, z, g, e)
))]
fn reviewed_group(n: Needs, delegated: bool, z: Rounds, g: Gate, e: Event) -> Turn<State> {
	let x = record(g, &e);
	let q = g.b.of;
	if let What::Failed = e.what { return drain_or_ask(delegated, z, x); }
	if !settled(x) {
		return Turn { state: State { phase: Phase::Reviewing(x), rounds: z }, orders: Vec::new() };
	}
	if !opens(x) { return repair(delegated, z, q, dependencies(g.b)); }
	if n.values.len() > 2 {
		if let Val::Flag(false) = n.values[2] {
			let (risks, orders) = check_batch(q, e.issued, None, Step(10), Step(19));
			return Turn { state: State { phase: Phase::RiskChecks(risks), rounds: z }, orders };
		}
	}
	vote(z, q)
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures risk_response(reviewed_ids(), delegated, out, z, g, e)
))]
fn risks(delegated: bool, z: Rounds, g: Gate, e: Event) -> Turn<State> {
	let x = record_checks(g, &e);
	let q = g.b.of;
	if !settled(x) {
		return Turn { state: State { phase: Phase::RiskChecks(x), rounds: z }, orders: Vec::new() };
	}
	if let Mark::Pass = x.z {
		if let Mark::Pass = x.a { return merge(z, q); }
		if delegated {
			return single(Phase::Judging(q), z, Order::Review { step: Step(18), role: Role(9), of: q });
		}
	}
	vote(z, q)
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures reacts(n, s, e, out)
))]
pub fn next(n: Needs, s: State, e: Event) -> Turn<State> {
	let z = s.rounds;
	let q = e.order;
	let delegated = n.values.len() > 3 && if let Val::Flag(true) = n.values[3] { true } else { false };
	let show = n.values.len() > 1 && if let Val::Flag(true) = n.values[1] { true } else { false };
	if e.issued > 200 { return stop(z); }
	match s.phase {
		Phase::Planning => if let What::Worked { .. } = e.what {
			single(Phase::Challenging(q), z, Order::Review { step: Step(2), role: Role(2), of: q })
		} else { ask(delegated, z, q) },
		Phase::Challenging(k) => consider(show, delegated, z, k, e),
		Phase::PlanDecision(k) => decide_plan(delegated, z, k, e),
		Phase::Building | Phase::Repairing => if let What::Worked { .. } = e.what {
			let (g, orders) = check_batch(q, e.issued, Some(Step(4)), Step(5), Step(6));
			Turn { state: State { phase: Phase::Checking(g), rounds: z }, orders }
		} else { ask(delegated, z, q) },
		Phase::Checking(g) => checked_group(delegated, z, g, e, false),
		Phase::Reviewing(g) => reviewed_group(n, delegated, z, g, e),
		Phase::RiskChecks(g) => risks(delegated, z, g, e),
		Phase::Judging(k) => match e.what {
			What::Reviewed { approved: true, of, .. } if of.0 == k.0 => merge(z, k),
			_ => stop(z),
		},
		Phase::Deciding(k) => match e.what {
			What::Decided { choice: 2, .. } => merge(z, k),
			_ => stop(z),
		},
		Phase::Merging(_) => if let What::Worked { .. } = e.what {
			let (g, orders) = check_batch(q, e.issued, None, Step(13), Step(14));
			Turn { state: State { phase: Phase::Confirming(g), rounds: z }, orders }
		} else { ask(delegated, z, q) },
		Phase::Confirming(g) => checked_group(delegated, z, g, e, true),
		Phase::Trying(k) => match e.what {
			What::Reviewed { approved: true, .. } =>
				single(Phase::Done, z, Order::End { outcome: Outcome::Done, of: Some(k) }),
			What::Reviewed { approved: false, .. } => {
				let mut after = Vec::new();
				after.push(k);
				after.push(q);
				#[cfg(verus_only)]
				proof! { assert(after@ =~= seq![k, q]); }
				repair(delegated, z, k, after)
			},
			_ => ask(delegated, z, k),
		},
		Phase::Draining(g) => drain_or_ask(delegated, z, drain(g, &e)),
		_ => stop(z),
	}
}

#[cfg(verus_only)]
verus! {
spec fn terminal(p: Phase) -> bool { p is Done || p is Stopped }

spec fn group(p: Phase) -> Option<Gate> {
	match p {
		Phase::Checking(g) | Phase::Reviewing(g) | Phase::RiskChecks(g) | Phase::Confirming(g) | Phase::Draining(g) => Some(g),
		_ => None,
	}
}

spec fn open_slot(g: Gate, q: int) -> bool {
	||| g.b.test is Some && (g.b.test->0).0 == q && g.t is Pending
	||| g.b.first.0 == q && g.a is Pending
	||| g.b.second is Some && (g.b.second->0).0 == q && g.z is Pending
}

spec fn outstanding(p: Phase, n: int, q: int) -> bool {
	if let Some(g) = group(p) { open_slot(g, q) } else { !terminal(p) && n == q }
}

spec fn frontier_at(r: Trace, i: int) -> bool {
	let o = sent(r.t, i + 1);
	forall|q: int| #[trigger] pending(o, r.e.take(i), q) <==> outstanding(r.t[i].state.phase, o.len() as int, q)
}

spec fn layout(r: Trace, i: int) -> bool {
	let t = r.t[i];
	let o = sent(r.t, i + 1);
	let n = o.len() as int;
	let p = t.state.phase;
	let d = reviewed_ids();
	let b = ids();
	let a = t.orders@;
	&&& n == i + if let Some(g) = group(p) { remaining(g) } else { 1int }
	&&& i < n <= i + 3
	&&& !terminal(p) ==> !(o.last() is End)
	&&& if let Some(g) = group(p) {
		let k = g.b.of.0;
		&&& 1 <= k < n && !complete(g)
		&&& g.b.second is Some && (g.b.second->0).0 == n && g.b.first.0 == n - 1
		&&& g.b.test is Some ==> (g.b.test->0).0 == n - 2
		&&& o[n - 1] is Check || o[n - 1] is Review
		&&& o[n - 2] is Check || o[n - 2] is Review
		&&& g.b.test is Some ==> o[n - 3] is Check
		&&& p is RiskChecks ==> !vote_required(b, r.n)
		&&& !(p is Draining) ==> issued_group(d, o, p, g.b)
	} else {
		&&& a.len() == 1 && o.last() == a[0]
		&&& match p {
			Phase::Planning => job(a[0], b.plan),
			Phase::Challenging(q) => q.0 + 1 == n && q.0 >= 1 && i > 0 && r.e[i - 1].order == q
				&& job(o[q.0 - 1], b.plan) && r.h.filled.contains(((r.h.actor)(q), b.plan.1))
				&& a[0] == Order::Review { step: d.challenge.0, role: d.challenge.1, of: q },
			Phase::PlanDecision(q) => q.0 + 2 == n && q.0 >= 1 && i >= 2 && r.e[i - 2].order == q
				&& r.e[i - 1].order.0 == q.0 + 1 && a[0] == question(d.plan_vote, q)
				&& job(o[q.0 - 1], b.plan) && flag(r.n, d.plan_input)
				&& o[q.0 as int] == Order::Review { step: d.challenge.0, role: d.challenge.1, of: q },
			Phase::Building => job(a[0], b.make),
			Phase::Repairing => job(a[0], b.fix),
			Phase::Judging(q) => a[0] == Order::Review { step: d.judge.0, role: d.judge.1, of: q }
				&& n == q.0 + 8 && !vote_required(b, r.n) && flag(r.n, d.delegate_input),
			Phase::Deciding(q) => a[0] == question(b.vote, q),
			Phase::Merging(q) => uses(b, a[0], q),
			Phase::Trying(q) => n == q.0 + 3 && a[0] == Order::Review { step: b.tester.0, role: b.tester.1, of: q },
			Phase::Asking => a[0] matches Order::Decide { step, role, .. } && (step, role) == b.ask,
			Phase::Done => a[0] matches Order::End { outcome: Outcome::Done, .. },
			Phase::Stopped => stopped_turn(t),
			_ => false,
		}
	}
}

spec fn budget(r: Trace, i: int) -> bool {
	let s = r.t[i].state;
	let z = s.rounds;
	let o = sent(r.t, i + 1);
	&&& 0 <= reviewed_rank(reviewed_ids(), s) <= 62 - i
	&&& o.len() <= 63
	&&& z.used <= z.limit
	&&& count(o, ids().plan) <= 3 && count(o, ids().make) <= 1 && count(o, ids().fix) <= 3
	&&& if s.phase is Planning || s.phase is Challenging || s.phase is PlanDecision {
		z.limit == 2 && count(o, ids().plan) == z.used + 1
			&& count(o, ids().fix) == 0 && count(o, ids().make) == 0
	} else if s.phase is Asking || s.phase is Stopped { true }
	else { z.limit == 3 && count(o, ids().fix) == z.used && count(o, ids().make) == 1 }
}

spec fn invariant_at(r: Trace, i: int) -> bool {
	layout(r, i) && frontier_at(r, i) && budget(r, i)
}

proof fn delivery(r: Trace, i: int)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1),
	ensures
		r.e.take(i) == r.e.take(i - 1).push(r.e[i - 1]),
		r.e.take(i).drop_last() == r.e.take(i - 1),
		r.e.take(i).last() == r.e[i - 1],
		!terminal(r.t[i - 1].state.phase),
		route(reviewed_ids(), r.n, r.t[i - 1].state, r.e[i - 1], r.t[i]),
		r.e[i - 1].issued == sent(r.t, i).len(),
		outstanding(r.t[i - 1].state.phase, sent(r.t, i).len() as int, r.e[i - 1].order.0 as int),
		fits(model(), r.h, sent(r.t, i)[r.e[i - 1].order.0 - 1], r.e[i - 1]),
{
	every_edge(model(), r, i - 1);
	assert(r.e.take(i) =~= r.e.take(i - 1).push(r.e[i - 1]));
	assert(r.e.take(i).drop_last() =~= r.e.take(i - 1));
}

spec fn update(p: Phase, g: Gate, e: Event) -> Gate {
	if p is Reviewing { put(g, e) } else if p is Draining { drained(g, e) } else { put_checks(g, e) }
}

proof fn settle(r: Trace, i: int, g: Gate)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1),
		group(r.t[i - 1].state.phase) == Some(g),
	ensures ({
		let p = r.t[i - 1].state.phase;
		let e = r.e[i - 1];
		let x = update(p, g, e);
		&&& x.b == g.b
		&&& remaining(x) == remaining(g) - 1
		&&& complete(x) <==> remaining(x) == 0
		&&& forall|q: int| #[trigger] open_slot(x, q) <==> open_slot(g, q) && q != e.order.0
		&&& !(e.what is Worked)
		&&& !complete(x) ==> group(r.t[i].state.phase) == Some(x) && r.t[i].orders@.len() == 0
	}),
{
	delivery(r, i);
	let p = r.t[i - 1].state.phase;
	let e = r.e[i - 1];
	let x = update(p, g, e);
	assert(open_slot(g, e.order.0 as int));
	assert forall|q: int| #[trigger] open_slot(x, q) <==> open_slot(g, q) && q != e.order.0 by {}
}

proof fn layout_step(r: Trace, i: int)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1),
	ensures layout(r, i),
{
	delivery(r, i);
	let p = r.t[i - 1].state.phase;
	if let Some(g) = group(p) { settle(r, i, g); }
	match p {
		Phase::Checking(_) => { assert(layout(r, i)) by {}; },
		Phase::RiskChecks(_) => { assert(layout(r, i)) by {}; },
		Phase::Reviewing(_) => { assert(layout(r, i)) by {}; },
		Phase::Confirming(_) => { assert(layout(r, i)) by {}; },
		_ => { assert(layout(r, i)) by {}; },
	}
}

proof fn pending_update(r: Trace, i: int, q: int)
	requires history(model(), r), 0 < i < r.t.len(),
	ensures pending(sent(r.t, i + 1), r.e.take(i), q) <==> (
		if q <= sent(r.t, i).len() {
			pending(sent(r.t, i), r.e.take(i - 1), q) && r.e[i - 1].order.0 != q
		} else {
			q <= sent(r.t, i + 1).len() && !(r.t[i].orders@[q - sent(r.t, i).len() - 1] is End)
		}
	),
{
	let old = sent(r.t, i);
	let o = sent(r.t, i + 1);
	let p = r.e.take(i);
	if pending(o, p, q) {
		assert(p[i - 1].order.0 != q);
		assert forall|k: int| 0 <= k < i - 1 implies (#[trigger] r.e.take(i - 1)[k]).order.0 != q by {
			assert(p[k] == r.e.take(i - 1)[k]);
		}
	} else if q > old.len() || (pending(old, r.e.take(i - 1), q) && r.e[i - 1].order.0 != q) {
		assert forall|k: int| 0 <= k < i implies (#[trigger] p[k]).order.0 != q by {
			if q > old.len() {
				every_edge(model(), r, k);
				sent_prefix(r.t, k + 1, i);
			} else if k < i - 1 {
				assert(p[k] == r.e.take(i - 1)[k]);
			}
		}
	}
}

proof fn frontier_step(r: Trace, i: int)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1), layout(r, i),
	ensures frontier_at(r, i),
{
	delivery(r, i);
	let old = r.t[i - 1].state.phase;
	let o = sent(r.t, i + 1);
	let t = r.t[i];
	let e = r.e[i - 1];
	if let Some(g) = group(old) { settle(r, i, g); }
	assert forall|q: int| #[trigger] pending(o, r.e.take(i), q) <==>
		outstanding(t.state.phase, o.len() as int, q) by {
		pending_update(r, i, q);
		assert(pending(sent(r.t, i), r.e.take(i - 1), q) <==> outstanding(old, e.issued as int, q));
		if let Some(g) = group(old) {
			let x = update(old, g, e);
			assert(open_slot(x, q) <==> open_slot(g, q) && q != e.order.0);
			if complete(x) { assert(!open_slot(x, q)); }
		}
		if q > e.issued && q <= o.len() && !terminal(t.state.phase) {
			assert(!(t.orders@[q - e.issued - 1] is End));
		}
		if let Some(h) = group(t.state.phase) {
			if t.orders@.len() > 0 {
				assert(h == blank(slots(h.b.of, e.issued, t.orders@.len() == 3)));
			}
		}
	}
}

proof fn cost(o: Seq<Order>, a: Seq<Order>, id: (Step, Role))
	requires a.len() <= 3, a.len() > 1 ==> forall|j: int| 0 <= j < a.len() ==> !(#[trigger] a[j] is Work),
	ensures count(o + a, id) == count(o, id) + if a.len() == 1 && job(a[0], id) { 1int } else { 0int },
{
	let x = o + a;
	if a.len() == 0 { assert(x =~= o); }
	else if a.len() == 1 { assert(x.drop_last() =~= o); }
	else if a.len() == 2 {
		assert(x.drop_last().drop_last() =~= o);
		assert(!(a[0] is Work) && !(a[1] is Work));
		reveal_with_fuel(count, 3);
	} else {
		assert(x.drop_last().drop_last().drop_last() =~= o);
		assert(!(a[0] is Work) && !(a[1] is Work) && !(a[2] is Work));
		reveal_with_fuel(count, 4);
	}
}

proof fn rank_step(r: Trace, i: int)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1), layout(r, i),
	ensures 0 <= reviewed_rank(reviewed_ids(), r.t[i].state) < reviewed_rank(reviewed_ids(), r.t[i - 1].state),
{
	delivery(r, i);
	let p = r.t[i - 1].state.phase;
	if let Some(g) = group(p) { settle(r, i, g); }
	let d = reviewed_ids();
	let less = 0 <= reviewed_rank(d, r.t[i].state) < reviewed_rank(d, r.t[i - 1].state);
	match p {
		Phase::Checking(_) | Phase::Reviewing(_) => { assert(less) by {}; },
		Phase::RiskChecks(_) | Phase::Confirming(_) => { assert(less) by {}; },
		_ => { assert(less) by {}; },
	}
}

proof fn budget_step(r: Trace, i: int)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1), layout(r, i),
	ensures budget(r, i), reviewed_rank(reviewed_ids(), r.t[i].state) < reviewed_rank(reviewed_ids(), r.t[i - 1].state),
{
	rank_step(r, i);
	delivery(r, i);
	let a = r.t[i].orders@;
	let o = sent(r.t, i);
	assert forall|j: int| a.len() > 1 && 0 <= j < a.len() implies !(#[trigger] a[j] is Work) by {}
	cost(o, a, ids().plan);
	cost(o, a, ids().make);
	cost(o, a, ids().fix);
}

proof fn induct(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures invariant_at(r, i),
	decreases i,
{
	if i == 0 {
		assert(initial(r.n, r.t[0]));
		let o = sent(r.t, 1);
		assert(sent(r.t, 0).len() == 0);
		assert(o =~= r.t[0].orders@);
		assert(o.drop_last() =~= Seq::<Order>::empty());
		assert forall|q: int| #[trigger] pending(o, r.e.take(0), q) <==> q == 1 by {}
		reveal_with_fuel(count, 2);
	} else {
		induct(r, i - 1);
		layout_step(r, i);
		frontier_step(r, i);
		budget_step(r, i);
	}
}

proof fn delegated_bound(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(), flag(r.n, reviewed_ids().delegate_input),
	ensures i <= 61, sent(r.t, i + 1).len() <= 62,
{
	induct(r, i);
	if terminal(r.t[i].state.phase) && i > 0 {
		induct(r, i - 1);
		delivery(r, i);
		if i > 1 {
			induct(r, i - 2);
			delivery(r, i - 1);
		}
		assert(!(r.t[i - 1].state.phase is Asking));
		assert(reviewed_rank(reviewed_ids(), r.t[i - 1].state) >= 2);
	}
}

pub proof fn progress(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures claim_reviewed_progress(model(), reviewed_ids(), r, i),
{
	induct(r, i);
	if i > 0 {
		induct(r, i - 1);
		budget_step(r, i);
	}
	if flag(r.n, reviewed_ids().delegate_input) { delegated_bound(r, i); }
}

pub proof fn frontier(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures claim_frontier(model(), ids(), r, i),
{
	induct(r, i);
	let o = sent(r.t, i + 1);
	let p = r.e.take(i);
	let phase = r.t[i].state.phase;
	if terminal(phase) {
		if i < r.e.len() { every_edge(model(), r, i); }
	} else if let Some(g) = group(phase) {
		let q = if g.b.test is Some && g.t is Pending { g.b.test->0 }
			else if g.a is Pending { g.b.first } else { g.b.second->0 };
		assert(pending(o, p, q.0 as int));
		if i > 0 {
			induct(r, i - 1);
			delivery(r, i);
		}
	} else { assert(pending(o, p, o.len() as int)); }
}

pub proof fn on_red(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures claim_reviewed_on_red(model(), reviewed_ids(), r, i),
{
	assert forall|j: int| 0 <= j < i implies #[trigger] route(reviewed_ids(), r.n, r.t[j].state, r.e[j], r.t[j + 1]) by {
		induct(r, j);
		delivery(r, j + 1);
	}
}

spec fn lineage(r: Trace, i: int, q: OrderNo) -> bool {
	let o = sent(r.t, i + 1);
	&&& 1 <= q.0 <= o.len()
	&&& from_build(ids(), o.take(q.0 as int), q)
}

spec fn made_here(o: Seq<Order>, q: OrderNo) -> bool {
	job(o[q.0 - 1], ids().make) || job(o[q.0 - 1], ids().fix)
}

spec fn subject_at(r: Trace, i: int) -> bool {
	let p = r.t[i].state.phase;
	let o = sent(r.t, i + 1);
	let events = r.e.take(i);
	match p {
		Phase::Challenging(q) | Phase::PlanDecision(q) => latest_result(events, q),
		Phase::Building | Phase::Repairing => lineage(r, i, OrderNo(o.len() as u32)),
		Phase::Checking(g) | Phase::Reviewing(g) | Phase::RiskChecks(g) =>
			latest_result(events, g.b.of) && lineage(r, i, g.b.of) && made_here(o, g.b.of),
		Phase::Draining(g) => latest_result(events, g.b.of),
		Phase::Judging(q) | Phase::Deciding(q) => latest_result(events, q) && lineage(r, i, q) && made_here(o, q),
		Phase::Merging(q) => latest_result(events, q) && lineage(r, i, OrderNo(o.len() as u32)),
		Phase::Confirming(g) => latest_result(events, g.b.of) && lineage(r, i, g.b.of)
			&& job(o[g.b.of.0 - 1], ids().merge) && r.h.filled.contains(((r.h.actor)(g.b.of), ids().merge.1)),
		Phase::Trying(q) => latest_result(events, q) && lineage(r, i, q)
			&& job(o[q.0 - 1], ids().merge) && r.h.filled.contains(((r.h.actor)(q), ids().merge.1)),
		_ => true,
	}
}

proof fn keep(r: Trace, i: int, q: OrderNo)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1),
		latest_result(r.e.take(i - 1), q), !(r.e[i - 1].what is Worked),
	ensures latest_result(r.e.take(i), q), lineage(r, i - 1, q) ==> lineage(r, i, q),
{
	delivery(r, i);
	retain_result(r.e.take(i - 1), r.e[i - 1], q);
	if lineage(r, i - 1, q) {
		assert(sent(r.t, i + 1).take(q.0 as int) =~= sent(r.t, i).take(q.0 as int));
	}
}

proof fn group_subject(r: Trace, i: int, g: Gate)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1), invariant_at(r, i),
		subject_at(r, i - 1), group(r.t[i - 1].state.phase) == Some(g),
	ensures subject_at(r, i),
{
	delivery(r, i);
	settle(r, i, g);
	keep(r, i, g.b.of);
	let o = sent(r.t, i);
	let a = r.t[i].orders@;
	assert((o + a).take((o + a).len() as int) =~= o + a);
}

proof fn single_subject(r: Trace, i: int)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1), invariant_at(r, i),
		subject_at(r, i - 1), group(r.t[i - 1].state.phase) is None,
	ensures subject_at(r, i),
{
	delivery(r, i);
	let e = r.e[i - 1];
	let p = r.t[i - 1].state.phase;
	let o = sent(r.t, i);
	let a = r.t[i].orders@;
	let n = (o + a).len() as int;
	if e.what is Worked {
		assert(r.e.take(i)[i - 1] == e);
		assert(latest_result(r.e.take(i), e.order));
		assert(o.take(o.len() as int) =~= o);
		assert((o + a).take(o.len() as int) =~= o);
	}
	match p {
		Phase::Challenging(q) | Phase::PlanDecision(q) | Phase::Trying(q) | Phase::Deciding(q) | Phase::Judging(q) => { keep(r, i, q); },
		_ => {},
	}
	if a.len() == 1 {
		assert((o + a).take(n) =~= o + a);
		assert((o + a).take(n - 1) =~= o);
		if let Order::Work { after, .. } = a[0] {
			if after@.len() > 0 && after@[0].0 <= o.len() {
				assert(o.take(after@[0].0 as int) =~= (o + a).take(after@[0].0 as int));
			}
		}
	}
}

proof fn subjects(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures subject_at(r, i),
	decreases i,
{
	induct(r, i);
	if i == 0 { return; }
	subjects(r, i - 1);
	induct(r, i - 1);
	delivery(r, i);
	if let Some(g) = group(r.t[i - 1].state.phase) { group_subject(r, i, g); }
	else { single_subject(r, i); }
}

proof fn work_phase(r: Trace, i: int, j: int)
	requires history(model(), r), 0 <= i < r.t.len(), 0 <= j < r.t[i].orders@.len(), r.t[i].orders@[j] is Work,
	ensures
		r.t[i].orders@.len() == 1,
		job(r.t[i].orders@[j], ids().make) ==> r.t[i].state.phase is Building && i > 0 && (r.t[i - 1].state.phase is Challenging || r.t[i - 1].state.phase is PlanDecision),
		job(r.t[i].orders@[j], ids().fix) ==> r.t[i].state.phase is Repairing,
{
	if i > 0 {
		induct(r, i - 1);
		delivery(r, i);
	}
}

proof fn acceptance(r: Trace, i: int)
	requires history(model(), r), 0 < i < r.t.len(), r.t[i - 1].state.phase is Challenging || r.t[i - 1].state.phase is PlanDecision, r.t[i].state.phase is Building,
	ensures accepted(model(), reviewed_ids(), r, i, r.t[i].orders@[0]),
{
	induct(r, i - 1);
	subjects(r, i - 1);
	delivery(r, i);
	let e = r.e[i - 1];
	if let Phase::Challenging(q) = r.t[i - 1].state.phase {
		keep(r, i, q);
		assert(r.h.filled.contains(((r.h.actor)(q), ids().plan.1)));
		assert(seen(r.e.take(i)).contains((e.order, e.what)));
	}
	if let Phase::PlanDecision(q) = r.t[i - 1].state.phase {
		keep(r, i, q);
		induct(r, i - 2);
		delivery(r, i - 1);
		let c = r.e[i - 2];
		assert(r.t[i - 2].state.phase == Phase::Challenging(q));
		assert(r.h.filled.contains(((r.h.actor)(q), ids().plan.1)));
		assert(seen(r.e.take(i - 1)).contains((c.order, c.what)));
		assert(seen(r.e.take(i)).contains((c.order, c.what)));
	}
}

pub proof fn plan_accepted(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures claim_reviewed_plan_accepted(model(), reviewed_ids(), r, i),
{
	induct(r, i);
	let a = r.t[i].orders@;
	let o = sent(r.t, i + 1);
	assert forall|j: int| 0 <= j < a.len() && job(#[trigger] a[j], ids().make)
		implies accepted(model(), reviewed_ids(), r, i, a[j]) by {
		work_phase(r, i, j);
		acceptance(r, i);
	}
	assert forall|j: int| 0 <= j < a.len() && job(#[trigger] a[j], ids().fix)
		implies a.len() == 1 && from_build(ids(), o, OrderNo(o.len() as u32)) by {
		work_phase(r, i, j);
		subjects(r, i);
		assert(o.take(o.len() as int) =~= o);
	}
}

pub proof fn repairs(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures claim_reviewed_repairs(model(), reviewed_ids(), r, i),
{
	induct(r, i);
	if i > 0 {
		induct(r, i - 1);
		subjects(r, i - 1);
		delivery(r, i);
		records(r, i - 1);
		let p = r.t[i - 1].state.phase;
		if let Some(g) = group(p) {
			settle(r, i, g);
			if !(p is Draining) && !(p is RiskChecks) && !(r.e[i - 1].what is Failed) { record_answer(r, i, g); }
			keep(r, i, g.b.of);
		}
		if let Phase::Trying(q) = p { keep(r, i, q); }
	}
}

spec fn has_input(p: Seq<Event>, q: OrderNo) -> bool {
	exists|u: int| 0 <= u < p.len() && (#[trigger] p[u]).order == q
}

proof fn dependencies_ready(r: Trace, i: int, j: int)
	requires history(model(), r), 0 <= i < r.t.len(), 0 <= j < r.t[i].orders@.len(), r.t[i].orders@[j] is Work,
	ensures r.t[i].orders@[j] matches Order::Work { after, .. } &&
		(forall|k: int| 0 <= k < after.len() ==> has_input(r.e.take(i), #[trigger] after@[k])),
{
	induct(r, i);
	if i == 0 { return; }
	induct(r, i - 1);
	subjects(r, i - 1);
	delivery(r, i);
	let p = r.e.take(i);
	let e = r.e[i - 1];
	let old = r.t[i - 1].state.phase;
	let o = sent(r.t, i);
	assert(p[i - 1] == e);
	if let Some(g) = group(old) {
		settle(r, i, g);
		keep(r, i, g.b.of);
		assert(has_input(p, g.b.of));
	}
	match old {
		Phase::Challenging(q) | Phase::PlanDecision(q) | Phase::Trying(q) | Phase::Deciding(q) | Phase::Judging(q) => {
			keep(r, i, q);
			assert(has_input(p, q));
		},
		_ => {},
	}
	if let Order::Work { after, .. } = r.t[i].orders@[j] {
		assert forall|k: int| 0 <= k < after.len() implies has_input(p, #[trigger] after@[k]) by {
			let q = after@[k];
			if !has_input(p, q) {
				assert(1 <= q.0 <= o.len() && !(o[q.0 - 1] is End));
				assert(!pending(sent(r.t, i + 1), p, q.0 as int));
				let u = choose|u: int| 0 <= u < i && (#[trigger] p[u]).order.0 == q.0;
				assert(p[u].order == q);
			}
		}
	}
}

proof fn outline_inputs(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures
		i > 0 ==> {
			let prev = (model().phase_number)(r.t[i - 1].state.phase);
			let next = (model().phase_number)(r.t[i].state.phase);
			prev == next || (model().follows)(prev, next)
		},
		r.t[i].state.phase is Draining ==> r.t[i].orders@.len() == 0,
		r.t[i].orders@.len() > 0 && group(r.t[i].state.phase) is Some ==> {
			let gate = group(r.t[i].state.phase)->0;
			r.t[i].orders@.len() == (if gate.b.test is Some { 3int } else { 2int })
		},
		!decision_refused(decision_model(model(), reviewed_ids(), r, i), r, i) || stopped_turn(r.t[i]),
		sent(r.t, i).len() >= i && i < sent(r.t, i + 1).len() <= i + 3,
		sent(r.t, i).len() == 0 || !(sent(r.t, i).last() is End),
		forall|j: int| 0 <= j < r.t[i].orders@.len() && #[trigger] r.t[i].orders@[j] is End ==>
			r.t[i].orders@.len() == 1 && sent(r.t, i).len() == i,
		forall|q: int| #[trigger] pending(sent(r.t, i + 1), r.e.take(i), q) && sent(r.t, i + 1)[q - 1] is Decide ==>
			q == sent(r.t, i + 1).len() && group(r.t[i].state.phase) is None,
		forall|j: int| 0 <= j < r.t[i].orders@.len() ==>
			(#[trigger] r.t[i].orders@[j] matches Order::Work { after, .. } ==>
				forall|k: int| 0 <= k < after.len() ==> has_input(r.e.take(i), #[trigger] after@[k])),
{
	induct(r, i);
	let t = r.t[i];
	let a = t.orders@;
	let p = r.e.take(i);
	let o = sent(r.t, i + 1);
	assert forall|j: int| 0 <= j < a.len() implies
		(#[trigger] a[j] matches Order::Work { after, .. } ==>
			forall|k: int| 0 <= k < after.len() ==> has_input(p, #[trigger] after@[k])) by {
		if a[j] is Work { dependencies_ready(r, i, j); }
	}
	if i > 0 {
		induct(r, i - 1);
		delivery(r, i);
	}
	assert(!decision_refused(decision_model(model(), reviewed_ids(), r, i), r, i) || stopped_turn(t));
	assert(sent(r.t, i).len() >= i && i < o.len() <= i + 3);
	assert(sent(r.t, i).len() == 0 || !(sent(r.t, i).last() is End));
	assert forall|j: int| 0 <= j < a.len() && #[trigger] a[j] is End implies a.len() == 1 && sent(r.t, i).len() == i by {}
	assert forall|q: int| #[trigger] pending(o, p, q) && o[q - 1] is Decide implies q == o.len() && group(t.state.phase) is None by {
		if let Some(g) = group(t.state.phase) { assert(open_slot(g, q)); }
	}
}

spec fn decision_or_end(p: Phase) -> bool {
	p is Asking || terminal(p) || p is PlanDecision || p is Judging || p is RiskChecks || p is Deciding
}

proof fn outline_rules(r: Trace, i: int, m: Model)
	requires history(model(), r), 0 <= i < r.t.len(),
		m.phase_number == model().phase_number, m.follows == model().follows,
		m.declared == model().declared, m.in_state == model().in_state, m.limits == model().limits,
		m.human == model().human,
		forall|v: Step| (#[trigger] (m.release_choice)(v) == 0) <==> release_choice(v) == 0,
		!decision_refused(m, r, i) || stopped_turn(r.t[i]),
		!decision_or_end(r.t[i].state.phase),
	ensures claim_outline(m, ids(), r, i),
{
	induct(r, i);
	let t = r.t[i];
	outline_inputs(r, i);
	subjects(r, i);
	match t.state.phase {
		Phase::Checking(_) | Phase::Confirming(_) => { assert(claim_outline(m, ids(), r, i)) by {}; },
		Phase::Reviewing(_) | Phase::Trying(_) => { assert(claim_outline(m, ids(), r, i)) by {}; },
		_ => { assert(claim_outline(m, ids(), r, i)) by {}; },
	}
}

pub proof fn outline(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures claim_reviewed_outline(model(), reviewed_ids(), r, i),
{
	outline_inputs(r, i);
	let m = decision_model(model(), reviewed_ids(), r, i);
	assert forall|v: Step| (#[trigger] (m.release_choice)(v) == 0) <==> release_choice(v) == 0 by {}
	let t = r.t[i];
	if !decision_or_end(t.state.phase) {
		outline_rules(r, i, m);
		return;
	}
	induct(r, i);
	let p = r.e.take(i);
	if i > 0 {
		induct(r, i - 1);
		subjects(r, i - 1);
		delivery(r, i);
		let e = r.e[i - 1];
		let old = r.t[i - 1].state.phase;
		assert(p[i - 1] == e);
		if let Some(g) = group(old) {
			settle(r, i, g);
			keep(r, i, g.b.of);
		}
		match old {
			Phase::Challenging(q) | Phase::PlanDecision(q) | Phase::Trying(q) | Phase::Deciding(q) | Phase::Judging(q) => { keep(r, i, q); },
			_ => {},
		}
	}
	match t.state.phase {
		Phase::PlanDecision(_) | Phase::Judging(_) => { assert(claim_outline(m, ids(), r, i)) by {}; },
		Phase::RiskChecks(_) | Phase::Deciding(_) => { assert(claim_outline(m, ids(), r, i)) by {}; },
		Phase::Asking => { assert(claim_outline(m, ids(), r, i)) by {}; },
		_ => { assert(claim_outline(m, ids(), r, i)) by {}; },
	}
}

spec fn certificates(r: Trace, i: int) -> bool {
	let d = reviewed_ids();
	let p = r.e.take(i);
	match r.t[i].state.phase {
		Phase::Checking(g) | Phase::Confirming(g) => marked(p, g, false),
		Phase::Reviewing(g) => marked(p, g, true) && checks_passed(model(), d, r, i, g.b.of),
		Phase::RiskChecks(g) => reviewed_result(model(), d, r, i, g.b.of)
			&& risk_mark(p, g.a, g.b.first, g.b.of) && risk_mark(p, g.z, g.b.second->0, g.b.of),
		Phase::Judging(q) => reviewed_result(model(), d, r, i, q) && risk_evidence(model(), d, r, i, q, false),
		Phase::Deciding(q) => reviewed_result(model(), d, r, i, q),
		Phase::Trying(q) => both_passed(model(), d, r, i, q),
		_ => true,
	}
}

proof fn evidence(r: Trace, i: int, q: OrderNo, w: What)
	requires history(model(), r), 0 <= i < r.t.len(), seen(r.e.take(i)).contains((q, w)),
	ensures
		1 <= q.0 <= sent(r.t, i).len(),
		fits(model(), r.h, sent(r.t, i)[q.0 - 1], Event { order: q, issued: 0, what: w }),
{
	let p = r.e.take(i);
	seen_iff(p, q, w);
	let j = choose|j: int| 0 <= j < p.len() && (#[trigger] p[j]).order == q && p[j].what == w;
	assert(p[j] == r.e[j]);
	every_edge(model(), r, j);
	sent_prefix(r.t, j + 1, i);
	assert(sent(r.t, j + 1)[q.0 - 1] == sent(r.t, i)[q.0 - 1]);
}

proof fn kept_review(p: Seq<Event>, e: Event, m: Mark, q: OrderNo, of: OrderNo)
	requires review_mark(p, m, q, of), !(e.what is Failed),
	ensures review_mark(p.push(e), slot(m, Some(q), false, of, e), q, of),
{
	assert(p.push(e).drop_last() =~= p);
	assert(seen(p.push(e)) == seen(p).insert((e.order, e.what)));
	if m is No {
		let by = choose|by: Who| #[trigger] seen(p).contains((q, What::Reviewed { of, approved: false, by }));
		assert(seen(p.push(e)).contains((q, What::Reviewed { of, approved: false, by })));
	}
	if let What::Reviewed { approved: false, by, of: subject } = e.what {
		if e.order == q && subject == of {
			assert(seen(p.push(e)).contains((q, What::Reviewed { of, approved: false, by })));
		}
	}
}

proof fn record_answer(r: Trace, i: int, g: Gate)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1), certificates(r, i - 1),
		group(r.t[i - 1].state.phase) == Some(g), !(r.t[i - 1].state.phase is Draining), !(r.t[i - 1].state.phase is RiskChecks), !(r.e[i - 1].what is Failed),
	ensures marked(r.e.take(i), update(r.t[i - 1].state.phase, g, r.e[i - 1]), r.t[i - 1].state.phase is Reviewing),
{
	delivery(r, i);
	let e = r.e[i - 1];
	let p = r.e.take(i - 1);
	assert(seen(r.e.take(i)) == seen(p).insert((e.order, e.what)));
	if r.t[i - 1].state.phase is Reviewing {
		kept_review(p, e, g.a, g.b.first, g.b.of);
		kept_review(p, e, g.z, g.b.second->0, g.b.of);
	}
}

proof fn green_checks(r: Trace, i: int, g: Gate)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1), certificates(r, i - 1),
		subject_at(r, i - 1), r.t[i - 1].state.phase == Phase::Checking(g) || r.t[i - 1].state.phase == Phase::Confirming(g),
		passed(put_checks(g, r.e[i - 1])),
	ensures
		r.t[i - 1].state.phase is Checking ==> checks_passed(model(), reviewed_ids(), r, i, g.b.of),
		r.t[i - 1].state.phase is Confirming ==> both_passed(model(), reviewed_ids(), r, i, g.b.of),
{
	delivery(r, i);
	settle(r, i, g);
	assert(!(r.e[i - 1].what is Failed));
	record_answer(r, i, g);
	let w = What::Checked { of: g.b.of, passed: true };
	if g.b.test is Some { evidence(r, i, g.b.test->0, w); }
	evidence(r, i, g.b.first, w);
	evidence(r, i, g.b.second->0, w);
}

proof fn green_reviews(r: Trace, i: int, g: Gate)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1), certificates(r, i - 1),
		r.t[i - 1].state.phase == Phase::Reviewing(g), ready(put(g, r.e[i - 1])),
	ensures reviewed_result(model(), reviewed_ids(), r, i, g.b.of),
{
	delivery(r, i);
	settle(r, i, g);
	assert(!(r.e[i - 1].what is Failed));
	record_answer(r, i, g);
	let x = put(g, r.e[i - 1]);
	let q = g.b.of;
	let h = r.h;
	assert(checks_passed(model(), reviewed_ids(), r, i, q));
	if let (Mark::Yes(a), Mark::Yes(z)) = (x.a, x.z) {
		evidence(r, i, g.b.first, What::Reviewed { of: q, approved: true, by: a });
		evidence(r, i, g.b.second->0, What::Reviewed { of: q, approved: true, by: z });
		assert((h.actor)(g.b.first) != (h.actor)(g.b.second->0));
	}
}

proof fn risk_answers(r: Trace, i: int, g: Gate)
	requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1), certificates(r, i - 1),
		r.t[i - 1].state.phase == Phase::RiskChecks(g),
	ensures ({
		let x = put_checks(g, r.e[i - 1]);
		let p = r.e.take(i);
		&&& risk_mark(p, x.a, g.b.first, g.b.of) && risk_mark(p, x.z, g.b.second->0, g.b.of)
		&&& complete(x) && x.z is Pass ==> risk_evidence(model(), reviewed_ids(), r, i, g.b.of, x.a is Pass)
	}),
{
	delivery(r, i);
	settle(r, i, g);
	let e = r.e[i - 1];
	let x = put_checks(g, e);
	assert(seen(r.e.take(i)) == seen(r.e.take(i - 1)).insert((e.order, e.what)));
	assert(risk_mark(r.e.take(i), x.a, g.b.first, g.b.of));
	assert(risk_mark(r.e.take(i), x.z, g.b.second->0, g.b.of));
	let w = What::Checked { of: g.b.of, passed: true };
	if x.a is Pass { evidence(r, i, g.b.first, w); }
	if x.z is Pass { evidence(r, i, g.b.second->0, w); }
}

proof fn records(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures certificates(r, i),
	decreases i,
{
	if i == 0 { return; }
	induct(r, i - 1);
	subjects(r, i - 1);
	records(r, i - 1);
	delivery(r, i);
	let p = r.t[i - 1].state.phase;
	let e = r.e[i - 1];
	if let Some(g) = group(p) {
		if !(p is Draining) && !(p is RiskChecks) && !(e.what is Failed) { record_answer(r, i, g); }
		if (p is Checking || p is Confirming) && passed(put_checks(g, e)) { green_checks(r, i, g); }
		if p is Reviewing && ready(put(g, e)) { green_reviews(r, i, g); }
		if p is RiskChecks { risk_answers(r, i, g); }
	}
}

pub proof fn confirmed(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures claim_reviewed_confirmed(model(), reviewed_ids(), r, i),
{
	induct(r, i);
	if i == 0 { return; }
	induct(r, i - 1);
	delivery(r, i);
	if let Phase::Trying(q) = r.t[i - 1].state.phase {
		subjects(r, i - 1);
		records(r, i - 1);
		keep(r, i, q);
		let e = r.e[i - 1];
		assert(r.h.filled.contains(((r.h.actor)(q), ids().merge.1)));
		assert(seen(r.e.take(i)).contains((e.order, e.what)));
	} else {
		let a = r.t[i].orders@;
		assert(!(r.t[i].state.phase is Done));
		assert forall|j: int| 0 <= j < a.len() implies !(#[trigger] a[j] matches Order::End { outcome: Outcome::Done, .. }) by {}
	}
}

proof fn issued_position(r: Trace, i: int, k: int)
	requires history(model(), r), 0 <= i < r.t.len(), 0 <= k < sent(r.t, i + 1).len(),
	ensures sent(r.t, i + 1)[k] matches Order::Check { step, of } ==> {
		&&& of.0 <= k
		&&& required_check(model(), reviewed_ids(), step) ==> k < of.0 + 3
		&&& command(step) == command(ids().safe) ==> k == of.0 + 5
		&&& command(step) == command(reviewed_ids().data) ==> k == of.0 + 6
	},
	decreases i,
{
	if i > 0 {
		if k < sent(r.t, i).len() {
			issued_position(r, i - 1, k);
			assert(sent(r.t, i + 1)[k] == sent(r.t, i)[k]);
		} else {
			induct(r, i - 1);
			layout_step(r, i);
			delivery(r, i);
			every_edge(model(), r, i - 1);
			let o = sent(r.t, i);
			assert(sent(r.t, i + 1)[k] == r.t[i].orders@[k - o.len()]);
			assert(r.e[i - 1].order.0 <= o.len());
		}
	} else {
		assert(sent(r.t, 0).len() == 0);
		assert(sent(r.t, 1) =~= r.t[0].orders@);
	}
}

proof fn pass_is_current(r: Trace, i: int, k: int, step: Step, q: OrderNo)
	requires history(model(), r), 0 <= i < r.t.len(), 0 <= k < 200,
		checked_result(model(), r.h, r.e.take(i), step, OrderNo((k + 1) as u32), q),
	ensures current_pass(model(), r, i, step, q, k),
{
	let p = r.e.take(i);
	let w = What::Checked { of: q, passed: true };
	let order = OrderNo((k + 1) as u32);
	seen_iff(p, order, w);
	let j = choose|j: int| 0 <= j < p.len() && (#[trigger] p[j]).order == order && p[j].what == w;
	assert(r.e[j] == p[j]);
	assert forall|n: int| j < n < i implies (#[trigger] r.e[n]).order != order by {
		once(model(), r, j, n);
	}
}

proof fn authorize(r: Trace, i: int, q: OrderNo)
	requires history(model(), r), 0 < i < r.t.len(), r.t[i].state.phase == Phase::Merging(q),
	ensures permission(model(), reviewed_ids(), r, i, q),
{
	induct(r, i - 1);
	subjects(r, i - 1);
	records(r, i - 1);
	delivery(r, i);
	let e = r.e[i - 1];
	let o = sent(r.t, i + 1);
	let old = r.t[i - 1].state.phase;
	if let Phase::RiskChecks(g) = old {
		settle(r, i, g);
		risk_answers(r, i, g);
		assert(g.b.of == q);
	} else { assert(old == Phase::Deciding(q) || old == Phase::Judging(q)); }
	keep(r, i, q);
	assert(reviewed_result(model(), reviewed_ids(), r, i, q));
	assert forall|k: int| 0 <= k < o.len() implies (#[trigger] o[k] matches Order::Check { step, of } ==>
		(of == q && required_check(model(), reviewed_ids(), step) ==> current_pass(model(), r, i, step, q, k))) by {
		issued_position(r, i, k);
		if let Order::Check { step, of } = o[k] {
			if of == q && required_check(model(), reviewed_ids(), step) {
				assert(k == q.0 || k == q.0 + 1 || k == q.0 + 2);
				pass_is_current(r, i, k, step, q);
			}
		}
	}
	if !(old is Deciding) {
		let d = reviewed_ids();
		assert forall|k: int| 0 <= k < o.len() implies (#[trigger] o[k] matches Order::Check { step, of } ==> of == q ==> {
			&&& command(step) == command(ids().safe) ==> k == q.0 + 5
			&&& command(step) == command(d.data) ==> k == q.0 + 6
		}) by { issued_position(r, i, k); }
		if old is Judging {
			assert(seen(r.e.take(i)).contains((e.order, e.what)));
			assert(risk_evidence(model(), d, r, i, q, false));
			assert(judge_approved(model(), d, r, i, q));
		} else {
			assert(risk_evidence(model(), d, r, i, q, true));
			pass_is_current(r, i, q.0 + 5, ids().safe, q);
		}
		pass_is_current(r, i, q.0 + 6, d.data, q);
	}
}

pub proof fn all_required(r: Trace, i: int)
	requires history(model(), r), 0 <= i < r.t.len(),
	ensures claim_reviewed_all_required(model(), reviewed_ids(), r, i),
{
	induct(r, i);
	if let Phase::Merging(q) = r.t[i].state.phase {
		if i == 0 { return; }
		authorize(r, i, q);
	} else if i > 0 {
		induct(r, i - 1);
		delivery(r, i);
	}
}
}
