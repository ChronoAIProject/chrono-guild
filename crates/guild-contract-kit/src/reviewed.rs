use crate::kit::*;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(out =>
	ensures out == put_checks(g, *e)
))]
pub fn record_checks(g: Gate, e: &Event) -> Gate {
	Gate {
		b: g.b,
		t: mark(g.t, g.b.test, true, g.b.of, e),
		a: mark(g.a, Some(g.b.first), true, g.b.of, e),
		z: mark(g.z, g.b.second, true, g.b.of, e),
	}
}

#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok == passed(g), ok ==> complete(g)
))]
pub fn all_passed(g: Gate) -> bool {
	(g.b.test.is_none() || matches!(g.t, Mark::Pass))
		&& matches!(g.a, Mark::Pass)
		&& (g.b.second.is_none() || matches!(g.z, Mark::Pass))
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures out == drained(g, *e), !ready(out) && !passed(out) || out == g
))]
pub fn drain(g: Gate, e: &Event) -> Gate {
	record_checks(g, &Event { order: e.order, issued: e.issued, what: What::Failed })
}

#[cfg_attr(verus_only, verus_spec(b =>
	requires issued <= 200,
	ensures b == slots(of, issued, three)
))]
fn batch_of(of: OrderNo, issued: u32, three: bool) -> Batch {
	let first = if three { issued + 2 } else { issued + 1 };
	Batch {
		of,
		test: if three { Some(OrderNo(issued + 1)) } else { None },
		first: OrderNo(first),
		second: Some(OrderNo(first + 1)),
	}
}

#[cfg_attr(verus_only, verus_spec(out =>
	requires issued <= 200,
	ensures out.0 == blank(slots(of, issued, extra is Some)),
		out.1@ == check_orders(of, extra, a, z)
))]
pub fn check_batch(of: OrderNo, issued: u32, extra: Option<Step>, a: Step, z: Step) -> (Gate, Vec<Order>) {
	let mut orders = Vec::new();
	if let Some(step) = extra {
		orders.push(Order::Check { step, of });
	}
	orders.push(Order::Check { step: a, of });
	orders.push(Order::Check { step: z, of });
	#[cfg(verus_only)]
	proof! { assert(orders@ =~= check_orders(of, extra, a, z)); }
	(begin(batch_of(of, issued, extra.is_some())), orders)
}

#[cfg_attr(verus_only, verus_spec(out =>
	requires issued <= 200,
	ensures out.0 == blank(slots(of, issued, false)), out.1@ == review_orders(of, a, z)
))]
pub fn review_batch(of: OrderNo, issued: u32, a: (Step, Role), z: (Step, Role)) -> (Gate, Vec<Order>) {
	let orders = vec![Order::Review { step: a.0, role: a.1, of }, Order::Review { step: z.0, role: z.1, of }];
	#[cfg(verus_only)]
	proof! { assert(orders@ =~= review_orders(of, a, z)); }
	(begin(batch_of(of, issued, false)), orders)
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures out@ == links(b)
))]
pub fn dependencies(b: Batch) -> Vec<OrderNo> {
	let mut after = Vec::new();
	after.push(b.of);
	if let Some(q) = b.test {
		after.push(q);
	}
	after.push(b.first);
	if let Some(q) = b.second {
		after.push(q);
	}
	#[cfg(verus_only)]
	proof! { assert(after@ =~= links(b)); }
	after
}

#[cfg(verus_only)]
verus! {
use crate::outline::{Phase, State, plan_phase, risk_phase, judge_phase, weighing_phase};
use crate::trace::*;
use crate::validate::latest_work;

pub struct ReviewedIds {
	pub base: Ids,
	pub challenge: (Step, Role),
	pub checks: [Step; 3],
	pub reviews: [(Step, Role); 2],
	pub confirmations: [Step; 2],
	pub replans: u32,
	pub plan_input: u32,
	pub delegate_input: u32,
	pub plan_vote: (Step, Role),
	pub build: u32,
	pub again: u32,
	pub judge: (Step, Role),
	pub data: Step,
}

pub open spec fn put_checks(g: Gate, e: Event) -> Gate {
	Gate {
		b: g.b,
		t: slot(g.t, g.b.test, true, g.b.of, e),
		a: slot(g.a, Some(g.b.first), true, g.b.of, e),
		z: slot(g.z, g.b.second, true, g.b.of, e),
	}
}

pub open spec fn passed(g: Gate) -> bool {
	(g.b.test is None || g.t is Pass) && g.a is Pass && (g.b.second is None || g.z is Pass)
}

pub open spec fn drained(g: Gate, e: Event) -> Gate {
	put_checks(g, Event { what: What::Failed, ..e })
}

pub open spec fn slots(of: OrderNo, issued: u32, three: bool) -> Batch {
	let first = if three { issued + 2 } else { issued + 1 };
	Batch {
		of,
		test: if three { Some(OrderNo((issued + 1) as u32)) } else { None },
		first: OrderNo(first as u32),
		second: Some(OrderNo((first + 1) as u32)),
	}
}

pub open spec fn check_orders(of: OrderNo, extra: Option<Step>, a: Step, z: Step) -> Seq<Order> {
	let first = Order::Check { step: a, of };
	let second = Order::Check { step: z, of };
	if let Some(step) = extra { seq![Order::Check { step, of }, first, second] } else { seq![first, second] }
}

pub open spec fn review_orders(of: OrderNo, a: (Step, Role), z: (Step, Role)) -> Seq<Order> {
	seq![Order::Review { step: a.0, role: a.1, of }, Order::Review { step: z.0, role: z.1, of }]
}

pub open spec fn links(b: Batch) -> Seq<OrderNo> {
	let prefix = if let Some(q) = b.test { seq![b.of, q, b.first] } else { seq![b.of, b.first] };
	if let Some(q) = b.second { prefix.push(q) } else { prefix }
}

pub open spec fn one(t: Turn<State>, phase: Phase, z: Rounds, o: Order) -> bool {
	t.state.phase == phase && t.state.rounds == z && t.orders@ == seq![o]
}

pub open spec fn request(t: Turn<State>, phase: Phase, z: Rounds, id: (Step, Role), deps: Seq<OrderNo>) -> bool {
	&&& t.state.phase == phase && t.state.rounds == z && t.orders@.len() == 1
	&&& job(t.orders@[0], id) && (t.orders@[0] matches Order::Work { after, .. } && after@ == deps)
}

pub open spec fn first_plan(d: ReviewedIds, t: Turn<State>) -> bool {
	request(t, Phase::Planning, Rounds { limit: d.replans, used: 0 }, d.base.plan, seq![])
}

pub open spec fn flag(n: Needs, index: u32) -> bool {
	1 <= index <= n.values.len() && n.values@[index - 1] == Val::Flag(true)
}

pub open spec fn stuck(d: Ids, delegated: bool, t: Turn<State>, z: Rounds, q: OrderNo) -> bool {
	if delegated { stopped_turn(t) && t.state.rounds == z }
	else { one(t, Phase::Asking, z, question(d.ask, q)) }
}

pub open spec fn repair_or_stop(d: Ids, delegated: bool, t: Turn<State>, z: Rounds, q: OrderNo, deps: Seq<OrderNo>) -> bool {
	if let Some(r) = grant(z) {
		request(t, Phase::Repairing, r, d.fix, deps)
	} else { stuck(d, delegated, t, z, q) }
}

pub open spec fn handoff(d: Ids, t: Turn<State>, z: Rounds, q: OrderNo) -> bool {
	stuck(d, false, t, z, q)
}

pub open spec fn retry(d: Ids, t: Turn<State>, z: Rounds, q: OrderNo, deps: Seq<OrderNo>) -> bool {
	repair_or_stop(d, false, t, z, q, deps)
}

pub open spec fn ballot(d: Ids, t: Turn<State>, z: Rounds, q: OrderNo) -> bool {
	one(t, Phase::Deciding(q), z, question(d.vote, q))
}

pub open spec fn advance(d: Ids, t: Turn<State>, z: Rounds, q: OrderNo) -> bool {
	request(t, Phase::Merging(q), z, d.merge, seq![q])
}

pub open spec fn wait_for(t: Turn<State>, phase: Phase, z: Rounds) -> bool {
	t.state.phase == phase && t.state.rounds == z && t.orders@.len() == 0
}

pub open spec fn drain_group(d: Ids, delegated: bool, t: Turn<State>, z: Rounds, g: Gate) -> bool {
	if complete(g) { stuck(d, delegated, t, z, g.b.of) } else { wait_for(t, Phase::Draining(g), z) }
}

pub open spec fn finish_group(d: Ids, t: Turn<State>, z: Rounds, g: Gate) -> bool {
	drain_group(d, false, t, z, g)
}

pub open spec fn plan_response(d: ReviewedIds, show: bool, delegated: bool, t: Turn<State>, z: Rounds, q: OrderNo, e: Event) -> bool {
	let deps = seq![q, e.order];
	match e.what {
		What::Reviewed { approved: true, .. } => if show {
			plan_phase(t.state.phase) == Some(q) && t.state.rounds == z && t.orders@ == seq![question(d.plan_vote, q)]
		} else {
			request(t, Phase::Building, Rounds { limit: d.base.repairs, used: 0 }, d.base.make, deps)
		},
		What::Reviewed { approved: false, .. } if grant(z) is Some =>
			request(t, Phase::Planning, grant(z)->0, d.base.plan, deps),
		_ => stuck(d.base, delegated, t, z, q),
	}
}

pub open spec fn challenge_answer(d: ReviewedIds, t: Turn<State>, z: Rounds, q: OrderNo, e: Event) -> bool {
	plan_response(d, false, false, t, z, q, e)
}

pub open spec fn decision_answer(d: ReviewedIds, delegated: bool, t: Turn<State>, z: Rounds, q: OrderNo, e: Event) -> bool {
	let deps = seq![q, at_offset(q, 1), e.order];
	if q.0 > 200 { stopped_turn(t) && t.state.rounds == z } else { match e.what {
		What::Decided { choice, .. } if choice == d.build =>
			request(t, Phase::Building, Rounds { limit: d.base.repairs, used: 0 }, d.base.make, deps),
		What::Decided { choice, .. } if choice == d.again => if let Some(r) = grant(z) {
			request(t, Phase::Planning, r, d.base.plan, deps)
		} else { stuck(d.base, delegated, t, z, q) },
		_ => stopped_turn(t) && t.state.rounds == z,
	} }
}

// Only a charged return to Planning or its exhausted handoff can continue
// after this choice. All other turns use the ordinary refusal rule.
pub open spec fn decision_model(m: Model, d: ReviewedIds, r: Trace, i: int) -> Model {
	let s = r.t[i - 1].state;
	let e = r.e[i - 1];
	let step = d.plan_vote.0;
	let again = i > 0 && d.again != 0 && (m.release_choice)(step) != 0
		&& (e.what matches What::Decided { choice, .. } && choice == d.again)
		&& (plan_phase(s.phase) matches Some(q) && q.0 <= 200
			&& sent(r.t, i)[e.order.0 - 1] == question(d.plan_vote, q)
			&& decision_answer(d, flag(r.n, d.delegate_input), r.t[i], s.rounds, q, e));
	Model { release_choice: |v: Step| if again && v == step { d.again } else { (m.release_choice)(v) }, ..m }
}

pub open spec fn claim_reviewed_outline(m: Model, d: ReviewedIds, r: Trace, i: int) -> bool {
	claim_outline(decision_model(m, d, r, i), d.base, r, i)
}

pub open spec fn check_response(d: ReviewedIds, t: Turn<State>, z: Rounds, g: Gate, e: Event, last: bool) -> bool {
	check_group_response(d, false, t, z, g, e, last)
}

pub open spec fn check_group_response(d: ReviewedIds, delegated: bool, t: Turn<State>, z: Rounds, g: Gate, e: Event, last: bool) -> bool {
	let x = put_checks(g, e);
	let q = g.b.of;
	if e.what is Failed { drain_group(d.base, delegated, t, z, x) }
	else if !complete(x) { wait_for(t, if last { Phase::Confirming(x) } else { Phase::Checking(x) }, z) }
	else if !passed(x) { repair_or_stop(d.base, delegated, t, z, q, links(g.b)) }
	else if last {
		one(t, Phase::Trying(q), z, Order::Review { step: d.base.tester.0, role: d.base.tester.1, of: q })
	} else {
		&&& t.state.phase == Phase::Reviewing(blank(slots(q, e.issued, false)))
		&&& t.state.rounds == z && t.orders@ == review_orders(q, d.reviews[0], d.reviews[1])
	}
}

pub open spec fn review_response(d: Ids, n: Needs, t: Turn<State>, z: Rounds, g: Gate, e: Event) -> bool {
	reviews_answer(d, n, false, Step(0), t, z, g, e)
}

pub open spec fn reviews_answer(d: Ids, n: Needs, delegated: bool, data: Step, t: Turn<State>, z: Rounds, g: Gate, e: Event) -> bool {
	let x = put(g, e);
	let q = g.b.of;
	if e.what is Failed { drain_group(d, delegated, t, z, x) }
	else if !complete(x) { wait_for(t, Phase::Reviewing(x), z) }
	else if !ready(x) { repair_or_stop(d, delegated, t, z, q, links(g.b)) }
	else if vote_required(d, n) { ballot(d, t, z, q) }
	else if data.0 == 0 {
		weighing_phase(t.state.phase) == Some(q) && t.state.rounds == z && t.orders@ == seq![Order::Check { step: d.safe, of: q }]
	} else {
		&&& risk_phase(t.state.phase) == Some(blank(slots(q, e.issued, false)))
		&&& t.state.rounds == z && t.orders@ == check_orders(q, None, d.safe, data)
	}
}

pub open spec fn risk_response(d: ReviewedIds, delegated: bool, t: Turn<State>, z: Rounds, g: Gate, e: Event) -> bool {
	let x = put_checks(g, e);
	let q = g.b.of;
	if !complete(x) {
		risk_phase(t.state.phase) == Some(x) && t.state.rounds == z && t.orders@.len() == 0
	} else if !(x.z is Pass) { ballot(d.base, t, z, q) }
	else if x.a is Pass { advance(d.base, t, z, q) }
	else if delegated {
		&&& judge_phase(t.state.phase) == Some(q) && t.state.rounds == z
		&&& t.orders@ == seq![Order::Review { step: d.judge.0, role: d.judge.1, of: q }]
	} else { ballot(d.base, t, z, q) }
}

pub open spec fn route(d: ReviewedIds, n: Needs, s: State, e: Event, t: Turn<State>) -> bool {
	let z = s.rounds;
	let b = d.base;
	let q = e.order;
	let delegated = flag(n, d.delegate_input);
	if let Some(k) = plan_phase(s.phase) { decision_answer(d, delegated, t, z, k, e) }
	else if let Some(g) = risk_phase(s.phase) { risk_response(d, delegated, t, z, g, e) }
	else if let Some(k) = judge_phase(s.phase) {
		if e.what matches What::Reviewed { approved: true, of, .. } && of == k {
			advance(b, t, z, k)
		} else { stopped_turn(t) && t.state.rounds == z }
	} else if let Some(k) = weighing_phase(s.phase) {
		if e.what matches What::Checked { passed: true, .. } { advance(b, t, z, k) } else { ballot(b, t, z, k) }
	} else { match s.phase {
		Phase::Planning => if e.what is Worked {
			one(t, Phase::Challenging(q), z, Order::Review { step: d.challenge.0, role: d.challenge.1, of: q })
		} else { stuck(b, delegated, t, z, q) },
		Phase::Challenging(k) => plan_response(d, flag(n, d.plan_input), delegated, t, z, k, e),
		Phase::Building | Phase::Repairing => if e.what is Worked {
			&&& t.state.phase == Phase::Checking(blank(slots(q, e.issued, true)))
			&&& t.state.rounds == z
			&&& t.orders@ == check_orders(q, Some(d.checks[0]), d.checks[1], d.checks[2])
		} else { stuck(b, delegated, t, z, q) },
		Phase::Checking(g) => check_group_response(d, delegated, t, z, g, e, false),
		Phase::Reviewing(g) => reviews_answer(b, n, delegated, d.data, t, z, g, e),
		Phase::Deciding(k) => if e.what matches What::Decided { choice, .. } && choice == b.yes {
			advance(b, t, z, k)
		} else { stopped_turn(t) && t.state.rounds == z },
		Phase::Merging(_) => if e.what is Worked {
			&&& t.state.phase == Phase::Confirming(blank(slots(q, e.issued, false)))
			&&& t.state.rounds == z && t.orders@ == check_orders(q, None, d.confirmations[0], d.confirmations[1])
		} else { stuck(b, delegated, t, z, q) },
		Phase::Confirming(g) => check_group_response(d, delegated, t, z, g, e, true),
		Phase::Trying(k) => match e.what {
			What::Reviewed { approved: true, .. } =>
				one(t, Phase::Done, z, Order::End { outcome: Outcome::Done, of: Some(k) }),
			What::Reviewed { approved: false, .. } => repair_or_stop(b, delegated, t, z, k, seq![k, q]),
			_ => stuck(b, delegated, t, z, k),
		},
		Phase::Draining(g) => drain_group(b, delegated, t, z, drained(g, e)),
		Phase::Asking => stopped_turn(t) && t.state.rounds == z,
		_ => false,
	} }
}

// promise on_red A fresh group waits for all its answers. A negative check or review leads to a new plan, a repair or a person. A check or review that could not run uses no repair and leads to a person. Safety nonpass requires a vote. A decision without release stops the run.
pub open spec fn claim_reviewed_on_red(m: Model, d: ReviewedIds, r: Trace, i: int) -> bool {
	&&& (m.human)(d.base.ask.1) && (m.human)(d.base.vote.1)
	&&& d.base.yes != 0 && d.base.yes == (m.release_choice)(d.base.vote.0)
	&&& (m.release_choice)(d.base.ask.0) == 0
	&&& d.plan_input != 0 ==> (m.human)(d.plan_vote.1) && (m.release_choice)(d.plan_vote.0) == d.build
		&& d.again != 0 && d.again != d.build && (m.choice)(d.plan_vote.0, d.again)
	&&& first_plan(d, r.t[0])
	&&& forall|j: int| 0 <= j < i ==> #[trigger] route(d, r.n, r.t[j].state, r.e[j], r.t[j + 1])
}

pub open spec fn remaining(g: Gate) -> int {
	(if g.b.test is Some { left(g.t) } else { 0int }) + left(g.a) + left(g.z)
}

pub open spec fn answer_limit(d: ReviewedIds) -> int {
	if d.plan_input == 0 { 15 + 2 * d.replans + 12 * d.base.repairs }
	else { 17 + 3 * d.replans + 13 * d.base.repairs }
}

pub open spec fn reviewed_rank(d: ReviewedIds, s: State) -> int {
	let extra = if d.plan_input == 0 { 0int } else { 1int };
	let left = d.base.repairs - s.rounds.used;
	let n = if d.plan_input == 0 { 12 * left } else { 13 * left };
	let plan = answer_limit(d) - if d.plan_input == 0 { 2 * s.rounds.used } else { 3 * s.rounds.used };
	match s.phase {
		Phase::Planning => plan,
		Phase::Challenging(_) => plan - 1,
		Phase::Building | Phase::Repairing => n + 13 + extra,
		Phase::Checking(g) => n + 9 + extra + remaining(g),
		Phase::Reviewing(g) => n + 7 + extra + remaining(g),
		Phase::Deciding(_) => n + 6,
		Phase::Merging(_) => n + 5,
		Phase::Confirming(g) => n + 2 + remaining(g),
		Phase::Trying(_) => n + 2,
		Phase::Draining(g) => 1 + remaining(g),
		Phase::Asking => 1,
		_ => if plan_phase(s.phase) is Some { plan - 2 }
			else if let Some(g) = risk_phase(s.phase) { n + 6 + remaining(g) }
			else if judge_phase(s.phase) is Some { n + 6 }
			else if weighing_phase(s.phase) is Some { n + 7 }
			else { 0 },
	}
}

// promise progress Each answer lowers a nonnegative rank. The run takes at most {answers} answers and {orders} orders.
pub open spec fn claim_reviewed_progress(m: Model, d: ReviewedIds, r: Trace, i: int) -> bool {
	let s = r.t[i].state;
	let rank = reviewed_rank(d, s);
	let end = s.phase is Done || s.phase is Stopped;
	&&& 0 <= rank <= answer_limit(d) - i
	&&& flag(r.n, d.delegate_input) ==> i < answer_limit(d) && sent(r.t, i + 1).len() <= answer_limit(d)
	&&& end <==> rank == 0
	&&& i > 0 ==> rank < reviewed_rank(d, r.t[i - 1].state)
	&&& sent(r.t, i + 1).len() <= answer_limit(d) + if end { 1int } else { 0int }
}

pub open spec fn at_offset(q: OrderNo, k: int) -> OrderNo {
	OrderNo((q.0 + k) as u32)
}

pub open spec fn signed(m: Model, h: Facts, p: Seq<Event>, id: (Step, Role), q: OrderNo, s: OrderNo) -> bool {
	let a = (h.actor)(q);
	let by = (h.number)(who(m, h, id.1, a));
	let w = What::Reviewed { of: s, approved: true, by };
	&&& seen(p).contains((q, w))
	&&& fits(m, h, Order::Review { step: id.0, role: id.1, of: s }, Event { order: q, issued: 0, what: w })
}

pub open spec fn checked_result(m: Model, h: Facts, p: Seq<Event>, step: Step, q: OrderNo, s: OrderNo) -> bool {
	let w = What::Checked { of: s, passed: true };
	seen(p).contains((q, w)) && passed_on(m, h, step, s, Event { order: q, issued: 0, what: w })
}

pub open spec fn from_build(d: Ids, o: Seq<Order>, q: OrderNo) -> bool
	decreases q.0,
{
	let w = o[q.0 - 1];
	&&& 1 <= q.0 <= o.len()
	&&& job(w, d.make) || ((job(w, d.fix) || job(w, d.merge)) &&
		(w matches Order::Work { after, .. } && after@.len() > 0 && after@[0].0 < q.0
			&& from_build(d, o.take(after@[0].0 as int), after@[0])))
}

pub open spec fn accepted(m: Model, d: ReviewedIds, r: Trace, i: int, w: Order) -> bool {
	let o = sent(r.t, i);
	let p = r.e.take(i);
	let b = d.base;
	let e = p.last();
	let show = flag(r.n, d.plan_input);
	let j = if show { i - 2 } else { i - 1 };
	let s = p[j - 1].order;
	let challenge = p[j].order;
	&&& j >= 1 && 1 <= s.0 && s.0 + 1 == challenge.0 && e.order.0 == o.len()
	&&& job(o[s.0 - 1], b.plan) && latest_work(p, s)
	&&& o[s.0 as int] == Order::Review { step: d.challenge.0, role: d.challenge.1, of: s }
	&&& signed(m, r.h, p, d.challenge, challenge, s)
	&&& (r.h.actor)(s) != (r.h.actor)(challenge)
	&&& if show {
		&&& challenge.0 + 1 == e.order.0 && o.last() == question(d.plan_vote, s)
		&&& d.build != 0 && d.build == (m.release_choice)(d.plan_vote.0)
		&&& e.what matches What::Decided { choice, .. } && choice == d.build
		&&& fits(m, r.h, o.last(), e) && r.h.people.contains((r.h.actor)(e.order))
		&&& w matches Order::Work { after, .. } && after@ == seq![s, challenge, e.order]
	} else {
		&&& challenge == e.order && o.last() == o[s.0 as int]
		&&& w matches Order::Work { after, .. } && after@ == seq![s, challenge]
	}
}

// promise plan_accepted The run allows at most {replans} after the first plan. Build follows the acceptance of the latest plan by a reviewer who did not write it. Every repair descends from that build.
pub open spec fn claim_reviewed_plan_accepted(m: Model, d: ReviewedIds, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	let o = sent(r.t, i);
	let b = d.base;
	&&& count(o + a, b.plan) <= 1 + d.replans
	&&& count(o + a, b.make) <= 1
	&&& forall|j: int| 0 <= j < a.len() && job(#[trigger] a[j], b.make) ==> accepted(m, d, r, i, a[j])
	&&& forall|j: int| 0 <= j < a.len() && job(#[trigger] a[j], b.fix) ==>
		a.len() == 1 && from_build(b, o + a, OrderNo((o.len() + 1) as u32))
}

pub open spec fn checks_passed(m: Model, d: ReviewedIds, r: Trace, i: int, q: OrderNo) -> bool {
	let o = sent(r.t, i + 1);
	let p = r.e.take(i);
	let k = q.0 as int;
	&&& 1 <= k && k + 3 <= o.len()
	&&& o[k] == Order::Check { step: d.checks[0], of: q }
	&&& o[k + 1] == Order::Check { step: d.checks[1], of: q }
	&&& o[k + 2] == Order::Check { step: d.checks[2], of: q }
	&&& checked_result(m, r.h, p, d.checks[0], at_offset(q, 1), q)
	&&& checked_result(m, r.h, p, d.checks[1], at_offset(q, 2), q)
	&&& checked_result(m, r.h, p, d.checks[2], at_offset(q, 3), q)
}

pub open spec fn reviewed_result(m: Model, d: ReviewedIds, r: Trace, i: int, q: OrderNo) -> bool {
	let o = sent(r.t, i + 1);
	let p = r.e.take(i);
	let k = q.0 as int;
	let x = at_offset(q, 4);
	let y = at_offset(q, 5);
	let a = d.reviews[0];
	let z = d.reviews[1];
	&&& checks_passed(m, d, r, i, q) && k + 5 <= o.len()
	&&& o[k + 3] == Order::Review { step: a.0, role: a.1, of: q }
	&&& o[k + 4] == Order::Review { step: z.0, role: z.1, of: q }
	&&& signed(m, r.h, p, a, x, q) && signed(m, r.h, p, z, y, q)
	&&& (r.h.actor)(x) != (r.h.actor)(y)
	&&& who(m, r.h, a.1, (r.h.actor)(x)) != who(m, r.h, z.1, (r.h.actor)(y))
	&&& (m.excludes)(a.1, d.base.make.1) && (m.excludes)(a.1, d.base.fix.1)
	&&& (m.excludes)(z.1, d.base.make.1) && (m.excludes)(z.1, d.base.fix.1)
	&&& (m.excludes)(z.1, a.1)
}

pub open spec fn current_pass(m: Model, r: Trace, i: int, step: Step, q: OrderNo, k: int) -> bool {
	exists|j: int| 0 <= j < i && (#[trigger] r.e[j]).order.0 == k + 1 && passed_on(m, r.h, step, q, r.e[j])
		&& forall|n: int| j < n < i && (#[trigger] r.e[n]).order.0 == k + 1 ==> passed_on(m, r.h, step, q, r.e[n])
}

pub open spec fn required_check(m: Model, d: ReviewedIds, step: Step) -> bool {
	let c = (m.command)(step);
	c == (m.command)(d.checks[0]) || c == (m.command)(d.checks[1]) || c == (m.command)(d.checks[2])
}

pub open spec fn risk_mark(p: Seq<Event>, mark: Mark, q: OrderNo, of: OrderNo) -> bool {
	check_mark(p, mark, q, of) || mark is No && seen(p).contains((q, What::Failed))
}

pub open spec fn risk_evidence(m: Model, d: ReviewedIds, r: Trace, i: int, q: OrderNo, safe: bool) -> bool {
	let o = sent(r.t, i);
	let p = r.e.take(i);
	let k = q.0 as int;
	&&& k + 7 <= o.len()
	&&& o[k + 5] == Order::Check { step: d.base.safe, of: q }
	&&& o[k + 6] == Order::Check { step: d.data, of: q }
	&&& checked_result(m, r.h, p, d.data, at_offset(q, 7), q)
	&&& if safe { checked_result(m, r.h, p, d.base.safe, at_offset(q, 6), q) }
		else { risk_mark(p, Mark::No, at_offset(q, 6), q) }
}

pub open spec fn judge_approved(m: Model, d: ReviewedIds, r: Trace, i: int, q: OrderNo) -> bool {
	let o = sent(r.t, i);
	let j = d.judge;
	&&& flag(r.n, d.delegate_input) && !(m.human)(j.1)
	&&& (m.excludes)(j.1, d.base.make.1) && (m.excludes)(j.1, d.base.fix.1)
	&&& (m.excludes)(j.1, d.base.plan.1) && (m.excludes)(j.1, d.base.merge.1)
	&&& (m.excludes)(j.1, d.reviews[0].1) && (m.excludes)(j.1, d.reviews[1].1)
	&&& o.len() == q.0 + 8 && o.last() == Order::Review { step: j.0, role: j.1, of: q }
	&&& r.e[i - 1].order.0 == o.len() && signed(m, r.h, r.e.take(i), j, at_offset(q, 8), q)
	&&& risk_evidence(m, d, r, i, q, false)
}

pub open spec fn permission(m: Model, d: ReviewedIds, r: Trace, i: int, q: OrderNo) -> bool {
	let o = sent(r.t, i);
	let all = sent(r.t, i + 1);
	let e = r.e[i - 1];
	let b = d.base;
	&&& i > 0 && 1 <= q.0 < o.len()
	&&& job(o[q.0 - 1], b.make) || job(o[q.0 - 1], b.fix)
	&&& latest_work(r.e.take(i), q) && reviewed_result(m, d, r, i, q)
	&&& forall|k: int| 0 <= k < all.len() ==> (#[trigger] all[k] matches Order::Check { step, of } ==>
		(of == q && required_check(m, d, step) ==> current_pass(m, r, i, step, q, k)))
	&&& if o.last() == question(b.vote, q) {
		&&& e.order.0 == o.len() && b.yes != 0 && b.yes == (m.release_choice)(b.vote.0)
		&&& e.what matches What::Decided { choice, .. } && choice == b.yes
		&&& r.h.people.contains((r.h.actor)(e.order)) && (r.h.target)(e.order) == (r.h.result)(q)
	} else if d.data.0 != 0 {
		&&& !vote_required(b, r.n)
		&&& forall|k: int| 0 <= k < all.len() ==> (#[trigger] all[k] matches Order::Check { step, of } ==> of == q ==> {
			&&& (m.command)(step) == (m.command)(b.safe) ==> k == q.0 + 5
			&&& (m.command)(step) == (m.command)(d.data) ==> k == q.0 + 6
		})
		&&& current_pass(m, r, i, d.data, q, q.0 + 6)
		&&& if o.len() == q.0 + 7 {
			risk_evidence(m, d, r, i, q, true) && current_pass(m, r, i, b.safe, q, q.0 + 5)
		} else { judge_approved(m, d, r, i, q) }
	} else {
		&&& !vote_required(b, r.n) && e.order.0 == o.len()
		&&& o.last() == Order::Check { step: b.safe, of: q } && passed_on(m, r.h, b.safe, q, e)
		&&& forall|k: int| 0 <= k < all.len() && (#[trigger] all[k] matches Order::Check { step, of }
			&& of == q && (m.command)(step) == (m.command)(b.safe)) ==>
			k + 1 == e.order.0 && current_pass(m, r, i, b.safe, q, k)
	}
}

// promise all_required On the exact result to merge, all three checks and repeats must pass, two distinct independent reviewers must approve, and all safety checks must pass or a person must choose “{release}”.
pub open spec fn claim_reviewed_all_required(m: Model, d: ReviewedIds, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	forall|j: int| 0 <= j < a.len() && job(#[trigger] a[j], d.base.merge) ==>
		(a[j] matches Order::Work { after, .. } && after@.len() == 1 && permission(m, d, r, i, after@[0]))
}

pub open spec fn both_passed(m: Model, d: ReviewedIds, r: Trace, i: int, q: OrderNo) -> bool {
	let o = sent(r.t, i + 1);
	let p = r.e.take(i);
	let k = q.0 as int;
	&&& 1 <= k && k + 2 <= o.len() && job(o[k - 1], d.base.merge)
	&&& o[k] == Order::Check { step: d.confirmations[0], of: q }
	&&& o[k + 1] == Order::Check { step: d.confirmations[1], of: q }
	&&& checked_result(m, r.h, p, d.confirmations[0], at_offset(q, 1), q)
	&&& checked_result(m, r.h, p, d.confirmations[1], at_offset(q, 2), q)
}

// promise confirmed Done names the latest merge, after both checks on it passed and a tester who neither built nor merged approved exactly that result.
pub open spec fn claim_reviewed_confirmed(m: Model, d: ReviewedIds, r: Trace, i: int) -> bool {
	let t = r.t[i];
	let a = t.orders@;
	let e = r.e[i - 1];
	let v = d.base.tester;
	let o = sent(r.t, i);
	(t.state.phase is Done || exists|j: int| 0 <= j < a.len() &&
		(#[trigger] a[j] matches Order::End { outcome: Outcome::Done, .. })) ==> {
		&&& i > 0 && t.state.phase is Done && a.len() == 1
		&&& a[0] matches Order::End { outcome: Outcome::Done, of: Some(q) } && {
			&&& latest_work(r.e.take(i), q) && both_passed(m, d, r, i - 1, q)
			&&& e.order.0 == o.len() && o.len() == q.0 + 3
			&&& o.last() == Order::Review { step: v.0, role: v.1, of: q }
			&&& signed(m, r.h, r.e.take(i), v, e.order, q)
			&&& (m.excludes)(v.1, d.base.make.1) && (m.excludes)(v.1, d.base.fix.1) && (m.excludes)(v.1, d.base.merge.1)
			&&& (r.h.actor)(e.order) != (r.h.actor)(q)
		}
	}
}

pub open spec fn check_mark(p: Seq<Event>, m: Mark, q: OrderNo, of: OrderNo) -> bool {
	m is Pending || ((m is Pass || m is No) &&
		seen(p).contains((q, What::Checked { of, passed: m is Pass })))
}

pub open spec fn review_mark(p: Seq<Event>, m: Mark, q: OrderNo, of: OrderNo) -> bool {
	match m {
		Mark::Pending => true,
		Mark::Yes(by) => seen(p).contains((q, What::Reviewed { of, approved: true, by })),
		Mark::No => exists|by: Who| #[trigger] seen(p).contains((q, What::Reviewed { of, approved: false, by })),
		_ => false,
	}
}

pub open spec fn marked(p: Seq<Event>, g: Gate, pair: bool) -> bool {
	let b = g.b;
	&&& b.second is Some
	&&& if pair {
		&&& b.test is None
		&&& review_mark(p, g.a, b.first, b.of) && review_mark(p, g.z, b.second->0, b.of)
	} else {
		&&& b.test is Some ==> check_mark(p, g.t, b.test->0, b.of)
		&&& check_mark(p, g.a, b.first, b.of) && check_mark(p, g.z, b.second->0, b.of)
	}
}

pub open spec fn issued_group(d: ReviewedIds, o: Seq<Order>, phase: Phase, b: Batch) -> bool {
	let k = b.of.0 as int;
	let n = o.len() as int;
	&&& 1 <= k < n && b.first.0 == n - 1 && b.second is Some && (b.second->0).0 == n
	&&& match phase {
		Phase::Checking(_) => n == k + 3 && b.test is Some && (b.test->0).0 == n - 2
			&& o[n - 3] == Order::Check { step: d.checks[0], of: b.of }
			&& o[n - 2] == Order::Check { step: d.checks[1], of: b.of }
			&& o[n - 1] == Order::Check { step: d.checks[2], of: b.of },
		Phase::Reviewing(_) => n == k + 5 && b.test is None
			&& o[n - 2] == Order::Review { step: d.reviews[0].0, role: d.reviews[0].1, of: b.of }
			&& o[n - 1] == Order::Review { step: d.reviews[1].0, role: d.reviews[1].1, of: b.of },
		Phase::Confirming(_) => n == k + 2 && b.test is None
			&& o[n - 2] == Order::Check { step: d.confirmations[0], of: b.of }
			&& o[n - 1] == Order::Check { step: d.confirmations[1], of: b.of },
		_ => risk_phase(phase) is Some && b.test is None && n == k + 7
			&& o[n - 2] == Order::Check { step: d.base.safe, of: b.of }
			&& o[n - 1] == Order::Check { step: d.data, of: b.of },
	}
}

// promise repairs Each repair links its result and the issued answers of the group that failed. Both stages share {repairs}.
pub open spec fn claim_reviewed_repairs(m: Model, d: ReviewedIds, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	let o = sent(r.t, i + 1);
	let b = d.base;
	let old = r.t[i - 1].state;
	let e = r.e[i - 1];
	&&& count(o, b.fix) <= b.repairs
	&&& forall|j: int| 0 <= j < a.len() && job(#[trigger] a[j], b.fix) ==> {
		&&& i > 0 && a.len() == 1 && !(e.what is Failed)
		&&& a[j] matches Order::Work { after, .. } && {
			&&& latest_work(r.e.take(i), after@[0])
			&&& match old.phase {
				Phase::Checking(g) | Phase::Confirming(g) => {
					let x = put_checks(g, e);
					&&& complete(x) && !passed(x) && after@ == links(g.b)
					&&& issued_group(d, sent(r.t, i), old.phase, g.b) && marked(r.e.take(i), x, false)
				},
				Phase::Reviewing(g) => {
					let x = put(g, e);
					&&& complete(x) && !ready(x) && after@ == links(g.b)
					&&& issued_group(d, sent(r.t, i), old.phase, g.b) && marked(r.e.take(i), x, true)
				},
				Phase::Trying(q) => (e.what matches What::Reviewed { of, approved: false, .. } && of == q)
					&& after@ == seq![q, e.order] && e.order.0 == sent(r.t, i).len()
					&& sent(r.t, i).last() == Order::Review { step: b.tester.0, role: b.tester.1, of: q },
				_ => false,
			}
		}
	}
}
}
