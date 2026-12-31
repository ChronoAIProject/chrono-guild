#[cfg(verus_only)]
use vstd::prelude::*;
use crate::kit::*;
use crate::outline::*;
use crate::trace::*;

// promise start_order
#[cfg(verus_only)]
verus! {
pub open spec fn initial(n: Needs, t: Turn<State>) -> bool {
    let a = t.orders@;
    &&& a.len() == 1
    &&& t.state.phase == Phase::Building
    &&& a[0] matches Order::Work { step, role, after }
        && step == Step(1) && role == Role(1) && after@.len() == 0
}

pub open spec fn reacts(n: Needs, s: State, e: Event, t: Turn<State>) -> bool {
    let a = t.orders@;
    &&& a.len() == 1
    &&& if ids().code && s.phase == Phase::Building && e.what is Worked {
        &&& t.state.phase is Building
        &&& a[0] matches Order::Work { step, role, after }
            && step == Step(2) && role == Role(1) && after@ == seq![e.order]
    } else {
        stopped_turn(t)
    }
}

pub proof fn start_order(r: Trace, i: int)
    requires history(model(), r), 0 <= i < r.t.len(),
    ensures claim_start_order(model(), ids(), r, i),
{
    if i > 0 {
        every_edge(model(), r, i - 1);
        if i > 1 {
            every_edge(model(), r, i - 2);
        }
    }
}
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
    if false {
        if let Phase::Building = s.phase {
            if let What::Worked { .. } = e.what {
                let mut after = Vec::new();
                after.push(e.order);
                orders.push(Order::Work { step: Step(2), role: Role(1), after });
                return Turn { state: State { phase: Phase::Building, rounds: s.rounds }, orders };
            }
        }
    }
    orders.push(Order::End { outcome: Outcome::Stopped, of: None });
    Turn { state: State { phase: Phase::Stopped, rounds: s.rounds }, orders }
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
