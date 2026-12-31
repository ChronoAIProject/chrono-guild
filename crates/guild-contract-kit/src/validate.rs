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
	Escalate(Role),
}

#[cfg_attr(verus_only, verus_verify)]
pub struct Limits {
	pub steps: u32,
	pub at_once: u32,
}

/// The authenticated principal under the role's actor or owner policy.
#[cfg_attr(verus_only, verus_verify)]
pub struct Identity {
	pub by: Who,
	pub member: bool,
	pub human: bool,
	pub person: bool,
}

/// Facts from the pinned step, assignments and immutable results, independent
/// of the candidate answer. The host supplies the variant of the issued order.
#[cfg_attr(verus_only, verus_verify)]
pub enum AnswerFacts {
	Work { member: bool, output_valid: bool },
	Check { command: u32, ran: u32, bound: u64, runner: u64, exit: i32, same_result: bool },
	Review { identity: Identity, same_result: bool, excluded: Vec<Who> },
	Decide { identity: Identity, same_result: bool, options: u32 },
	Escalate { identity: Identity, same_result: bool, options: u32 },
}

#[cfg(verus_only)]
verus! {
use crate::trace::{Model, Facts, answers, who, pending};

pub open spec fn projects_identity(m: Model, h: Facts, r: Role, a: int, id: Identity) -> bool {
	let key = who(m, h, r, a);
	&&& id.by == (h.number)(key) && (h.key)(id.by) == key
	&&& id.member == h.filled.contains((a, r))
	&&& id.human == (m.human)(r)
	&&& id.person == h.people.contains(a)
}

// These are the inputs that only the host can supply. Neither the module
// nor the candidate event is a source for the expected principal or target.
pub open spec fn projects(m: Model, h: Facts, o: Order, e: Event, f: AnswerFacts) -> bool {
	let q = e.order;
	let a = (h.actor)(q);
	match (o, f) {
		(Order::Work { step, role, .. }, AnswerFacts::Work { member, output_valid }) => {
			&&& member == h.filled.contains((a, role))
			&&& e.what matches What::Worked { values } ==> output_valid == (m.output)(step, values@)
		},
		(Order::Check { step, of }, AnswerFacts::Check { command, ran, bound, runner, exit, same_result }) => {
			&&& command == (m.command)(step) && ran == (h.ran)(q)
			&&& bound == (h.bound)(command) && runner == a && exit == (h.exit)(q)
			&&& same_result == ((h.target)(q) == (h.result)(of))
		},
		(Order::Review { role, of, .. }, AnswerFacts::Review { identity, same_result, excluded }) => {
			&&& projects_identity(m, h, role, a, identity)
			&&& same_result == ((h.target)(q) == (h.result)(of))
			&&& excluded@.contains(identity.by) <==> exists|p: int, r: Role|
				#[trigger] h.filled.contains((p, r)) && (m.excludes)(role, r)
				&& who(m, h, role, p) == who(m, h, role, a)
		},
		(Order::Decide { step, role, of }, AnswerFacts::Decide { identity, same_result, options }
			| AnswerFacts::Escalate { identity, same_result, options }) => {
			&&& (f is Escalate) == ((m.release_choice)(step) == 0)
			&&& projects_identity(m, h, role, a, identity)
			&&& same_result == ((h.target)(q) == (h.result)(of))
			&&& forall|c: u32| #[trigger] (m.choice)(step, c) == (1 <= c <= options)
		},
		_ => false,
	}
}

pub open spec fn latest_work(p: Seq<Event>, of: OrderNo) -> bool {
	recent(p, of, false)
}

// Only a stop-only question can cite a failed order. A later successful
// work answer invalidates that reference too.
pub open spec fn recent(p: Seq<Event>, of: OrderNo, failure: bool) -> bool {
	exists|j: int| 0 <= j < p.len() && (#[trigger] p[j]).order == of && (p[j].what is Worked || (failure && p[j].what is Failed))
		&& forall|k: int| j < k < p.len() ==> !((#[trigger] p[k]).what is Worked)
}
}

#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok == recent(events@, of, failure)
))]
fn is_latest(events: &[Event], of: OrderNo, failure: bool) -> bool {
	let mut i = events.len();
	#[cfg_attr(verus_only, verus_spec(
		invariant i <= events.len(),
			forall|j: int| i <= j < events.len() ==> !((#[trigger] events@[j]).what is Worked)
				&& !(failure && events@[j].order == of && events@[j].what is Failed),
		decreases i,
	))]
	while i > 0 {
		i -= 1;
		if failure && events[i].order.0 == of.0 && matches!(events[i].what, What::Failed) {
			#[cfg(verus_only)]
			proof! { assert(recent(events@, of, failure)); }
			return true;
		}
		if matches!(events[i].what, What::Worked { .. }) {
			#[cfg(verus_only)]
			proof! {
				assert forall|j: int| 0 <= j < events.len() && (#[trigger] events@[j]).what is Worked
					&& (forall|k: int| j < k < events.len() ==> !((#[trigger] events@[k]).what is Worked))
					implies j == i by {}
			}
			return events[i].order.0 == of.0;
		}
	}
	false
}

#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok == (id.by == by && id.member && (!id.human || id.person))
))]
fn identifies(id: &Identity, by: Who) -> bool {
	id.by.0 == by.0 && id.member && (!id.human || id.person)
}

#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok == excluded@.contains(by)
))]
fn conflicts(excluded: &[Who], by: Who) -> bool {
	let mut i = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant i <= excluded.len(), forall|j: int| 0 <= j < i ==> #[trigger] excluded@[j] != by,
		decreases excluded.len() - i,
	))]
	while i < excluded.len() {
		if excluded[i].0 == by.0 {
			return true;
		}
		i += 1;
	}
	false
}

/// Call before next, with the orders and events accepted before this answer.
/// For every model with these host facts the result is exactly its edge rule.
#[cfg_attr(verus_only, verus_spec(ok =>
	ensures
		ok ==> event.issued == orders.len() && pending(orders@, events@, event.order.0 as int),
		forall|m: Model, h: Facts|
			(1 <= event.order.0 <= orders.len() ==>
				#[trigger] projects(m, h, orders@[event.order.0 - 1], *event, *facts))
			==> ok == answers(m, h, orders@, events@, *event),
))]
pub fn check_answer(orders: &[Order], events: &[Event], event: &Event, facts: &AnswerFacts) -> bool {
	if event.issued as usize != orders.len() || !is_pending(orders, events, event.order) {
		return false;
	}
	let order = &orders[event.order.0 as usize - 1];
	match (order, facts, &event.what) {
		(
			Order::Decide { of, .. },
			AnswerFacts::Decide { identity, same_result, options }
			| AnswerFacts::Escalate { identity, same_result, options },
			what,
		) => {
			let escalation = matches!(facts, AnswerFacts::Escalate { .. });
			*same_result
				&& (!escalation || (identity.human && identity.person))
				&& is_latest(events, *of, escalation)
				&& match what {
					What::Failed => true,
					What::Decided { by, choice } => identifies(identity, *by) && *choice > 0 && *choice <= *options,
					_ => false,
				}
		}
		(Order::Work { .. }, AnswerFacts::Work { .. }, What::Failed)
		| (Order::Check { .. }, AnswerFacts::Check { .. }, What::Failed)
		| (Order::Review { .. }, AnswerFacts::Review { .. }, What::Failed) => true,
		(Order::Work { .. }, AnswerFacts::Work { member, output_valid }, What::Worked { .. }) => {
			*member && *output_valid
		}
		(
			Order::Check { of, .. },
			AnswerFacts::Check { command, ran, bound, runner, exit, same_result },
			What::Checked { of: subject, passed },
		) => of.0 == subject.0 && (!*passed || (*ran == *command && *bound == *runner && *exit == 0 && *same_result)),
		(
			Order::Review { of, .. },
			AnswerFacts::Review { identity, same_result, excluded },
			What::Reviewed { of: subject, approved, by },
		) => {
			of.0 == subject.0
				&& identifies(identity, *by)
				&& (!*approved || (*same_result && !conflicts(excluded, *by)))
		}
		_ => false,
	}
}

#[cfg(verus_only)]
verus! {
pub open spec fn answered(events: Seq<Event>, q: OrderNo, work: bool) -> bool {
	exists|i: int| 0 <= i < events.len() && (#[trigger] events[i]).order == q
		&& (!work || events[i].what is Worked)
}

pub open spec fn listed(steps: Seq<StepRule>, here: Seq<u32>, s: Step, rule: StepRule) -> bool {
	1 <= s.0 <= steps.len() && steps[s.0 - 1] == rule && here.contains(s.0)
}

pub open spec fn permitted(allow: spec_fn(Step, StepRule) -> bool, events: Seq<Event>, o: Order) -> bool {
	match o {
		Order::Work { step, role, after } => role.0 != 0 && allow(step, StepRule::Work(role))
			&& forall|i: int| 0 <= i < after.len() ==> answered(events, #[trigger] after@[i], false),
		Order::Check { step, of } => allow(step, StepRule::Check) && answered(events, of, true),
		Order::Review { step, role, of } => role.0 != 0 && allow(step, StepRule::Review(role)) && answered(events, of, true),
		Order::Decide { step, role, of } => role.0 != 0 && (
			(allow(step, StepRule::Decide(role)) && latest_work(events, of))
			|| (allow(step, StepRule::Escalate(role)) && recent(events, of, true))),
		Order::End { outcome: Outcome::Done, of: Some(q) } => latest_work(events, q),
		Order::End { outcome: Outcome::Stopped, of: None } => true,
		_ => false,
	}
}

pub open spec fn valid_order(steps: Seq<StepRule>, here: Seq<u32>, events: Seq<Event>, o: Order) -> bool {
	permitted(|s: Step, r: StepRule| listed(steps, here, s, r), events, o)
}

pub open spec fn frozen(o: Seq<Order>, p: Seq<Event>) -> bool {
	forall|j: int| #[trigger] pending(o, p, j) ==> (o[j - 1] matches Order::Decide { of, .. } ==> {
		&&& recent(p, of, true)
		&&& forall|k: int| #[trigger] pending(o, p, k) ==> k == j
	})
}

// A person can refuse immediately. There is no other answer to wait for
// and no other delivery that could change the subject.
pub proof fn only_decision(m: Model, h: Facts, o: Seq<Order>, p: Seq<Event>, e: Event, j: int)
	requires frozen(o, p), pending(o, p, j), o[j - 1] is Decide, answers(m, h, o, p, e),
	ensures e.order.0 == j, forall|k: int| !#[trigger] pending(o, p.push(e), k),
{
	assert forall|k: int| !#[trigger] pending(o, p.push(e), k) by {
		if pending(o, p.push(e), k) {
			assert forall|a: int| 0 <= a < p.len() implies (#[trigger] p[a]).order.0 != k by {
				assert(p.push(e)[a] == p[a]);
			}
			assert(pending(o, p, k));
			assert(p.push(e)[p.len() as int].order.0 != k);
		}
	}
}

pub proof fn keep_subject(p: Seq<Event>, e: Event, of: OrderNo, failure: bool)
	requires recent(p, of, failure), !(e.what is Worked),
	ensures recent(p.push(e), of, failure),
{
	let a = choose|a: int| 0 <= a < p.len() && (#[trigger] p[a]).order == of && (p[a].what is Worked || (failure && p[a].what is Failed))
		&& forall|k: int| a < k < p.len() ==> !((#[trigger] p[k]).what is Worked);
	assert(p.push(e)[a] == p[a]);
	assert forall|k: int| a < k < p.push(e).len() implies !((#[trigger] p.push(e)[k]).what is Worked) by {
		if k < p.len() { assert(p.push(e)[k] == p[k]); }
	}
}

pub open spec fn received(m: Model, h: Facts, o: Seq<Order>, p: Seq<Event>) -> bool {
	forall|i: int| 0 <= i < p.len() ==> {
		let e = #[trigger] p[i];
		&&& e.issued <= o.len()
		&&& answers(m, h, o.take(e.issued as int), p.take(i), e)
	}
}

pub open spec fn valid_batch(allow: spec_fn(Step, StepRule) -> bool, steps: u32, at_once: u32,
	orders: Seq<Order>, events: Seq<Event>, new: Seq<Order>) -> bool {
	let open = orders.len() - events.len();
	&&& orders.len() + new.len() <= steps
	&&& open >= 0 && 0 < open + new.len() <= at_once
	&&& orders.len() == 0 || !(orders.last() is End)
	&&& frozen(orders + new, events)
	&&& forall|j: int| 0 <= j < new.len() ==>
		permitted(allow, events, #[trigger] new[j])
		&& (new[j] is End ==> new.len() == 1 && open == 0)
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
	ensures ok == (forall|j: int| 0 <= j < after.len() ==> answered(events@, #[trigger] after@[j], false))
))]
fn dependencies(events: &[Event], after: &[OrderNo]) -> bool {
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
	true
}

#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok == valid_order(steps@, here@, events@, *o)
))]
fn check_order(steps: &[StepRule], here: &[u32], events: &[Event], o: &Order) -> bool {
	let (step, rule) = match o {
		Order::Work { step, role, after } => {
			if !dependencies(events, after) {
				return false;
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
			let n = step.0 as usize;
			if n == 0 || n > steps.len() {
				return false;
			}
			let escalation = matches!(steps[n - 1], StepRule::Escalate(_));
			if !is_latest(events, *of, escalation) {
				return false;
			}
			(*step, if escalation { StepRule::Escalate(*role) } else { StepRule::Decide(*role) })
		}
		Order::End { outcome: Outcome::Done, of: Some(q) } => return is_latest(events, *q, false),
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
		| (StepRule::Escalate(x), StepRule::Escalate(y))
		| (StepRule::Decide(x), StepRule::Decide(y)) => x.0 == y.0 && x.0 != 0,
		(StepRule::Check, StepRule::Check) => true,
		_ => false,
	}
}

#[cfg_attr(verus_only, verus_spec(ok =>
	requires orders.len() + new.len() <= u32::MAX,
	ensures ok == frozen(orders@ + new@, events@)
))]
fn freeze(orders: &[Order], events: &[Event], new: &[Order]) -> bool {
	let mut any = false;
	let mut decision = false;
	let mut i = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			i <= orders.len() + new.len(),
			orders.len() + new.len() <= u32::MAX,
			({ let o = orders@ + new@;
				&&& !any <==> forall|q: int| q <= i ==> !#[trigger] pending(o, events@, q)
				&&& !decision <==> forall|q: int| q <= i && #[trigger] pending(o, events@, q) ==> !(o[q-1] is Decide)
				&&& forall|q: int| q <= i && #[trigger] pending(o, events@, q)
					==> (o[q-1] matches Order::Decide { of, .. } ==> recent(events@, of, true)
						&& forall|k: int| k <= i && #[trigger] pending(o, events@, k) ==> k == q)
			}),
		decreases orders.len() + new.len() - i,
	))]
	while i < orders.len() + new.len() {
		let o = if i < orders.len() { &orders[i] } else { &new[i - orders.len()] };
		i += 1;
		let answered_already = has_answer(events, OrderNo(i as u32), false);
		#[cfg(verus_only)]
		proof! {
			let all = orders@ + new@;
			assert(all[i - 1] == *o);
			assert(pending(all, events@, i as int) == (!answered_already && !(*o is End)));
		}
		if matches!(o, Order::End { .. }) || answered_already {
			continue;
		}
		if decision {
			return false;
		}
		if let Order::Decide { of, .. } = o {
			if any || !is_latest(events, *of, true) {
				return false;
			}
			decision = true;
		}
		any = true;
	}
	true
}

/// Validate a new batch against the pinned outline and the already accepted
/// prefix. The caller checks state transitions and authenticates each event.
#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok ==> valid_batch(|s: Step, r: StepRule| listed(steps@, here@, s, r),
		limits.steps, limits.at_once, orders@, events@, new@),
		forall|m: Model, h: Facts| #[trigger] received(m, h, orders@, events@)
			&& valid_batch(|s: Step, r: StepRule| listed(steps@, here@, s, r),
				limits.steps, limits.at_once, orders@, events@, new@) ==> ok,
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
		#[cfg(verus_only)]
		proof! {
			let p = events@;
			let o = orders@;
			let e = p[i as int];
			assert forall|m: Model, h: Facts| #[trigger] received(m, h, o, p) implies {
				&&& q.0 <= e.issued <= o.len()
				&&& pending(o, p.take(i as int), q.0 as int)
				&&& crate::trace::fits(m, h, o[q.0 - 1], e)
			} by {
				assert(answers(m, h, o.take(e.issued as int), p.take(i as int), e));
				assert(o.take(e.issued as int)[q.0 - 1] == o[q.0 - 1]);
			}
			assert(events@.subrange(0, i as int) =~= p.take(i as int));
		}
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
	if open + new.len() == 0 || open + new.len() > limits.at_once as usize || !freeze(orders, events, new) {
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
		#[cfg(verus_only)]
		proof! {
			let allow = |s: Step, r: StepRule| listed(steps@, here@, s, r);
			assert(valid_batch(allow, limits.steps, limits.at_once, orders@, events@, new@)
				==> valid_order(steps@, here@, events@, new@[j as int]));
		}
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
