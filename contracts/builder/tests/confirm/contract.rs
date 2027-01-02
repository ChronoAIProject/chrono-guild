#[cfg(verus_only)]
use vstd::prelude::*;
use crate::kit::*;
use crate::outline::*;
use crate::trace::*;

// promise start_order
// promise fresh_gate
// promise repairs
// promise on_red
// promise test_before_merge
// promise independent_reviews
// promise right_result
// promise progress
// promise frontier
// promise person_where_needed
// promise confirmed
#[cfg(verus_only)]
verus! {
pub open spec fn work(o: Order, id: (Step, Role), deps: Seq<OrderNo>) -> bool {
    job(o, id) && (o matches Order::Work { after, .. } && after@ == deps)
}

pub open spec fn single(t: Turn<State>, phase: Phase, z: Rounds, o: Order) -> bool {
    t.state.phase == phase && t.state.rounds == z && t.orders@ == seq![o]
}

pub open spec fn initial(n: Needs, t: Turn<State>) -> bool {
    &&& t.state.phase is Planning && t.state.rounds == Rounds { used: 0, limit: 3 }
    &&& t.orders@.len() == 1 && work(t.orders@[0], ids().plan, seq![])
}

pub open spec fn add(q: OrderNo, n: int) -> OrderNo { OrderNo((q.0 + n) as u32) }

pub open spec fn ask(t: Turn<State>, z: Rounds, q: OrderNo) -> bool {
    single(t, Phase::Asking, z, question(ids().ask, q))
}

pub open spec fn vote(t: Turn<State>, z: Rounds, q: OrderNo) -> bool {
    single(t, Phase::Deciding(q), z, question(ids().vote, q))
}

pub open spec fn merging(t: Turn<State>, z: Rounds, q: OrderNo) -> bool {
    &&& t.state.phase == Phase::Merging(q) && t.state.rounds == z
    &&& t.orders@.len() == 1 && uses(ids(), t.orders@[0], q)
}

pub open spec fn repair(t: Turn<State>, z: Rounds, q: OrderNo, deps: Seq<OrderNo>) -> bool {
    if z.used < z.limit {
        &&& t.state.phase is Repairing && Some(t.state.rounds) == grant(z)
        &&& t.orders@.len() == 1 && work(t.orders@[0], ids().fix, deps)
    } else { ask(t, z, q) }
}

pub open spec fn respond(g: Gate, z: Rounds, e: Event, t: Turn<State>) -> bool {
    let d = ids();
    let q = e.order;
    let h = g.b.of;
    match e.what {
        What::Checked { passed: true, .. } => single(t, Phase::Confirming(put(g, e)), z,
            Order::Review { step: d.tester.0, role: d.tester.1, of: h }),
        What::Checked { passed: false, .. } => repair(t, z, h, seq![h, q]),
        What::Reviewed { approved: true, .. } => single(t, Phase::Done, z,
            Order::End { outcome: Outcome::Done, of: Some(h) }),
        What::Reviewed { approved: false, .. } => if g.b.test is Some {
            repair(t, z, h, seq![h, g.b.test->0, q])
        } else { stopped_turn(t) },
        _ => ask(t, z, h),
    }
}

pub open spec fn inspect_work(t: Turn<State>, z: Rounds, e: Event) -> bool {
    let q = e.order;
    let a = t.orders@;
    let d = ids();
    if e.what is Worked {
        let b = Batch { of: q, test: Some(add(q, 1)), first: add(q, 2), second: Some(add(q, 3)) };
        let v = Order::Review { step: d.review.0, role: d.review.1, of: q };
        t.state.phase == Phase::Checking(blank(b)) && t.state.rounds == z
            && a == seq![Order::Check { step: d.test, of: q }, v, v]
    } else { ask(t, z, q) }
}

pub open spec fn reacts(n: Needs, s: State, e: Event, t: Turn<State>) -> bool {
    let z = s.rounds;
    let d = ids();
    let q = e.order;
    let a = t.orders@;
    if q.0 > 200 || e.issued > 200 { stopped_turn(t) }
    else { match s.phase {
        Phase::Planning => if e.what is Worked {
            t.state.phase is Building && t.state.rounds == z && a.len() == 1 && work(a[0], d.make, seq![q])
        } else { ask(t, z, q) },
        Phase::Building => inspect_work(t, z, e),
        Phase::Repairing => inspect_work(t, z, e),
        Phase::Checking(g) => {
            let x = put(g, e);
            let b = g.b;
            if !complete(x) { t.state.phase == Phase::Checking(x) && t.state.rounds == z && a.len() == 0 }
            else if !ready(x) {
                if b.test is Some && b.second is Some { repair(t, z, b.of, findings(d, b)) }
                else { stopped_turn(t) }
            } else if vote_required(d, n) { vote(t, z, b.of) }
            else { single(t, Phase::Weighing(b.of), z, Order::Check { step: d.safe, of: b.of }) }
        },
        Phase::Weighing(k) => if e.what matches What::Checked { passed, .. } && passed {
            merging(t, z, k)
        } else { vote(t, z, k) },
        Phase::Deciding(k) => if e.what matches What::Decided { choice, .. } && choice == d.yes {
            merging(t, z, k)
        } else { stopped_turn(t) && t.state.rounds == z },
        Phase::Merging(_) => if e.what is Worked {
            let b = Batch { of: q, test: Some(add(q, 1)), first: add(q, 2), second: None };
            single(t, Phase::Confirming(blank(b)), z, Order::Check { step: d.deployed, of: q })
        } else { ask(t, z, q) },
        Phase::Confirming(g) => respond(g, z, e, t),
        _ => stopped_turn(t) && t.state.rounds == z,
    }}
}

pub open spec fn fresh(e: Event) -> Batch {
    Batch {
        of: e.order,
        test: Some(OrderNo((e.issued + 1) as u32)),
        first: OrderNo((e.issued + 2) as u32),
        second: Some(OrderNo((e.issued + 3) as u32)),
    }
}

pub open spec fn checks(of: OrderNo) -> Seq<Order> {
    let d = ids();
    let v = Order::Review { step: d.review.0, role: d.review.1, of };
    seq![Order::Check { step: d.test, of }, v, v]
}

spec fn terminal(p: Phase) -> bool {
    p is Done || p is Stopped
}

spec fn waiting(g: Gate) -> int {
    left(g.t) + left(g.a) + left(g.z)
}

spec fn slot_open(g: Gate, q: int) -> bool {
    ||| (g.b.test->0).0 == q && g.t is Pending
    ||| g.b.first.0 == q && g.a is Pending
    ||| (g.b.second->0).0 == q && g.z is Pending
}

spec fn outstanding(p: Phase, n: int, q: int) -> bool {
    match p {
        Phase::Checking(g) => slot_open(g, q),
        Phase::Done | Phase::Stopped => false,
        _ => q == n,
    }
}

spec fn frontier_at(r: Trace, i: int) -> bool {
    let o = sent(r.t, i + 1);
    forall|q: int| #[trigger] pending(o, r.e.take(i), q) <==>
        outstanding(r.t[i].state.phase, o.len() as int, q)
}

spec fn current(r: Trace, i: int, g: Gate) -> bool {
    let b = g.b;
    let o = sent(r.t, i + 1);
    let n = o.len();
    let d = ids();
    &&& exists|u: int| 0 < u <= i && #[trigger] batch(d, r, u, b)
    &&& latest(d, r, i, b.of)
    &&& g == fold_gate(b, r.e.take(i))
    &&& !complete(g)
    &&& latest_result(r.e.take(i), b.of)
    &&& b.of.0 + 3 == n
    &&& b.test is Some && (b.test->0).0 == n - 2
    &&& b.first.0 == n - 1 && b.second is Some && (b.second->0).0 == n
    &&& gate_orders(o, b)
}

spec fn gate_orders(o: Seq<Order>, b: Batch) -> bool {
    let n = o.len();
    &&& n >= 3
    &&& o[n - 3] == checks(b.of)[0]
    &&& o[n - 2] == checks(b.of)[1]
    &&& o[n - 1] == checks(b.of)[2]
}

spec fn version(r: Trace, i: int, q: OrderNo) -> bool {
    let o = sent(r.t, i + 1);
    &&& 1 <= q.0 <= o.len()
    &&& job(o[q.0 - 1], ids().make) || job(o[q.0 - 1], ids().fix)
    &&& latest_result(r.e.take(i), q)
    &&& latest(ids(), r, i, q)
}

spec fn inspecting(r: Trace, i: int, g: Gate) -> bool {
    let d = ids();
    let b = g.b;
    let n = sent(r.t, i + 1).len();
    let a = r.t[i].orders@;
    &&& latest_result(r.e.take(i), b.of)
    &&& b.test is Some
    &&& if g.t is Pending {
        deployment(d, r, i, b) && (b.test->0).0 == n
        && a == seq![Order::Check { step: d.deployed, of: b.of }]
    } else {
        trial(model(), d, r, i, b) && b.first.0 == n
        && a == seq![Order::Review { step: d.tester.0, role: d.tester.1, of: b.of }]
    }
}

spec fn phase_at(r: Trace, i: int) -> bool {
    let d = ids();
    let a = r.t[i].orders@;
    let p = r.t[i].state.phase;
    &&& i == 0 <==> p is Planning
    &&& match p {
        Phase::Planning => a.len() == 1 && job(a[0], d.plan),
        Phase::Building => a.len() == 1 && job(a[0], d.make),
        Phase::Repairing => a.len() == 1 && job(a[0], d.fix),
        Phase::Checking(g) => current(r, i, g) && version(r, i, g.b.of),
        Phase::Weighing(q) => a == seq![Order::Check { step: d.safe, of: q }]
            && version(r, i, q) && !vote_required(d, r.n)
            && sent(r.t, i + 1).len() == q.0 + 4,
        Phase::Confirming(g) => inspecting(r, i, g),
        Phase::Deciding(q) => a == seq![question(d.vote, q)] && version(r, i, q),
        Phase::Merging(q) => a.len() == 1 && uses(d, a[0], q) && version(r, i, q),
        Phase::Asking => a.len() == 1 && (a[0] matches Order::Decide { step, role, .. } && (step, role) == d.ask),
        Phase::Done | Phase::Stopped => a.len() == 1 && a[0] is End,
    }
}

spec fn budget(r: Trace, i: int) -> bool {
    let s = r.t[i].state;
    let o = sent(r.t, i + 1);
    &&& s.rounds.limit == 3 && s.rounds.used <= 3
    &&& s.rounds.used == count(o, ids().fix)
    &&& 0 <= rank(ids(), s) <= 38 - i
    &&& o.len() <= 39
    &&& o.len() == i + match s.phase {
        Phase::Checking(g) => waiting(g),
        _ => 1int,
    }
}

// The phase fixes the subjects and order shapes. The frontier identifies
// the unanswered slots. The budget charges a repair at issue time.
spec fn invariant_at(r: Trace, i: int) -> bool {
    phase_at(r, i) && frontier_at(r, i) && budget(r, i)
}

proof fn prefix(r: Trace, i: int)
    requires history(model(), r), 0 < i < r.t.len(),
    ensures
        r.e.take(i).drop_last() == r.e.take(i - 1),
        r.e.take(i).last() == r.e[i - 1],
        reacts(r.n, r.t[i - 1].state, r.e[i - 1], r.t[i]),
        r.e[i - 1].issued == sent(r.t, i).len(),
        pending(sent(r.t, i), r.e.take(i - 1), r.e[i - 1].order.0 as int),
        fits(model(), r.h, sent(r.t, i)[r.e[i - 1].order.0 - 1], r.e[i - 1]),
{
    every_edge(model(), r, i - 1);
    assert(r.e.take(i).drop_last() =~= r.e.take(i - 1));
}

proof fn no_earlier_slot(r: Trace, i: int, b: Batch)
    requires
        history(model(), r), 0 <= i < r.t.len(),
        b.test is Some, b.second is Some,
        (b.test->0).0 > sent(r.t, i).len(),
        b.first.0 > sent(r.t, i).len(),
        (b.second->0).0 > sent(r.t, i).len(),
    ensures fold_gate(b, r.e.take(i)) == blank(b),
    decreases i,
{
    if i > 0 {
        prefix(r, i);
        sent_prefix(r.t, i - 1, i);
        no_earlier_slot(r, i - 1, b);
    }
}

proof fn still_latest(r: Trace, i: int, q: OrderNo)
    requires latest(ids(), r, i - 1, q), !made(ids(), r, i - 1),
    ensures latest(ids(), r, i, q),
{
    let d = ids();
    let j = choose|j: int| 0 <= j < i - 1 && #[trigger] made(d, r, j)
        && r.e[j].order == q
        && forall|k: int| j < k < i - 1 ==> !#[trigger] made(d, r, k);
    assert forall|k: int| j < k < i implies !#[trigger] made(d, r, k) by {}
}

proof fn latest_answer(r: Trace, i: int, q: OrderNo)
    requires latest(ids(), r, i, q),
    ensures prior(r, i, q),
{
    let d = ids();
    let j = choose|j: int| 0 <= j < i && #[trigger] made(d, r, j)
        && r.e[j].order == q
        && forall|k: int| j < k < i ==> !#[trigger] made(d, r, k);
    assert(r.e[j].order == q);
}

spec fn answered_slot(r: Trace, i: int) -> bool {
    let e = r.e[i - 1];
    let p = r.t[i - 1].state.phase;
    let o = sent(r.t, i);
    &&& !terminal(p)
    &&& o.len() <= 39
    &&& made(ids(), r, i - 1) <==>
        (p is Building || p is Repairing) && e.what is Worked
    &&& !(p is Checking) ==> e.order.0 == o.len() && o[e.order.0 - 1] == r.t[i - 1].orders@[0]
    &&& p matches Phase::Checking(g) ==> recorded(r, i, g)
}

spec fn recorded(r: Trace, i: int, g: Gate) -> bool {
    let e = r.e[i - 1];
    let x = put(g, e);
    &&& slot_open(g, e.order.0 as int)
    &&& waiting(x) == waiting(g) - 1
    &&& forall|q: int| #[trigger] slot_open(x, q) <==> slot_open(g, q) && q != e.order.0
    &&& x == fold_gate(g.b, r.e.take(i))
}

proof fn answer(r: Trace, i: int)
    requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1),
    ensures answered_slot(r, i),
{
    prefix(r, i);
    let e = r.e[i - 1];
    let s = r.t[i - 1].state;
    let o = sent(r.t, i);
    assert(outstanding(s.phase, o.len() as int, e.order.0 as int));
    if let Phase::Checking(g) = s.phase {
        let x = put(g, e);
        assert(slot_open(g, e.order.0 as int));
        assert(waiting(x) == waiting(g) - 1);
        assert forall|q: int| #[trigger] slot_open(x, q) <==> slot_open(g, q) && q != e.order.0 by {}
    } else {
        assert(o[e.order.0 - 1] == r.t[i - 1].orders@[0]);
    }
}

proof fn subjects(r: Trace, i: int)
    requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1),
    ensures
        r.t[i].state.phase matches Phase::Checking(g) ==> current(r, i, g) && version(r, i, g.b.of),
        r.t[i].state.phase matches Phase::Weighing(q) ==> version(r, i, q),
        r.t[i].state.phase matches Phase::Deciding(q) ==> version(r, i, q),
        r.t[i].state.phase matches Phase::Merging(q) ==> version(r, i, q),
{
    prefix(r, i);
    answer(r, i);
    let e = r.e[i - 1];
    let d = ids();
    let o = sent(r.t, i);
    let next_o = sent(r.t, i + 1);
    assert(r.e.take(i) =~= r.e.take(i - 1).push(e));
    assert(r.e.take(i)[i - 1] == e);
    if made(d, r, i - 1) {
        let b = fresh(e);
        assert(batch(d, r, i, b));
        assert(latest(d, r, i, e.order));
        assert(latest_result(r.e.take(i), e.order));
        no_earlier_slot(r, i, b);
        assert(current(r, i, blank(b)));
        assert(next_o[e.order.0 - 1] == o[e.order.0 - 1]);
    } else {
        let q = match r.t[i - 1].state.phase {
            Phase::Checking(g) => g.b.of,
            Phase::Weighing(x) | Phase::Deciding(x) => x,
            _ => { return; },
        };
        assert(version(r, i - 1, q));
        still_latest(r, i, q);
        assert(!(e.what is Worked));
        retain_result(r.e.take(i - 1), e, q);
        assert(next_o[q.0 - 1] == o[q.0 - 1]);
        if let Phase::Checking(g) = r.t[i - 1].state.phase {
            if !complete(put(g, e)) {
                assert(next_o =~= o);
                assert(current(r, i, put(g, e)));
            }
        }
    }
}

proof fn inspection_step(r: Trace, i: int)
    requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1),
    ensures r.t[i].state.phase matches Phase::Confirming(g) ==> inspecting(r, i, g),
{
    prefix(r, i);
    answer(r, i);
    let e = r.e[i - 1];
    let d = ids();
    assert(r.e.take(i) =~= r.e.take(i - 1).push(e));
    assert(r.e.take(i)[i - 1] == e);
    if let Phase::Confirming(g) = r.t[i].state.phase {
        if let Phase::Confirming(old) = r.t[i - 1].state.phase {
            retain_result(r.e.take(i - 1), e, g.b.of);
            assert(passed_on(model(), r.h, d.deployed, g.b.of, e));
            assert(trial(model(), d, r, i, old.b));
        } else {
            assert(latest_result(r.e.take(i), e.order));
            assert(deployment(d, r, i, g.b));
        }
    }
}

proof fn phase_step(r: Trace, i: int)
    requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1),
    ensures
        phase_at(r, i),
        !terminal(r.t[i].state.phase) ==> (forall|j: int| 0 <= j < r.t[i].orders@.len()
            ==> !(#[trigger] r.t[i].orders@[j] is End)),
        terminal(r.t[i].state.phase) ==> (r.t[i].state.phase is Stopped <==>
            r.t[i].orders@[0] == Order::End { outcome: Outcome::Stopped, of: None }),
        r.t[i].orders@.len() == 0 ==> (r.t[i - 1].state.phase matches Phase::Checking(g)
            && r.t[i].state.phase == Phase::Checking(put(g, r.e[i - 1]))),
        r.t[i].orders@.len() > 0 && r.t[i].state.phase is Checking ==> made(ids(), r, i - 1),
{
    prefix(r, i);
    answer(r, i);
    subjects(r, i);
    inspection_step(r, i);
    if let Phase::Deciding(q) = r.t[i - 1].state.phase {
        still_latest(r, i, q);
    }
    // Prove the two gate transitions separately to bound each solver query.
    match r.t[i - 1].state.phase {
        Phase::Checking(_) => { assert(phase_at(r, i)) by {}; },
        Phase::Confirming(_) => { assert(phase_at(r, i)) by {}; },
        _ => { assert(phase_at(r, i)) by {}; },
    }
}

proof fn turn_cost(a: Seq<Order>, o: Seq<Order>)
    requires a.len() <= 1 || (exists|q: OrderNo| a == #[trigger] checks(q)),
    ensures count(o + a, ids().fix) == count(o, ids().fix)
        + if a.len() == 1 && job(a[0], ids().fix) { 1int } else { 0int },
{
    if a.len() == 0 {
        assert(o + a =~= o);
    } else if a.len() == 1 {
        assert((o + a).drop_last() =~= o);
    } else {
        let x = o + a;
        assert(x.drop_last().drop_last().drop_last() =~= o);
        reveal_with_fuel(count, 4);
    }
}

proof fn budget_step(r: Trace, i: int)
    requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1),
    ensures budget(r, i), confirm_rank(ids(), r.t[i].state) < confirm_rank(ids(), r.t[i - 1].state),
{
    prefix(r, i);
    answer(r, i);
    let t = r.t[i];
    let old = r.t[i - 1].state;
    let e = r.e[i - 1];
    if made(ids(), r, i - 1) {
        assert(t.orders@ == checks(e.order));
    }
    turn_cost(t.orders@, sent(r.t, i));
    if let Phase::Checking(g) = old.phase {
        let x = put(g, e);
        assert(complete(x) <==> waiting(x) == 0);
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
    requires history(model(), r), 0 < i < r.t.len(), invariant_at(r, i - 1),
    ensures frontier_at(r, i),
{
    prefix(r, i);
    answer(r, i);
    phase_step(r, i);
    let old = sent(r.t, i);
    let o = sent(r.t, i + 1);
    let t = r.t[i];
    let e = r.e[i - 1];
    assert forall|q: int| #[trigger] pending(o, r.e.take(i), q) <==>
        outstanding(t.state.phase, o.len() as int, q) by {
        pending_update(r, i, q);
        assert(pending(old, r.e.take(i - 1), q) <==>
            outstanding(r.t[i - 1].state.phase, old.len() as int, q));
        if let Phase::Checking(g) = r.t[i - 1].state.phase {
            let x = put(g, e);
            assert(slot_open(x, q) <==> slot_open(g, q) && q != e.order.0);
            if complete(x) {
                assert(!slot_open(x, q));
            }
        }
        if q > old.len() && q <= o.len() && !terminal(t.state.phase) {
            assert(!(t.orders@[q - old.len() - 1] is End));
        }
        if let Phase::Checking(g) = t.state.phase {
            if t.orders@.len() > 0 {
                assert(t.orders@ == checks(e.order));
                assert(g == blank(fresh(e)));
            }
        }
    }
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
        assert(count(o.drop_last(), ids().fix) == 0);
    } else {
        induct(r, i - 1);
        phase_step(r, i);
        budget_step(r, i);
        frontier_step(r, i);
    }
}

pub proof fn progress(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_progress(model(), ids(), r, i),
{
    induct(r, i);
    if i > 0 {
        induct(r, i - 1);
        budget_step(r, i);
    }
    if let Phase::Checking(g) = r.t[i].state.phase {
        assert(waiting(g) > 0);
    }
}

pub proof fn frontier(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_frontier(model(), ids(), r, i),
{
    induct(r, i);
    if i > 0 {
        induct(r, i - 1);
        phase_step(r, i);
    }
    let o = sent(r.t, i + 1);
    let p = r.e.take(i);
    let phase = r.t[i].state.phase;
    if terminal(phase) {
        if i < r.e.len() {
            every_edge(model(), r, i);
        }
    } else if let Phase::Checking(g) = phase {
        let q = if g.t is Pending { g.b.test->0 }
            else if g.a is Pending { g.b.first } else { g.b.second->0 };
        assert(pending(o, p, q.0 as int));
    } else {
        assert(pending(o, p, o.len() as int));
    }
}

pub proof fn start_order(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_start_order(model(), ids(), r, i),
{
    if i > 0 {
        prefix(r, i);
        induct(r, i - 1);
    }
}

proof fn finding_answer(r: Trace, i: int, q: OrderNo)
    requires
        history(model(), r), 0 < i < r.t.len(), invariant_at(r, i),
        r.t[i].state.phase is Repairing,
        1 <= q.0 <= sent(r.t, i).len(), !(sent(r.t, i)[q.0 - 1] is End),
    ensures exists|k: int| 0 <= k < i && (#[trigger] r.e.take(i)[k]).order == q,
{
    let o = sent(r.t, i + 1);
    assert(!pending(o, r.e.take(i), q.0 as int));
    let k = choose|k: int| 0 <= k < i && (#[trigger] r.e.take(i)[k]).order.0 == q.0;
    assert(r.e[k] == r.e.take(i)[k]);
}

spec fn has_input(r: Trace, i: int, q: OrderNo) -> bool {
    exists|u: int| 0 <= u < i && (#[trigger] r.e.take(i)[u]).order == q
}

proof fn dependencies_ready(r: Trace, i: int, j: int)
    requires history(model(), r), 0 <= i < r.t.len(),
        0 <= j < r.t[i].orders@.len(), r.t[i].orders@[j] is Work,
    ensures (r.t[i].orders@[j] matches Order::Work { after, .. } ==>
            forall|k: int| 0 <= k < after.len() ==> has_input(r, i, #[trigger] after@[k])),
{
    induct(r, i);
    let d = ids();
    let t = r.t[i];
    let p = r.e.take(i);
    let o = sent(r.t, i + 1);
    if i > 0 {
        induct(r, i - 1);
        prefix(r, i);
        answer(r, i);
        let e = r.e[i - 1];
        let old = r.t[i - 1].state;
        assert(p =~= r.e.take(i - 1).push(e));
        assert(p[i - 1] == e);
        assert(j == 0);
        assert(has_input(r, i, e.order));
        match old.phase {
            Phase::Checking(g) => {
                retain_result(r.e.take(i - 1), e, g.b.of);
                assert(has_input(r, i, g.b.of));
                if t.state.phase is Repairing {
                    finding_answer(r, i, g.b.test->0);
                    finding_answer(r, i, g.b.first);
                    finding_answer(r, i, g.b.second->0);
                    assert(has_input(r, i, g.b.test->0));
                    assert(has_input(r, i, g.b.first));
                    assert(has_input(r, i, g.b.second->0));
                }
            },
            Phase::Confirming(g) => {
                retain_result(r.e.take(i - 1), e, g.b.of);
                assert(has_input(r, i, g.b.of));
                if t.state.phase is Repairing && e.what is Reviewed {
                    assert(trial(model(), d, r, i - 1, g.b));
                    assert(p[i - 2] == r.e[i - 2]);
                    assert(has_input(r, i, g.b.test->0));
                }
            },
            Phase::Weighing(q) | Phase::Deciding(q) => {
                retain_result(r.e.take(i - 1), e, q);
            },
            _ => {},
        }
    }
    if let Phase::Merging(q) = t.state.phase {
        latest_answer(r, i, q);
        assert(has_input(r, i, q));
    }
}

pub proof fn outline(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_outline(model(), ids(), r, i),
{
    assert forall|j: int| 0 <= j < r.t[i].orders@.len() implies
        (#[trigger] r.t[i].orders@[j] matches Order::Work { after, .. } ==>
            forall|k: int| 0 <= k < after.len() ==> has_input(r, i, #[trigger] after@[k])) by {
        if r.t[i].orders@[j] is Work { dependencies_ready(r, i, j); }
    }
    induct(r, i);
    let t = r.t[i];
    let p = r.e.take(i);
    let o = sent(r.t, i + 1);
    if i > 0 {
        induct(r, i - 1);
        prefix(r, i);
        answer(r, i);
        let e = r.e[i - 1];
        assert(p =~= r.e.take(i - 1).push(e));
        assert(p[i - 1] == e);
        if let Phase::Checking(g) = r.t[i - 1].state.phase {
            retain_result(r.e.take(i - 1), e, g.b.of);
        }
        if let Phase::Confirming(g) = r.t[i - 1].state.phase {
            retain_result(r.e.take(i - 1), e, g.b.of);
        }
    }
    assert(phase_number(t.state.phase) > 0);
    assert(!decision_refused(model(), r, i) || stopped_turn(t));
    let a = t.orders@;
    assert(sent(r.t, i).len() >= i && i < o.len() <= i + 3);
    assert(sent(r.t, i).len() == 0 || !(sent(r.t, i).last() is End));
    assert forall|j: int| 0 <= j < a.len() && #[trigger] a[j] is End implies a.len() == 1 && sent(r.t, i).len() == i by {}
    assert forall|q: int| #[trigger] pending(o, p, q) && o[q - 1] is Decide implies q == o.len() by {
        if let Phase::Checking(g) = t.state.phase {
            assert(slot_open(g, q));
        }
    }
    // Split the large order table by the form of the turn.
    match t.state.phase {
        Phase::Checking(_) => { assert(claim_outline(model(), ids(), r, i)) by {}; },
        Phase::Deciding(_) => { assert(claim_outline(model(), ids(), r, i)) by {}; },
        Phase::Repairing => { assert(claim_outline(model(), ids(), r, i)) by {}; },
        Phase::Asking => { assert(claim_outline(model(), ids(), r, i)) by {}; },
        _ => { assert(claim_outline(model(), ids(), r, i)) by {}; },
    }
}

pub proof fn fresh_gate(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_fresh_gate(model(), ids(), r, i),
{
    induct(r, i);
    if i > 0 {
        induct(r, i - 1);
        prefix(r, i);
        answer(r, i);
        if made(ids(), r, i - 1) {
            assert(batch(ids(), r, i, fresh(r.e[i - 1])));
        }
        if let Phase::Confirming(g) = r.t[i].state.phase {
            if g.t is Pending {
                assert(deployment(ids(), r, i, g.b));
            }
        }
    }
}

pub proof fn on_red(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_on_red(model(), ids(), r, i),
{
    if i > 0 {
        induct(r, i - 1);
        prefix(r, i);
        answer(r, i);
        fresh_gate(r, i);
        let e = r.e[i - 1];
        if let Phase::Checking(g) = r.t[i - 1].state.phase {
            still_latest(r, i, g.b.of);
            assert(live(ids(), r, i, g.b));
            assert(gate_response(ids(), r, i, g.b));
        }
        if let Phase::Confirming(g) = r.t[i - 1].state.phase {
            if e.what matches What::Checked { passed, .. } && passed {
                assert(trial(model(), ids(), r, i, g.b));
            }
        }
    }
}

pub proof fn confirmed(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_confirmed(model(), ids(), r, i),
{
    induct(r, i);
    if i > 0 {
        induct(r, i - 1);
        prefix(r, i);
        answer(r, i);
        if r.t[i].state.phase is Done {
            let d = ids();
            let m = model();
            let h = r.h;
            let v = d.tester.1;
            let e = r.e[i - 1];
            let g = confirming_phase(r.t[i - 1].state.phase)->0;
            assert(trial(m, d, r, i - 1, g.b));
            assert(r.e.take(i) =~= r.e.take(i - 1).push(e));
            retain_result(r.e.take(i - 1), e, g.b.of);
            assert forall|j: int| 0 <= j < i && #[trigger] made(d, r, j)
                implies who(m, h, v, (h.actor)(r.e[j].order)) != who(m, h, v, (h.actor)(e.order)) by {
                every_edge(m, r, j);
                assert(h.filled.contains(((h.actor)(r.e[j].order), d.make.1)));
            }
            every_edge(m, r, i - 3);
            assert(h.filled.contains(((h.actor)(g.b.of), d.merge.1)));
            assert(confirmation(m, d, r, i, g.b.of));
        }
    }
}

// There is one safety check after the three gate answers for this version.
proof fn safety_slot(r: Trace, i: int, q: OrderNo)
    requires
        history(model(), r), 0 < i < r.t.len(),
        sent(r.t, i)[r.e[i - 1].order.0 - 1] matches Order::Check { step, of }
            && of == q && command(step) == command(ids().safe),
    ensures i == q.0 + 4,
{
    induct(r, i - 1);
    answer(r, i);
    assert(r.t[i - 1].state.phase == Phase::Weighing(q));
}

pub proof fn person_where_needed(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_person_where_needed(model(), ids(), r, i),
{
    let d = ids();
    let a = r.t[i].orders@;
    induct(r, i);
    if i > 0 {
        induct(r, i - 1);
        prefix(r, i);
        answer(r, i);
        if let Phase::Merging(q) = r.t[i].state.phase {
            let e = r.e[i - 1];
            assert(r.e.take(i) =~= r.e.take(i - 1).push(e));
            assert(uses(d, a[0], q));
            if r.t[i - 1].state.phase is Weighing {
                green_prefix(r, i - 1, q);
                safety_slot(r, i, q);
                let o = sent(r.t, i + 1);
                assert forall|k: int| 0 <= k < o.len()
                    && (#[trigger] o[k] matches Order::Check { step, of }
                        && of == q && command(step) == command(d.safe))
                    implies exists|j: int| 0 <= j < i && (#[trigger] r.e[j]).order.0 == k + 1
                        && passed_on(model(), r.h, d.safe, q, r.e[j]) by {
                    // Only the merge is pending. Locate the actual answer
                    // and recover the step as it was issued on that turn.
                    assert(!pending(o, r.e.take(i), k + 1));
                    let j = choose|j: int| 0 <= j < i && (#[trigger] r.e.take(i)[j]).order.0 == k + 1;
                    assert(r.e.take(i)[j] == r.e[j]);
                    every_edge(model(), r, j);
                    sent_prefix(r.t, j + 1, i + 1);
                    assert(sent(r.t, j + 1)[k] == o[k]);
                    safety_slot(r, j + 1, q);
                    assert(j == i - 1);
                }
            }
            assert(merge_permission(model(), d, r, i, q)) by {};
        }
    }
}

pub proof fn repairs(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_repairs(model(), ids(), r, i),
{
    induct(r, i);
    let d = ids();
    if i > 0 {
        induct(r, i - 1);
        prefix(r, i);
        answer(r, i);
        let e = r.e[i - 1];
        assert(r.e.take(i) =~= r.e.take(i - 1).push(e));
        if r.t[i].state.phase is Repairing {
            let deps = match r.t[i].orders@[0] { Order::Work { after, .. } => after@, _ => seq![] };
            if let Phase::Checking(g) = r.t[i - 1].state.phase {
                still_latest(r, i, g.b.of);
                retain_result(r.e.take(i - 1), e, g.b.of);
                assert(red(d, r, i, g.b));
            }
            if let Phase::Confirming(g) = r.t[i - 1].state.phase {
                retain_result(r.e.take(i - 1), e, g.b.of);
                assert(confirmation_repair(model(), d, r, i, deps));
            }
        }
    }
}

proof fn reviewers(b: Batch, p: Seq<Event>) -> (pair: (Who, Who))
    requires certified(b, p), b.second is Some,
    ensures
        pair.0 != pair.1,
        seen(p).contains((b.first, What::Reviewed { of: b.of, approved: true, by: pair.0 })),
        seen(p).contains((b.second->0, What::Reviewed { of: b.of, approved: true, by: pair.1 })),
{
    let x = choose|x: Who| #[trigger] seen(p).contains((b.first,
        What::Reviewed { of: b.of, approved: true, by: x }))
        && (b.second is None || exists|y: Who| x != y && #[trigger] seen(p).contains((b.second->0,
            What::Reviewed { of: b.of, approved: true, by: y })));
    let y = choose|y: Who| x != y && #[trigger] seen(p).contains((b.second->0,
        What::Reviewed { of: b.of, approved: true, by: y }));
    (x, y)
}

spec fn reviewed(p: Phase, q: OrderNo) -> bool {
    p == Phase::Deciding(q) || p == Phase::Weighing(q) || p == Phase::Merging(q)
}

// A safety answer and a vote can extend a green prefix. Neither replaces
// a gate answer, and no work intervenes on the way to the merge.
proof fn green_prefix(r: Trace, i: int, q: OrderNo)
    requires history(model(), r), 0 <= i < r.t.len(), reviewed(r.t[i].state.phase, q),
    ensures green(ids(), r, i, q),
    decreases i,
{
    induct(r, i);
    let d = ids();
    if i > 0 {
        induct(r, i - 1);
        prefix(r, i);
        answer(r, i);
        if let Phase::Checking(g) = r.t[i - 1].state.phase {
            assert(live(d, r, i, g.b));
            gate_law(g.b, r.e.take(i));
            assert(certified(g.b, r.e.take(i)));
        } else {
            green_prefix(r, i - 1, q);
            let b = choose|b: Batch| b.of == q && #[trigger] live(d, r, i - 1, b)
                && certified(b, r.e.take(i - 1));
            assert(live(d, r, i, b));
            batch_orders(r, i - 1, b);
            let (x, y) = reviewers(b, r.e.take(i - 1));
            assert(seen(r.e.take(i)).contains((b.first, What::Reviewed { of: q, approved: true, by: x })));
            assert(seen(r.e.take(i)).contains((b.second->0, What::Reviewed { of: q, approved: true, by: y })));
            assert(certified(b, r.e.take(i)));
        }
    }
}

proof fn release_turn(r: Trace, i: int, j: int)
    requires
        history(model(), r), 0 <= i < r.t.len(),
        0 <= j < r.t[i].orders@.len(), release(ids(), r.t[i].orders@[j]),
    ensures
        r.t[i].state.phase matches Phase::Merging(q)
            && uses(ids(), r.t[i].orders@[j], q)
            && latest_result(r.e.take(i), q) && green(ids(), r, i, q),
{
    induct(r, i);
    if i > 0 {
        induct(r, i - 1);
        prefix(r, i);
        answer(r, i);
        if let Phase::Merging(q) = r.t[i].state.phase {
            green_prefix(r, i, q);
        }
    }
}

pub proof fn right_result(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_right_result(model(), ids(), r, i),
{
    confirmed(r, i);
    let d = ids();
    let o = sent(r.t, i + 1);
    if r.t[i].state.phase is Done {
        let h = r.e[i - 3].order;
        induct(r, i - 3);
        prefix(r, i - 2);
        answer(r, i - 2);
        if let Phase::Merging(q) = r.t[i - 3].state.phase {
            sent_prefix(r.t, i - 2, i + 1);
            assert(uses(d, o[h.0 - 1], q));
            for_latest(r, i - 2, q);
            for_latest(r, i - 1, q);
            for_latest(r, i, q);
        }
    }
}

proof fn for_latest(r: Trace, i: int, q: OrderNo)
    requires history(model(), r), 0 < i < r.t.len(), latest(ids(), r, i - 1, q),
        !(r.t[i - 1].state.phase is Building), !(r.t[i - 1].state.phase is Repairing),
    ensures latest(ids(), r, i, q),
{
    induct(r, i - 1);
    answer(r, i);
    still_latest(r, i, q);
}

proof fn evidence(r: Trace, i: int, q: OrderNo, w: What)
    requires
        history(model(), r), 0 <= i < r.t.len(),
        seen(r.e.take(i)).contains((q, w)),
    ensures
        1 <= q.0 <= sent(r.t, i).len(),
        exists|j: int| 0 <= j < i && (#[trigger] r.e[j]).order == q && r.e[j].what == w
            && fits(model(), r.h, sent(r.t, i)[q.0 - 1], r.e[j]),
{
    let p = r.e.take(i);
    seen_iff(p, q, w);
    let j = choose|j: int| 0 <= j < p.len() && (#[trigger] p[j]).order == q && p[j].what == w;
    assert(p[j] == r.e[j]);
    every_edge(model(), r, j);
    sent_prefix(r.t, j + 1, i);
    assert(sent(r.t, j + 1)[q.0 - 1] == sent(r.t, i)[q.0 - 1]);
}

proof fn batch_orders(r: Trace, i: int, b: Batch)
    requires history(model(), r), 0 <= i < r.t.len(), live(ids(), r, i, b),
    ensures
        b.test is Some, b.second is Some,
        sent(r.t, i)[(b.test->0).0 - 1] == checks(b.of)[0],
        sent(r.t, i)[b.first.0 - 1] == checks(b.of)[1],
        sent(r.t, i)[(b.second->0).0 - 1] == checks(b.of)[2],
{
    let u = choose|u: int| 0 < u < i && #[trigger] batch(ids(), r, u, b);
    sent_prefix(r.t, u + 1, i);
    let n = sent(r.t, u).len() as int;
    let o = sent(r.t, u + 1);
    assert(o[n] == sent(r.t, i)[n]);
    assert(o[n + 1] == sent(r.t, i)[n + 1]);
    assert(o[n + 2] == sent(r.t, i)[n + 2]);
}

pub proof fn test_before_merge(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_test_before_merge(model(), ids(), r, i),
{
    let d = ids();
    let a = r.t[i].orders@;
    assert forall|j: int| 0 <= j < a.len() && job(#[trigger] a[j], d.merge)
        implies exists|b: Batch| #[trigger] live(d, r, i, b)
            && uses(d, a[j], b.of) && latest_result(r.e.take(i), b.of) && checked(model(), d, r, i, b) by {
        release_turn(r, i, j);
        if let Phase::Merging(q) = r.t[i].state.phase {
            let b = choose|b: Batch| b.of == q && #[trigger] live(d, r, i, b) && certified(b, r.e.take(i));
            batch_orders(r, i, b);
            evidence(r, i, b.test->0, What::Checked { of: q, passed: true });
            assert(checked(model(), d, r, i, b));
        }
    }
}

proof fn review_evidence(r: Trace, i: int, q: OrderNo, of: OrderNo, by: Who)
    requires
        history(model(), r), 0 <= i < r.t.len(),
        sent(r.t, i)[q.0 - 1] == checks(of)[1],
        seen(r.e.take(i)).contains((q, What::Reviewed { of, approved: true, by })),
    ensures
        approved(model(), ids(), r, i, of, q),
        (r.h.number)(who(model(), r.h, ids().review.1, (r.h.actor)(q))) == by,
{
    evidence(r, i, q, What::Reviewed { of, approved: true, by });
    let h = r.h;
    assert forall|j: int| 0 <= j < i && #[trigger] made(ids(), r, j)
        implies (h.actor)(r.e[j].order) != (h.actor)(q) by {
        every_edge(model(), r, j);
        assert(h.filled.contains(((h.actor)(r.e[j].order), ids().make.1)));
    }
}

pub proof fn independent_reviews(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_independent_reviews(model(), ids(), r, i),
{
    let d = ids();
    let m = model();
    let h = r.h;
    confirmed(r, i);
    let v = d.review.1;
    let a = r.t[i].orders@;
    let p = r.e.take(i);
    assert forall|j: int| 0 <= j < a.len() && release(d, #[trigger] a[j])
        implies exists|b: Batch| #[trigger] live(d, r, i, b) && uses(d, a[j], b.of)
            && latest_result(p, b.of) && certified(b, p) && approved(m, d, r, i, b.of, b.first)
            && b.second is Some && approved(m, d, r, i, b.of, b.second->0)
            && who(m, h, v, (h.actor)(b.first)) != who(m, h, v, (h.actor)(b.second->0)) by {
        release_turn(r, i, j);
        if let Phase::Merging(q) = r.t[i].state.phase {
            let b = choose|b: Batch| b.of == q && #[trigger] live(d, r, i, b) && certified(b, p);
            batch_orders(r, i, b);
            let (x, y) = reviewers(b, p);
            review_evidence(r, i, b.first, q, x);
            review_evidence(r, i, b.second->0, q, y);
        }
    }
}
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures single(out, phase, z, o)
))]
fn one(phase: Phase, z: Rounds, o: Order) -> Turn<State> {
    let mut orders = Vec::new();
    orders.push(o);
    Turn { state: State { phase, rounds: z }, orders }
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures initial(n, out)
))]
pub fn start(n: Needs) -> Turn<State> {
    one(Phase::Planning, rounds(3), Order::Work { step: Step(1), role: Role(1), after: Vec::new() })
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures ask(out, z, q)
))]
fn stuck(z: Rounds, q: OrderNo) -> Turn<State> {
    one(Phase::Asking, z, Order::Decide { step: Step(11), role: Role(4), of: q })
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures repair(out, z, q, after@)
))]
fn retry(z: Rounds, q: OrderNo, after: Vec<OrderNo>) -> Turn<State> {
    match try_round(z) {
        Some(r) => one(Phase::Repairing, r, Order::Work { step: Step(6), role: Role(2), after }),
        None => stuck(z, q),
    }
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures vote(out, z, q)
))]
fn decide(z: Rounds, q: OrderNo) -> Turn<State> {
    one(Phase::Deciding(q), z, Order::Decide { step: Step(7), role: Role(4), of: q })
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures merging(out, z, q)
))]
fn merge(z: Rounds, q: OrderNo) -> Turn<State> {
    let mut after = Vec::new();
    after.push(q);
    one(Phase::Merging(q), z, Order::Work { step: Step(8), role: Role(5), after })
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures stopped_turn(out), out.state.rounds == z
))]
fn stop(z: Rounds) -> Turn<State> {
    one(Phase::Stopped, z, Order::End { outcome: Outcome::Stopped, of: None })
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures e.order.0 <= 200 ==> inspect_work(out, z, e)
))]
fn inspect(z: Rounds, e: Event) -> Turn<State> {
    let q = e.order;
    if q.0 > 200 { return stop(z); }
    if let What::Worked { .. } = e.what {
        let b = Batch { of: q, test: Some(OrderNo(q.0 + 1)), first: OrderNo(q.0 + 2), second: Some(OrderNo(q.0 + 3)) };
        let mut orders = Vec::new();
        orders.push(Order::Check { step: Step(3), of: q });
        orders.push(Order::Review { step: Step(5), role: Role(3), of: q });
        orders.push(Order::Review { step: Step(5), role: Role(3), of: q });
        #[cfg(verus_only)]
        proof! {
            let v = Order::Review { step: Step(5), role: Role(3), of: q };
            assert(orders@ =~= seq![Order::Check { step: Step(3), of: q }, v, v]);
        }
        Turn { state: State { phase: Phase::Checking(begin(b)), rounds: z }, orders }
    } else { stuck(z, q) }
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures reacts(n, s, e, out)
))]
pub fn next(n: Needs, s: State, e: Event) -> Turn<State> {
    let z = s.rounds;
    let q = e.order;
    if q.0 > 200 || e.issued > 200 { return stop(z); }
    let mut after = Vec::new();
    match s.phase {
        Phase::Planning => if let What::Worked { .. } = e.what {
            after.push(q);
            one(Phase::Building, z, Order::Work { step: Step(2), role: Role(2), after })
        } else { stuck(z, q) },
        Phase::Building => inspect(z, e),
        Phase::Repairing => inspect(z, e),
        Phase::Checking(g) => {
            let x = record(g, &e);
            let b = g.b;
            if !settled(x) {
                return Turn { state: State { phase: Phase::Checking(x), rounds: z }, orders: Vec::new() };
            }
            if !opens(x) {
                if let (Some(test), Some(second)) = (b.test, b.second) {
                    after.push(b.of);
                    after.push(test);
                    after.push(b.first);
                    after.push(second);
                    #[cfg(verus_only)]
                    proof! { assert(after@ =~= findings(ids(), b)); }
                    return retry(z, b.of, after);
                }
                return stop(z);
            }
            if !n.values.is_empty() {
                if let Val::Flag(false) = n.values[0] {
                    return one(Phase::Weighing(b.of), z, Order::Check { step: Step(4), of: b.of });
                }
            }
            decide(z, b.of)
        },
        Phase::Weighing(k) => match e.what {
            What::Checked { passed: true, .. } => merge(z, k),
            _ => decide(z, k),
        },
        Phase::Deciding(k) => match e.what {
            What::Decided { choice: 2, .. } => merge(z, k),
            _ => stop(z),
        },
        Phase::Merging(_) => if let What::Worked { .. } = e.what {
            let b = Batch { of: q, test: Some(OrderNo(q.0 + 1)), first: OrderNo(q.0 + 2), second: None };
            one(Phase::Confirming(begin(b)), z, Order::Check { step: Step(9), of: q })
        } else { stuck(z, q) },
        Phase::Confirming(g) => {
            let h = g.b.of;
            after.push(h);
            match e.what {
                What::Checked { passed: true, .. } => one(Phase::Confirming(record(g, &e)), z,
                    Order::Review { step: Step(10), role: Role(6), of: h }),
                What::Checked { passed: false, .. } => {
                    after.push(q);
                    #[cfg(verus_only)]
                    proof! { assert(after@ =~= seq![h, q]); }
                    retry(z, h, after)
                },
                What::Reviewed { approved: true, .. } => one(Phase::Done, z, Order::End { outcome: Outcome::Done, of: Some(h) }),
                What::Reviewed { approved: false, .. } => if let Some(k) = g.b.test {
                    after.push(k);
                    after.push(q);
                    #[cfg(verus_only)]
                    proof! { assert(after@ =~= seq![h, k, q]); }
                    retry(z, h, after)
                } else { stop(z) },
                _ => stuck(z, h),
            }
        },
        _ => stop(z),
    }
}
