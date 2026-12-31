// Small test library with the types the adapter uses.
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy)]
pub struct OrderNo(pub u32);

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy)]
pub struct Who(pub u32);

#[cfg_attr(verus_only, verus_verify)]
pub enum Val { Number(i64), Flag(bool), Choice(u32), Hidden }

#[cfg_attr(verus_only, verus_verify)]
pub enum What {
    Worked { values: Vec<Val> },
    Checked { of: OrderNo, passed: bool },
    Reviewed { of: OrderNo, approved: bool, by: Who },
    Decided { choice: u32, by: Who },
    Failed,
}

#[cfg_attr(verus_only, verus_verify)]
pub struct Event {
    pub order: OrderNo,
    pub issued: u32,
    pub what: What,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy)]
pub struct Batch {
    pub of: OrderNo,
    pub test: Option<OrderNo>,
    pub first: OrderNo,
    pub second: Option<OrderNo>,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy)]
pub enum Mark { Pending, No, Pass, Yes(Who) }

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy)]
pub struct Gate {
    pub b: Batch,
    pub t: Mark,
    pub a: Mark,
    pub z: Mark,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy)]
pub struct Rounds { pub used: u32, pub limit: u32 }

#[cfg_attr(verus_only, verus_spec(r =>
    ensures r.used == 0, r.limit == limit
))]
pub fn rounds(limit: u32) -> Rounds {
    Rounds { used: 0, limit }
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone,Copy)]
pub struct Step(pub u32);

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone,Copy)]
pub struct Role(pub u32);

#[cfg_attr(verus_only, verus_verify)]
pub struct Needs { pub values: Vec<Val> }

#[cfg_attr(verus_only, verus_verify)]
pub enum Outcome { Done, Stopped }

#[cfg_attr(verus_only, verus_verify)]
pub enum Order {
    Work { step:Step, role:Role, after:Vec<OrderNo> },
    Check { step:Step, of:OrderNo },
    Review { step:Step, role:Role, of:OrderNo },
    Decide { step:Step, role:Role },
    End { outcome:Outcome, of:Option<OrderNo> },
}

#[cfg_attr(verus_only, verus_verify)]
pub struct Turn<S> {
    pub state:S,
    pub orders:Vec<Order>,
}
