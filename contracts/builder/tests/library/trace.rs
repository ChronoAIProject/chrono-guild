#[cfg(verus_only)]
use vstd::prelude::*;
use crate::kit::*;

use crate::outline::*;

#[cfg(verus_only)]
verus! {

pub struct Model {
    pub valid:spec_fn(Needs)->bool,
    pub output:spec_fn(Step,Seq<Val>)->bool,
    pub command:spec_fn(Step)->u32,
    pub owners:spec_fn(Role)->bool,
    pub excludes:spec_fn(Role,Role)->bool,
    pub human:spec_fn(Role)->bool,
    pub choice:spec_fn(Step,u32)->bool,
    pub initial:spec_fn(Needs,Turn<State>)->bool,
    pub reacts:spec_fn(Needs,State,Event,Turn<State>)->bool,
}

pub struct Trace {
    pub n: Needs,
    pub t: Seq<Turn<State>>,
}

pub open spec fn history(m: Model, r: Trace) -> bool {
    &&& (m.valid)(r.n)
    &&& r.t.len() >= 1
    &&& (m.initial)(r.n, r.t[0])
}

pub proof fn first(m: Model, r: Trace)
    requires history(m, r),
    ensures (m.initial)(r.n, r.t[0]),
{}
}
