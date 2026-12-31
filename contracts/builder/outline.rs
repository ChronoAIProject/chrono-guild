#[cfg(verus_only)]
use vstd::prelude::*;
use crate::kit::*;
use crate::{contract, trace::*};

#[cfg_attr(verus_only, verus_verify)]
pub enum Phase {
@phases@
}

#[cfg_attr(verus_only, verus_verify)]
pub struct State {
	pub phase: Phase,
	pub rounds: Rounds,
}

#[cfg(verus_only)]
verus! {
@tables@

pub open spec fn model() -> Model {
	Model {
		phase_number: |p: Phase| phase_number(p),
		follows: |p: u32, q: u32| follows(p, q),
		in_state: |p: u32, s: Step| in_state(p, s),
		declared: |s: Step, k: u32, r: Role| declared(s, k, r),
		limits: limits(),
		release_choice: |s: Step| release_choice(s),
		valid: |n: Needs| valid(n),
		output: |s: Step, v: Seq<Val>| output(s, v),
		command: |s: Step| command(s),
		owners: |r: Role| owners(r),
		excludes: |r: Role, t: Role| excludes(r, t),
		human: |r: Role| human(r),
		choice: |s: Step, c: u32| choice(s, c),
		initial: |n: Needs, t: Turn<State>| contract::initial(n, t),
		reacts: |n: Needs, s: State, e: Event, t: Turn<State>| contract::reacts(n, s, e, t),
	}
}
}

// The adapter calls only these wrappers. Verus must derive their
// postconditions from the two executable functions in contract.rs.
#[cfg_attr(verus_only, verus_spec(out =>
	ensures (model().initial)(n, out)
))]
pub fn start(n: Needs) -> Turn<State> {
	contract::start(n)
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures (model().reacts)(n, s, e, out)
))]
pub fn next(n: Needs, s: State, e: Event) -> Turn<State> {
	contract::next(n, s, e)
}
