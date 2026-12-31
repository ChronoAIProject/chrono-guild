#[cfg(verus_only)]
use vstd::prelude::*;
use crate::kit::*;
use crate::outline::*;
use crate::trace::*;

// promise one_order The first turn issues one order.
#[cfg(verus_only)]
verus! {
pub open spec fn initial(n: Needs, t: Turn<State>) -> bool {
    t.orders@.len() == 1 && t.state.phase is Building && draft(t)
}

pub open spec fn reacts(n: Needs, s: State, e: Event, t: Turn<State>) -> bool {
    t.orders@.len() == 1 && t.state.rounds == s.rounds && response(s, e, t)
}

pub proof fn one_order(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures r.t[0].orders@.len() == 1,
{}
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures initial(n, out)
))]
pub fn start(n: Needs) -> Turn<State> {
    let mut orders = Vec::new();
    orders.push(Order::Work { step: Step(1), role: Role(1), after: Vec::new() });
    Turn { state: State { phase: Phase::Building, rounds: rounds(0) }, orders }
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures reacts(n, s, e, out)
))]
pub fn next(n: Needs, s: State, e: Event) -> Turn<State> {
    let mut orders = Vec::new();
    let phase = match (s.phase, e.what) {
        (Phase::Building, What::Worked { .. }) => {
            orders.push(Order::Review { step: Step(2), role: Role(2), of: e.order });
            Phase::Checking(Gate {
                b: Batch { of: e.order, test: None, first: OrderNo(2), second: None },
                t: Mark::Pending, a: Mark::Pending, z: Mark::Pending,
            })
        }
        (Phase::Checking(g), What::Reviewed { approved: true, .. }) => {
            orders.push(Order::End { outcome: Outcome::Done, of: Some(g.b.of) });
            Phase::Done
        }
        _ => {
            orders.push(Order::End { outcome: Outcome::Stopped, of: None });
            Phase::Stopped
        }
    };
    Turn { state: State { phase, rounds: s.rounds }, orders }
}

#[cfg(verus_only)]
verus! {
pub open spec fn draft(t: Turn<State>) -> bool {
    t.orders@[0] matches Order::Work { step, role, after }
        && step == Step(1) && role == Role(1) && after@.len() == 0
}

pub open spec fn response(s: State, e: Event, t: Turn<State>) -> bool {
    let o = t.orders@[0];
    match (s.phase, e.what) {
        (Phase::Building, What::Worked { .. }) => {
            &&& o == Order::Review { step: Step(2), role: Role(2), of: e.order }
            &&& t.state.phase matches Phase::Checking(g) && g.b.of == e.order
        },
        (Phase::Checking(g), What::Reviewed { approved: true, .. }) => {
            &&& o == Order::End { outcome: Outcome::Done, of: Some(g.b.of) }
            &&& t.state.phase is Done
        },
        _ => stopped_turn(t),
    }
}
}

#[cfg(verus_only)]
verus! {
pub proof fn outline(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_outline(model(), ids(), r, i),
{
    reveal_with_fuel(sent, 4);
    if i > 0 {
        every_edge(model(), r, 0);
        assert(r.e[0].order == OrderNo(1));
    }
    if i > 1 {
        every_edge(model(), r, 1);
        once(model(), r, 0, 1);
        assert(r.e[1].order == OrderNo(2));
    }
    if i > 2 {
        every_edge(model(), r, 2);
        once(model(), r, 0, 2);
        once(model(), r, 1, 2);
        assert(false);
    }
    assert(i == 0 || i == 1 || i == 2);
    if i > 0 {
        assert(r.e.take(i)[0] == r.e[0]);
    }
    if i == 2 {
        assert(r.e.take(i)[1] == r.e[1]);
    }
}
}
