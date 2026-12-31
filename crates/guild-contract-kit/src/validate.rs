#[cfg(verus_only)]
use vstd::prelude::*;

use crate::{kit::*, trace::is_pending};

/// A host projects the outline into these entries, indexed from step one.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepRule {
	Work(Role),
	Check,
	Review(Role),
	Decide(Role),
}

#[cfg_attr(verus_only, verus_verify)]
pub struct Limits {
	pub steps: u32,
	pub at_once: u32,
}

#[cfg(verus_only)]
verus! {
use crate::trace::pending;

pub open spec fn answered(events: Seq<Event>, q: OrderNo, work: bool) -> bool {
	exists|i: int| 0 <= i < events.len() && (#[trigger] events[i]).order == q
		&& (!work || events[i].what is Worked)
}

pub open spec fn listed(steps: Seq<StepRule>, here: Seq<u32>, s: Step, rule: StepRule) -> bool {
	1 <= s.0 <= steps.len() && steps[s.0 - 1] == rule && here.contains(s.0)
}

pub open spec fn valid_order(steps: Seq<StepRule>, here: Seq<u32>, events: Seq<Event>, o: Order) -> bool {
	match o {
		Order::Work { step, role, after } => listed(steps, here, step, StepRule::Work(role))
			&& forall|i: int| 0 <= i < after.len() ==> answered(events, #[trigger] after@[i], false),
		Order::Check { step, of } => listed(steps, here, step, StepRule::Check) && answered(events, of, true),
		Order::Review { step, role, of } => listed(steps, here, step, StepRule::Review(role)) && answered(events, of, true),
		Order::Decide { step, role, of } => listed(steps, here, step, StepRule::Decide(role)) && answered(events, of, true)
			&& forall|i: int, j: int| 0 <= i < j < events.len() && (#[trigger] events[i]).order == of
				==> !((#[trigger] events[j]).what is Worked),
		Order::End { outcome: Outcome::Done, of: Some(q) } => answered(events, q, true),
		Order::End { outcome: Outcome::Stopped, of: None } => true,
		_ => false,
	}
}
}

#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok == answered(events@, q, work)
))]
fn has_answer(events: &[Event], q: OrderNo, work: bool) -> bool {
	let mut i = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant i <= events.len(),
			forall|j: int| 0 <= j < i && (#[trigger] events@[j]).order == q ==> work && !(events@[j].what is Worked),
		decreases events.len() - i,
	))]
	while i < events.len() {
		if events[i].order.0 == q.0 && (!work || matches!(events[i].what, What::Worked { .. })) {
			return true;
		}
		i += 1;
	}
	false
}

#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok == here@.contains(s.0)
))]
fn in_phase(here: &[u32], s: Step) -> bool {
	let mut i = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant i <= here.len(), forall|j: int| 0 <= j < i ==> #[trigger] here@[j] != s.0,
		decreases here.len() - i,
	))]
	while i < here.len() {
		if here[i] == s.0 {
			return true;
		}
		i += 1;
	}
	false
}

#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok ==> valid_order(steps@, here@, events@, *o)
))]
fn check_order(steps: &[StepRule], here: &[u32], events: &[Event], o: &Order) -> bool {
	let (step, rule) = match o {
		Order::Work { step, role, after } => {
			let mut i = 0;
			#[cfg_attr(verus_only, verus_spec(
				invariant i <= after.len(),
					forall|j: int| 0 <= j < i ==> answered(events@, #[trigger] after@[j], false),
				decreases after.len() - i,
			))]
			while i < after.len() {
				if !has_answer(events, after[i], false) {
					return false;
				}
				i += 1;
			}
			(*step, StepRule::Work(*role))
		}
		Order::Check { step, of } => {
			if !has_answer(events, *of, true) {
				return false;
			}
			(*step, StepRule::Check)
		}
		Order::Review { step, role, of } => {
			if !has_answer(events, *of, true) {
				return false;
			}
			(*step, StepRule::Review(*role))
		}
		Order::Decide { step, role, of } => {
			let mut found = false;
			let mut i = 0;
			#[cfg_attr(verus_only, verus_spec(
				invariant i <= events.len(),
					found ==> answered(events@, *of, true),
					forall|k: int| 0 <= k < i && (#[trigger] events@[k]).order == *of ==> found,
					forall|k: int, j: int| 0 <= k < j < i && (#[trigger] events@[k]).order == *of
						==> !((#[trigger] events@[j]).what is Worked),
				decreases events.len() - i,
			))]
			while i < events.len() {
				if found && matches!(events[i].what, What::Worked { .. }) {
					return false;
				}
				if events[i].order.0 == of.0 {
					if !matches!(events[i].what, What::Worked { .. }) {
						return false;
					}
					found = true;
				}
				i += 1;
			}
			if !found {
				return false;
			}
			(*step, StepRule::Decide(*role))
		}
		Order::End { outcome: Outcome::Done, of: Some(q) } => return has_answer(events, *q, true),
		Order::End { outcome: Outcome::Stopped, of: None } => return true,
		_ => return false,
	};
	let n = step.0 as usize;
	if n == 0 || n > steps.len() || !in_phase(here, step) {
		return false;
	}
	match (steps[n - 1], rule) {
		(StepRule::Work(x), StepRule::Work(y))
		| (StepRule::Review(x), StepRule::Review(y))
		| (StepRule::Decide(x), StepRule::Decide(y)) => x.0 == y.0 && x.0 != 0,
		(StepRule::Check, StepRule::Check) => true,
		_ => false,
	}
}

/// Validate a new batch against the pinned outline and the already accepted
/// prefix. The caller checks state transitions and authenticates each event.
#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok ==> {
		&&& orders.len() + new.len() <= limits.steps
		&&& orders.len() - events.len() + new.len() <= limits.at_once
		&&& forall|j: int| 0 <= j < new.len() ==>
			valid_order(steps@, here@, events@, #[trigger] new@[j])
			&& (new@[j] is End ==> new.len() == 1 && orders.len() == events.len())
	}
))]
pub fn check_turn(
	steps: &[StepRule],
	here: &[u32],
	limits: Limits,
	orders: &[Order],
	events: &[Event],
	new: &[Order],
) -> bool {
	if orders.len() > limits.steps as usize
		|| new.len() > limits.steps as usize - orders.len()
		|| matches!(orders.last(), Some(Order::End { .. }))
	{
		return false;
	}
	let mut i = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant i <= events.len(), i <= orders.len(),
		decreases events.len() - i,
	))]
	while i < events.len() {
		let q = events[i].order;
		if i == orders.len()
			|| q.0 > events[i].issued
			|| events[i].issued as usize > orders.len()
			|| !is_pending(orders, &events[..i], q)
		{
			return false;
		}
		match (&orders[q.0 as usize - 1], &events[i].what) {
			(Order::Work { .. }, What::Worked { .. }) | (_, What::Failed) => (),
			(Order::Check { of, .. }, What::Checked { of: other, .. })
			| (Order::Review { of, .. }, What::Reviewed { of: other, .. }) => {
				if of.0 != other.0 {
					return false;
				}
			}
			(Order::Decide { .. }, What::Decided { .. }) => (),
			_ => return false,
		}
		i += 1;
	}
	let open = orders.len() - events.len();
	if open + new.len() == 0 || open + new.len() > limits.at_once as usize {
		return false;
	}
	let mut j = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant j <= new.len(), open == orders.len() - events.len(),
			forall|k: int| 0 <= k < j ==>
				valid_order(steps@, here@, events@, #[trigger] new@[k])
				&& (new@[k] is End ==> new.len() == 1 && orders.len() == events.len()),
		decreases new.len() - j,
	))]
	while j < new.len() {
		if matches!(new[j], Order::End { .. }) && (new.len() != 1 || open != 0) {
			return false;
		}
		if !check_order(steps, here, events, &new[j]) {
			return false;
		}
		j += 1;
	}
	true
}
