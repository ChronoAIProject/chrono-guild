// Concrete witnesses for the library statements. All vectors are built by
// ordinary Rust so a contradictory shape cannot discharge the tests.
#[cfg(verus_only)]
use vstd::prelude::*;
use crate::kit::*;
use crate::trace::*;

#[cfg(verus_only)]
verus! {
use crate::outline::{Phase, State};

spec fn ids(code: bool) -> Ids {
	Ids {
		confirm: false, conditional: false, repairs: if code { 3u32 } else { 2u32 },
		ask_before_merge: 0, safe: Step(0), deployed: Step(0), tester: (Step(0), Role(0)),
		code, plan: (Step(1), Role(1)), make: (Step(2), Role(1)), fix: (Step(3), Role(1)),
		merge: (Step(4), Role(4)), test: Step(5), review: (Step(6), Role(2)),
		vote: (Step(7), Role(3)), ask: (Step(8), Role(3)), yes: 2,
	}
}

spec fn model() -> Model {
	Model {
		phase_number: |p: Phase| match p { Phase::Planning => 1u32, Phase::Building => 2u32, _ => 3u32 },
		follows: |p: u32, q: u32| (p == 1 && q == 2) || (p == 2 && q == 3),
		in_state: |p: u32, s: Step| p == s.0 && p <= 2,
		declared: |s: Step, k: u32, r: Role| k == 1 && r == Role(1),
		limits: (20u32, 3u32, 1u32),
		release_choice: |s: Step| if s == Step(7) { 2u32 } else { 0u32 },
		valid: |n: Needs| n.values.len() == 0,
		output: |s: Step, v: Seq<Val>| v.len() == 0,
		command: |s: Step| 1u32,
		owners: |r: Role| false,
		excludes: |r: Role, w: Role| r == Role(2) && w == Role(1),
		human: |r: Role| r == Role(3),
		choice: |s: Step, c: u32| c == 1 || c == 2,
		initial: |n: Needs, t: Turn<State>| true,
		reacts: |n: Needs, s: State, e: Event, t: Turn<State>| true,
	}
}

spec fn without_exclusions() -> Model {
	Model { excludes: |r: Role, w: Role| false, ..model() }
}

spec fn facts() -> Facts {
	Facts {
		actor: |q: OrderNo| q.0 as int,
		owner: |a: int| a,
		filled: set![
			(1int, Role(1)), (1int, Role(2)), (2int, Role(2)), (3int, Role(2)),
			(4int, Role(2)), (3int, Role(3)), (5int, Role(3)), (6int, Role(4))
		],
		people: set![3int, 5int],
		number: |p: Principal| match p { Principal::Actor(a) => Who(a as u32), _ => Who(0) },
		key: |w: Who| Principal::Actor(w.0 as int),
		result: |q: OrderNo| q.0 as int,
		target: |q: OrderNo| 1int,
		ran: |q: OrderNo| 1u32,
		bound: |c: u32| 2int,
		exit: |q: OrderNo| 0int,
	}
}

spec fn turn(phase: Phase, limit: u32, orders: Vec<Order>) -> Turn<State> {
	Turn { state: State { phase, rounds: Rounds { used: 0, limit } }, orders }
}

proof fn first_turn(code: bool, values: Vec<Val>, jobs: Vec<Order>, empty: Vec<Order>)
	requires
		values@.len() == 0, empty@.len() == 0, jobs@.len() == 1,
		jobs@[0] matches Order::Work { step, role, after } && step == (if code { Step(1) } else { Step(2) })
			&& role == Role(1) && after@.len() == 0,
{
	let d = ids(code);
	let m = model();
	let cap = if code { 3u32 } else { 2u32 };
	let phase = if code { Phase::Planning } else { Phase::Building };
	let r = Trace { n: Needs { values }, t: seq![turn(phase, cap, jobs)], e: seq![], h: facts() };
	let bad = Trace { t: seq![turn(Phase::Done, 0, jobs)], ..r };
	let missing = Trace { t: seq![turn(phase, cap, empty)], ..r };
	reveal_with_fuel(sent, 2);
	reveal_with_fuel(count, 2);
	assert(sent(r.t, 1) =~= jobs@);
	assert(sent(r.t, 1).drop_last().len() == 0);
	assert(history(m, r));
	assert(claim_outline(m, d, r, 0));
	assert(!claim_outline(m, d, bad, 0));
	assert(claim_start_order(m, d, r, 0));
	assert(!claim_start_order(m, d, missing, 0));
	assert(claim_repairs(m, d, r, 0));
	assert(!claim_repairs(m, d, bad, 0));
	assert(pending(sent(r.t, 1), r.e.take(0), 1));
	assert(claim_frontier(m, d, r, 0));
	assert(!claim_frontier(m, d, bad, 0));
	assert(claim_progress(m, d, r, 0));
	let over = Turn { state: State { phase: Phase::Repairing, rounds: Rounds { used: 9, limit: cap } }, orders: jobs };
	assert(!claim_progress(m, d, Trace { t: seq![over], ..r }, 0));
	assert(claim_fresh_gate(m, d, r, 0));
	assert(claim_on_red(m, d, r, 0));
}
pub struct Sample {
	values: Vec<Val>,
	empty: Vec<Order>,
	draft: Vec<Order>,
	gate: Vec<Order>,
	vote: Vec<Order>,
	out: Vec<Order>,
	finish: Vec<Order>,
}

spec fn subject() -> OrderNo { OrderNo(1) }

spec fn slots(code: bool) -> Batch {
	Batch { of: subject(), test: if code { Some(OrderNo(2)) } else { None },
		first: if code { OrderNo(3) } else { OrderNo(2) },
		second: if code { Some(OrderNo(4)) } else { None } }
}

spec fn shape(code: bool, x: Sample) -> bool {
	let d = ids(code);
	let v = Order::Review { step: Step(6), role: Role(2), of: subject() };
	&&& x.values@.len() == 0 && x.empty@.len() == 0
	&&& x.draft@.len() == 1
	&&& x.draft@[0] matches Order::Work { step, role, after }
		&& step == Step(2) && role == Role(1) && after@.len() == 0
	&&& x.gate@ == if code { seq![Order::Check { step: Step(5), of: subject() }, v, v] } else { seq![v] }
	&&& x.vote@ == seq![question(d.vote, subject())]
	&&& x.out@.len() == 1 && uses(d, x.out@[0], subject())
	&&& x.finish@ == seq![Order::End { outcome: Outcome::Done, of: Some(OrderNo(6)) }]
}

spec fn review(q: u32, by: u32, issued: u32) -> Event {
	Event { order: OrderNo(q), issued, what: What::Reviewed { of: subject(), approved: true, by: Who(by) } }
}

spec fn run(code: bool, x: Sample, choice: u32, own: bool, target: int) -> Trace {
	let b = slots(code);
	let start = Event { order: subject(), issued: 1, what: What::Worked { values: x.values } };
	let check = Event { order: OrderNo(2), issued: 4, what: What::Checked { of: subject(), passed: true } };
	let first = review(b.first.0, if own { 1u32 } else { b.first.0 }, if code { 4u32 } else { 2u32 });
	let second = review(4, 4, 4);
	let k = if code { 5u32 } else { 3u32 };
	let vote = Event { order: OrderNo(k), issued: k, what: What::Decided { choice, by: Who(k) } };
	let cap = if code { 3u32 } else { 2u32 };
	let t0 = turn(Phase::Building, cap, x.draft);
	let t1 = turn(Phase::Checking(blank(b)), cap, x.gate);
	let open = put(blank(b), check);
	let t2 = turn(Phase::Checking(open), cap, x.empty);
	let t3 = turn(Phase::Checking(put(open, first)), cap, x.empty);
	let ask = turn(Phase::Deciding(subject()), cap, x.vote);
	let release = turn(if code { Phase::Merging(subject()) } else { Phase::Done }, cap, x.out);
	let h = Facts {
		actor: |q: OrderNo| if own && q == b.first { 1int } else { q.0 as int },
		target: |q: OrderNo| if q.0 == k { target } else { 1int },
		..facts()
	};
	Trace {
		n: Needs { values: x.values }, h,
		t: if code { seq![t0, t1, t2, t3, ask, release] } else { seq![t0, t1, ask, release] },
		e: if code { seq![start, check, first, second, vote] } else { seq![start, first, vote] },
	}
}

proof fn valid_sample(code: bool, x: Sample, choice: u32, own: bool)
	requires shape(code, x), choice == 1 || choice == 2,
	ensures history(if own { without_exclusions() } else { model() }, run(code, x, choice, own, 1)),
{
	let r = run(code, x, choice, own, 1);
	let m = if own { without_exclusions() } else { model() };
	reveal_with_fuel(sent, 6);
	let i = r.e.len() - 1;
	assert(r.e.take(i)[0].order == subject());
	assert(decision_target(r.h, r.e.take(i), subject(), r.e[i].order));
	assert(sent(r.t, i + 1)[i] == question(ids(code).vote, subject()));
	assert(fits(m, r.h, sent(r.t, i + 1)[i], r.e[i]));
	assert(edge(m, r, 0));
	assert(edge(m, r, 1));
	if code {
		assert(edge(m, r, 2));
		assert(edge(m, r, 3));
		assert(edge(m, r, 4));
	} else {
		assert(edge(m, r, 2));
	}
	assert forall|i: int| 0 <= i < r.e.len() implies #[trigger] edge(m, r, i) by {
		assert(i == 0 || i == 1 || i == 2 || i == 3 || i == 4);
	}
}

// The first draft is red. After the repair the gate is green. Even a
// properly authenticated Yes on the first draft must now be refused.
proof fn repaired_subject(x: Sample, fix: Vec<Order>, reviews: Vec<Order>, vote: Vec<Order>, done: Vec<Order>)
	requires
		shape(false, x),
		fix@.len() == 1,
		fix@[0] matches Order::Work { step, role, after }
			&& step == Step(3) && role == Role(1) && after@ == seq![subject(), OrderNo(2)],
		reviews@ == seq![Order::Review { step: Step(6), role: Role(2), of: OrderNo(3) }],
		vote@ == seq![question(ids(false).vote, OrderNo(3))],
		done@ == seq![Order::End { outcome: Outcome::Done, of: Some(OrderNo(3)) }],
{
	let d = ids(false);
	let m = model();
	let r1 = Event { order: subject(), issued: 1, what: What::Worked { values: x.values } };
	let changes = Event { order: OrderNo(2), issued: 2, what: What::Reviewed { of: subject(), approved: false, by: Who(2) } };
	let r2 = Event { order: OrderNo(3), issued: 3, what: What::Worked { values: x.values } };
	let pass = Event { order: OrderNo(4), issued: 4, what: What::Reviewed { of: r2.order, approved: true, by: Who(4) } };
	let e = Event { order: OrderNo(5), issued: 5, what: What::Decided { choice: 2, by: Who(5) } };
	let b = Batch { of: r2.order, first: pass.order, test: None, second: None };
	let after = |phase: Phase, orders: Vec<Order>| Turn {
		state: State { phase, rounds: Rounds { used: 1, limit: 2 } }, orders,
	};
	let h = Facts {
		filled: facts().filled.insert((3int, Role(1))),
		target: |a: OrderNo| if a.0 >= 4 { 3int } else { 1int },
		..facts()
	};
	let r = Trace {
		n: Needs { values: x.values }, h,
		t: seq![turn(Phase::Building, 2, x.draft), turn(Phase::Checking(blank(slots(false))), 2, x.gate),
			after(Phase::Repairing, fix), after(Phase::Checking(blank(b)), reviews),
			after(Phase::Deciding(r2.order), vote), after(Phase::Done, done)],
		e: seq![r1, changes, r2, pass, e],
	};
	reveal_with_fuel(sent, 6);
	reveal_with_fuel(count, 4);
	reveal_with_fuel(fold_gate, 5);
	assert(made(d, r, 0));
	assert(made(d, r, 2));
	assert(batch(d, r, 1, slots(false)));
	assert(batch(d, r, 3, b));
	assert(latest(d, r, 2, subject()));
	assert(red(d, r, 2, slots(false)));
	assert(claim_repairs(m, d, r, 2));
	assert(claim_on_red(m, d, r, 2));
	assert(latest(d, r, 4, r2.order));
	assert(live(d, r, 4, b));
	assert(ready(fold_gate(b, r.e.take(4))));
	gate_law(b, r.e.take(4));
	assert(decision_target(h, r.e.take(4), r2.order, e.order));
	assert(edge(m, r, 0));
	assert(edge(m, r, 1));
	assert(edge(m, r, 2));
	assert(edge(m, r, 3));
	assert(edge(m, r, 4));
	assert forall|i: int| 0 <= i < r.e.len() implies #[trigger] edge(m, r, i) by {
		assert(i == 0 || i == 1 || i == 2 || i == 3 || i == 4);
	}
	assert(history(m, r));
	assert(yes(d, r, 5, r2.order));
	assert(uses(d, r.t[5].orders@[0], r2.order));
	assert(claim_person_said_yes(m, d, r, 5));
	let wrong = Trace { h: Facts { target: |a: OrderNo| if a.0 == 4 { 3int } else { 1int }, ..h }, ..r };
	assert(!edge(m, wrong, 4));
	assert(release(d, wrong.t[5].orders@[0]));
	assert(!claim_person_said_yes(m, d, wrong, 5));
	let old = Trace { t: r.t.update(4, after(Phase::Deciding(subject()), x.vote)), ..wrong };
	assert(fits(m, old.h, sent(old.t, 5)[4], e));
	assert(!decision_target(old.h, old.e.take(4), subject(), e.order));
	assert(!edge(m, old, 4));

	// The repairer was a different actor. The first writer still cannot approve it.
	let own = Trace {
		h: Facts { actor: |q: OrderNo| if q.0 == 4 { 1int } else { q.0 as int }, ..h },
		e: r.e.update(3, Event { what: What::Reviewed { of: r2.order, approved: true, by: Who(1) }, ..pass }),
		..r
	};
	reveal_with_fuel(seen, 6);
	assert(made(d, own, 0));
	assert(made(d, own, 2));
	assert(fits(without_exclusions(), own.h, reviews@[0], own.e[3]));
	assert(!approved(without_exclusions(), d, own, 5, r2.order, pass.order));
}

proof fn merge_and_trial(failed_check: bool, x: Sample, flags: Vec<Val>, required: Vec<Val>, safe: Vec<Order>, deployed: Vec<Order>, tester: Vec<Order>)
	requires
		shape(true, x), flags@ == seq![Val::Flag(false)], required@ == seq![Val::Flag(true)],
		safe@ == seq![Order::Check { step: Step(9), of: subject() }],
		deployed@ == seq![Order::Check { step: Step(10), of: OrderNo(6) }],
		tester@ == seq![Order::Review { step: Step(11), role: Role(2), of: OrderNo(6) }],
{
	let d = Ids {
		confirm: true, conditional: true, ask_before_merge: 1, safe: Step(9),
		deployed: Step(10), tester: (Step(11), Role(2)), ..ids(true)
	};
	let m = Model {
		valid: |n: Needs| n.values@ == flags@ || n.values@ == required@,
		command: |s: Step| s.0,
		excludes: |r: Role, w: Role| r == Role(2) && (w == Role(1) || w == Role(4)),
		..model()
	};
	let vote = Trace { n: Needs { values: required }, ..run(true, x, 2, false, 1) };
	let h = Facts {
		filled: vote.h.filled.insert((8int,Role(2))),
		ran: |q: OrderNo| if q.0 == 2 { 5u32 } else if q.0 == 5 { 9u32 } else { 10u32 },
		bound: |c: u32| if c == 5 { 2int } else if c == 9 { 5int } else { 7int },
		target: |q: OrderNo| if q.0 >= 7 { 6int } else { 1int },
		..vote.h
	};
	let vote = Trace { h, ..vote };
	let q = subject();
	let merged = OrderNo(6);
	let b = Batch { of: merged, test: Some(OrderNo(7)), first: OrderNo(8), second: None };
	let pass = Event { order: OrderNo(5), issued: 5, what: What::Checked { of: q, passed: true } };
	let merge = Event { order: merged, issued: 6, what: What::Worked { values: x.values } };
	let live = Event { order: OrderNo(7), issued: 7, what: What::Checked { of: merged, passed: true } };
	let yes = Event { order: OrderNo(8), issued: 8, what: What::Reviewed { of: merged, approved: true, by: Who(8) } };
	let r = Trace {
		n: Needs { values: flags }, h,
		t: vote.t.update(4, turn(Phase::Weighing(q), 3, safe))
			.push(turn(Phase::Confirming(blank(b)), 3, deployed))
			.push(turn(Phase::Confirming(put(blank(b), live)), 3, tester))
			.push(turn(Phase::Done, 3, x.finish)),
		e: vote.e.update(4, pass).push(merge).push(live).push(yes),
	};
	reveal_with_fuel(sent, 10);
	assert forall|i: int| 0 <= i < r.e.len() implies #[trigger] edge(m, r, i) by {
		assert(i == 0 || i == 1 || i == 2 || i == 3 || i == 4 || i == 5 || i == 6 || i == 7);
	}
	assert(history(m,r));
	assert(uses(d,x.out@[0],q));
	assert(r.e.take(5)[0].order == q);
	assert(latest_result(r.e.take(5),q));
	reveal_with_fuel(fold_gate, 5);
	assert(ready(fold_gate(slots(true), r.e.take(4))));
	gate_law(slots(true), r.e.take(4));
	assert(made(d, r, 0));
	assert(batch(d, r, 1, slots(true)));
	assert(latest(d, r, 4, q));
	assert(crate::trace::live(d, r, 4, slots(true)));
	assert(certified(slots(true), r.e.take(4)));
	assert(green(d, r, 4, q));
	assert(sent(r.t, 6)[4] == Order::Check { step: d.safe, of: q });
	assert(passed_on(m, h, d.safe, q, r.e[4]));
	assert(merge_permission(m,d,r,5,q));
	assert(claim_person_where_needed(m,d,r,5));
	assert forall|j: int| 0 <= j < vote.e.len() implies #[trigger] edge(m, vote, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4);
	}
	assert(history(m, vote));
	assert(vote.e.take(5)[0].order == q);
	assert(latest_result(vote.e.take(5),q));
	assert(merge_permission(m,d,vote,5,q));
	assert(claim_person_where_needed(m,d,vote,5));
	let forced = Trace { n: vote.n, ..r };
	assert(vote_required(d,forced.n));
	assert(job(forced.t[5].orders@[0],d.merge));
	assert(!merge_permission(m,d,forced,5,q));
	assert(!claim_person_where_needed(m,d,forced,5));
	let failed = Trace { e: r.e.update(4, Event { what: What::Failed, ..pass }), ..r };
	assert(job(failed.t[5].orders@[0],d.merge));
	assert(!merge_permission(m,d,failed,5,q));
	assert(!claim_person_where_needed(m,d,failed,5));
	assert(!claim_on_red(m,d,failed,5));
	// A second safe check passes on the very same version.
	let red = Event { what: if failed_check { What::Failed } else { What::Checked { of: q, passed: false } }, ..pass };
	let retry = Trace {
		t: r.t.take(5).push(r.t[4]).push(r.t[5]),
		e: r.e.take(4).push(red).push(Event { order: OrderNo(6), issued: 6, ..pass }),
		h: Facts {
			actor: |s: OrderNo| if s.0 == 6 { 5int } else { s.0 as int },
			ran: |s: OrderNo| if s.0 == 6 { 9u32 } else { (h.ran)(s) }, ..h
		}, ..r
	};
	assert forall|j: int| 0 <= j < retry.e.len() implies #[trigger] edge(m, retry, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4 || j == 5);
	}
	assert(history(m, retry));
	assert(job(retry.t[6].orders@[0], d.merge));
	assert(retry.e[4] == red);
	assert(sent(retry.t, 7)[4] == Order::Check { step: d.safe, of: q });
	assert forall|j: int| 0 <= j < 6 && (#[trigger] retry.e[j]).order.0 == 5 implies j == 4 by {}
	assert(!merge_permission(m, d, retry, 6, q));
	assert(!claim_person_where_needed(m, d, retry, 6));
	let asked = Trace {
		t: retry.t.update(5, vote.t[4]),
		e: retry.e.update(5, Event { order: OrderNo(6), issued: 6, ..vote.e[4] }), ..retry
	};
	assert forall|j: int| 0 <= j < asked.e.len() implies #[trigger] edge(m, asked, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4 || j == 5);
	}
	assert(history(m, asked));
	assert(asked.e.take(6)[0].order == q);
	assert(merge_permission(m, d, asked, 6, q));
	assert(claim_person_where_needed(m, d, asked, 6));
	let wrong = Trace { h: Facts { target: |s: OrderNo| 0int, ..h }, ..r };
	assert(job(wrong.t[5].orders@[0],d.merge));
	assert(!merge_permission(m,d,wrong,5,q));
	assert(!claim_person_where_needed(m,d,wrong,5));
	assert(!claim_confirmed(m,d,wrong,8));
	assert(deployment(d,r,6,b));
	assert(trial(m,d,r,7,b));
	assert forall|j: int| 0 <= j < 8 && #[trigger] made(d,r,j) implies j == 0 by {}
	assert(r.e.take(8)[5].order == merged);
	assert(latest_result(r.e.take(8),merged));
	assert(independent_tester(m,d,r,8,yes.order));
	assert(confirmation(m,d,r,8,merged));
	assert(claim_confirmed(m,d,r,8));
	let missing = Trace { t: r.t.update(6, r.t[8]), ..r };
	assert(!claim_confirmed(m,d,missing,6));
	let failure = Event { what: What::Failed, ..live };
	let broken = Trace {
		e: r.e.update(6, failure),
		t: r.t.update(7, turn(Phase::Confirming(put(blank(b), failure)), 3, tester)), ..r
	};
	assert(!claim_confirmed(m,d,broken,8));
	let denied = Trace { e: r.e.update(7, Event { what: What::Reviewed { of: merged, approved: false, by: Who(8) }, ..yes }), ..r };
	assert(!claim_confirmed(m,d,denied,8));
	let own = Trace {
		h: Facts { actor: |a: OrderNo| if a.0 == 8 { 1int } else { a.0 as int }, ..h },
		e: r.e.update(7, Event { what: What::Reviewed { of: merged, approved: true, by: Who(1) }, ..yes }), ..r
	};
	assert(made(d,own,0));
	assert(!claim_confirmed(m,d,own,8));
	// The old exclusions allow the merger to sign its own test.
	let old = Model { excludes: model().excludes, ..m };
	let self_test = Trace {
		h: Facts {
			actor: |a: OrderNo| if a.0 == 8 { 6int } else { a.0 as int },
			filled: h.filled.insert((6int, Role(2))), ..h
		},
		e: r.e.update(7, Event { what: What::Reviewed { of: merged, approved: true, by: Who(6) }, ..yes }), ..r
	};
	assert forall|j: int| 0 <= j < self_test.e.len() implies #[trigger] edge(old, self_test, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4 || j == 5 || j == 6 || j == 7);
	}
	assert(history(old, self_test));
	assert(!claim_confirmed(old, d, r, 8));
	assert(self_test.h.filled.contains((6int, d.merge.1)));
	assert(!edge(m, self_test, 7));
	assert(!claim_confirmed(m, d, self_test, 8));
	assert(!claim_confirmed(old, d, self_test, 8));
}

// No other promise is assumed. The safety rule must inspect issued
// orders as well as answers, including orders next to the merge.
proof fn safety_orders(x: Sample, flags: Vec<Val>, safe: Vec<Order>, parallel: Vec<Order>,
	fix: Vec<Order>, again: Vec<Order>, release: Vec<Order>)
	requires
		shape(true, x), flags@ == seq![Val::Flag(false)],
		safe@ == seq![Order::Check { step: Step(9), of: subject() }],
		parallel@.len() == 2 && parallel@[0] == safe@[0] && uses(ids(true), parallel@[1], subject()),
		fix@.len() == 1 && job(fix@[0], ids(true).fix),
		again@ == seq![Order::Check { step: Step(9), of: OrderNo(6) }],
		release@.len() == 1 && uses(ids(true), release@[0], OrderNo(6)),
{
	let d = Ids { confirm: true, conditional: true, ask_before_merge: 1, safe: Step(9), ..ids(true) };
	let m = Model {
		valid: |n: Needs| n.values@ == flags@,
		command: |s: Step| s.0,
		phase_number: |p: Phase| match p {
			Phase::Weighing(_) => 4u32, Phase::Deciding(_) => 6u32, Phase::Merging(_) => 7u32,
			_ => (model().phase_number)(p),
		},
		follows: |p: u32, q: u32| (model().follows)(p, q) || (p == 3 && q == 4) || (p == 4 && q == 7),
		in_state: |p: u32, s: Step| true,
		declared: |s: Step, k: u32, r: Role| match s.0 {
			2 | 3 => k == 1 && r == Role(1),
			4 => k == 1 && r == Role(4),
			5 | 9 => k == 2 && r == Role(0),
			6 => k == 3 && r == Role(2),
			7 => k == 4 && r == Role(3),
			_ => false,
		},
		..model()
	};
	let h = Facts {
		actor: |q: OrderNo| if q.0 == 7 { 5int } else { q.0 as int },
		bound: |c: u32| if c == 5 { 2int } else { 5int },
		ran: |q: OrderNo| if q.0 == 2 { 5u32 } else { 9u32 },
		target: |q: OrderNo| if q.0 == 7 { 6int } else { 1int },
		filled: facts().filled.insert((6int, Role(1))), ..facts()
	};
	let base = run(true, x, 2, false, 1);
	let q = subject();
	let t = base.t.take(4).push(turn(Phase::Weighing(q), 3, safe));
	let check = Event { order: OrderNo(5), issued: 5, what: What::Checked { of: q, passed: true } };
	let open = Trace {
		n: Needs { values: flags }, h,
		t: t.push(turn(Phase::Merging(q), 3, parallel)), e: base.e.take(4).push(check),
	};
	reveal_with_fuel(sent, 9);
	assert forall|j: int| 0 <= j < 5 implies #[trigger] edge(m, open, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4);
	}
	assert(history(m, open));
	assert(open.e.take(5)[0].order == q);
	assert(claim_outline(m, d, open, 5));
	assert(pending(sent(open.t, 6), open.e, 6));
	assert(job(open.t[5].orders@[1], d.merge));
	assert(!claim_person_where_needed(m, d, open, 5));

	// The same negative safety answer needs Weighing -> Deciding.
	let red = Event { what: What::Checked { of: q, passed: false }, ..check };
	let vote = Trace {
		t: t.push(turn(Phase::Deciding(q), 3, x.vote)),
		e: base.e.take(4).push(red), ..open
	};
	assert forall|j: int| 0 <= j < 5 implies #[trigger] edge(m, vote, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4);
	}
	assert(history(m, vote));
	assert(vote.e.take(5)[0].order == q);
	assert forall|k: int| #[trigger] pending(sent(vote.t, 6), vote.e.take(5), k) implies k == 6 by {
		if k <= 5 { assert(vote.e.take(5)[k - 1].order.0 == k); }
	}
	assert(!claim_outline(m, d, vote, 5));
	let listed = Model { follows: |p: u32, q: u32| (m.follows)(p, q) || (p == 4 && q == 6), ..m };
	assert(claim_outline(listed, d, vote, 5));

	// Safety on a repair cannot borrow the first version's green gate.
	let v = OrderNo(6);
	let worked = Event { order: v, issued: 6, what: What::Worked { values: x.values } };
	let passed = Event { order: OrderNo(7), issued: 7, what: What::Checked { of: v, passed: true } };
	let skipped = Trace {
		t: t.push(turn(Phase::Repairing, 3, fix)).push(turn(Phase::Weighing(v), 3, again))
			.push(turn(Phase::Merging(v), 3, release)),
		e: base.e.take(4).push(red).push(worked).push(passed), ..open
	};
	assert forall|j: int| 0 <= j < 7 implies #[trigger] edge(m, skipped, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4 || j == 5 || j == 6);
	}
	assert(history(m, skipped));
	assert(skipped.e.take(7)[5].order == v);
	assert(made(d, skipped, 5));
	assert(claim_outline(m, d, skipped, 7));
	assert(job(skipped.t[7].orders@[0], d.merge));
	assert(!claim_person_where_needed(m, d, skipped, 7));
}

proof fn invalid_turns(x: Sample, flags: Vec<Val>, fix: Vec<Order>, stop: Vec<Order>, ask: Vec<Order>)
	requires shape(false, x), flags@ == seq![Val::Flag(false)], fix@.len() == 1,
		fix@[0] matches Order::Work { step, role, after } && step == Step(3) && role == Role(1) && after@.len() == 0,
		stop@ == seq![Order::End { outcome: Outcome::Stopped, of: None }],
		ask@ == seq![question(ids(false).ask, subject())],
{
	let d = ids(false);
	let m = model();
	let yes_vote = run(false, x, 2, false, 1);
	let flag = Model { valid: |n: Needs| n.values@ == flags@, ..m };
	let bad = Trace { n: Needs { values: flags }, t: seq![turn(Phase::Building, 2, fix)], e: seq![], h: facts() };
	reveal_with_fuel(sent, 5);
	assert(history(flag, bad));
	assert(allowed(d, bad, 0, fix@[0]));
	assert(!claim_outline(flag, d, bad, 0));
	let wrong = Model { declared: |s: Step, k: u32, r: Role| r == Role(2), ..m };
	assert(!claim_outline(wrong, d, yes_vote, 0));

	let no_release = Model { release_choice: |s: Step| 0u32, ..m };
	let halt = turn(Phase::Stopped, 2, stop);
	let acknowledged = Trace { t: yes_vote.t.update(3, halt), ..yes_vote };
	assert(claim_on_red(no_release, Ids { yes: 0, ..d }, acknowledged, 3));
	assert(!claim_on_red(no_release, Ids { yes: 0, ..d }, yes_vote, 3));
	assert(!claim_person_said_yes(no_release, d, yes_vote, 3));
	// A stop-only question cannot serve as a green gate's vote.
	assert(batch(d, acknowledged, 1, slots(false)));
	assert(!claim_on_red(no_release, Ids { yes: 0, ..d }, acknowledged, 2));
	let empty_done = Trace { t: yes_vote.t.update(3, turn(Phase::Done, 2, stop)), ..yes_vote };
	assert(!claim_right_result(m, d, empty_done, 3));
	let escalation = Trace { t: acknowledged.t.update(2, turn(Phase::Asking, 2, ask)), ..acknowledged };
	assert(claim_on_red(m, d, escalation, 3));
	let false_stop = turn(Phase::Stopped, 2, x.out);
	assert(!claim_on_red(m, d, Trace { t: escalation.t.update(3, false_stop), ..escalation }, 3));
	let no = run(false, x, 1, false, 1);
	assert(claim_on_red(m, d, Trace { t: no.t.update(3, halt), ..no }, 3));
	assert(!claim_on_red(m, d, Trace { t: no.t.update(3, turn(Phase::Stopped, 2, x.empty)), ..no }, 3));

	// A review can be permitted in Building. Its answer still counts.
	let denied = Event { what: What::Reviewed { of: subject(), approved: false, by: Who(2) }, ..yes_vote.e[1] };
	let ignored = Trace {
		t: seq![yes_vote.t[0], turn(Phase::Building, 2, x.gate), halt],
		e: seq![yes_vote.e[0], denied], ..yes_vote
	};
	assert(edge(m, ignored, 0));
	assert(edge(m, ignored, 1));
	assert forall|j: int| 0 <= j < 2 implies #[trigger] edge(m, ignored, j) by { assert(j == 0 || j == 1); }
	assert(history(m, ignored));
	assert(made(d, ignored, 0));
	assert(batch(d, ignored, 1, slots(false)));
	reveal_with_fuel(fold_gate, 3);
	assert(red(d, ignored, 2, slots(false)));
	assert(!claim_on_red(m, d, ignored, 2));
	let repaired = Trace { t: ignored.t.update(2, turn(Phase::Repairing, 2, fix)), ..ignored };
	assert(batch(d, repaired, 1, slots(false)));
	assert(latest(d, repaired, 2, subject()));
	assert(red(d, repaired, 2, slots(false)));
	assert(gate_response(d, repaired, 2, slots(false)));
	assert(claim_on_red(m, d, repaired, 2));

	// The mark says Yes before the reviewer has answered.
	let forged = Gate { a: Mark::Yes(Who(2)), ..blank(slots(false)) };
	let fake = Trace { t: yes_vote.t.update(1, turn(Phase::Checking(forged), 2, x.gate)), ..yes_vote };
	assert(!claim_on_red(m, d, fake, 2));
}

proof fn overlapping_orders(x: Sample)
	requires shape(false, x),
{
	let m = model();
	let d = ids(false);
	let one = subject();
	let work = x.draft@[0];
	let vote = question(d.vote, one);
	let worked = |q: u32, n: u32| Event { order: OrderNo(q), issued: n, what: What::Worked { values: x.values } };
	let decision = Event { order: OrderNo(3), issued: 3, what: What::Decided { choice: 2, by: Who(3) } };
	let h = Facts { filled: facts().filled.insert((2int, Role(1))), ..facts() };
	let first = seq![worked(1, 2)];
	let o = seq![work, work, vote];
	assert(pending(o, first, 2));
	assert(pending(o, first, 3));
	assert(!crate::validate::frozen(o, first));
	let late = first.push(worked(2, 3));
	assert(fits(m, h, vote, decision));
	assert(late[1].what is Worked);
	assert(!crate::validate::latest_work(late, one));
	assert(!answers(m, h, o, late, decision));
	assert(!answers(m, h, o, late, Event { what: What::Failed, ..decision }));

	// A green gate followed by a vote and a repair in the same batch.
	let r = run(false, x, 2, false, 1);
	let p = r.e.take(2);
	let both = x.draft@ + x.gate@ + seq![vote, work];
	let h = Facts { filled: facts().filled.insert((4int, Role(1))), ..facts() };
	assert(answers(m, h, x.draft@, seq![], p[0]));
	assert(answers(m, h, x.draft@ + x.gate@, p.take(1), p[1]));
	assert(answers(m, h, both, p, worked(4, 4)));
	assert(pending(both, p, 3));
	assert(pending(both, p, 4));
	assert(!crate::validate::frozen(both, p));
	assert(p.push(worked(4, 4))[2].what is Worked);
	assert(!crate::validate::latest_work(p.push(worked(4, 4)), one));
	assert(!answers(m, h, both, p.push(worked(4, 4)), Event { issued: 4, ..decision }));
}

proof fn gates(code: bool, x: Sample)
	requires shape(code, x),
{
	let d = ids(code);
	let m = model();
	let r = run(code, x, 2, false, 1);
	let b = slots(code);
	let i = r.e.len() - 1;
	reveal_with_fuel(sent, 6);
	reveal_with_fuel(fold_gate, 5);
	assert(made(d, r, 0));
	assert(batch(d, r, 1, b));
	assert(latest(d, r, 1, subject()));
	assert(fold_gate(b, r.e.take(1)) == blank(b));
	assert(claim_fresh_gate(m, d, r, 1));
	assert(!claim_fresh_gate(m, d, Trace { t: r.t.update(1, r.t[0]), ..r }, 1));
	if code {
		// The test came back. Both reviews are still open.
		let dropped = Trace { t: r.t.take(2).push(r.t[5]), e: r.e.take(2), ..r };
		assert(edge(m, dropped, 0));
		assert(edge(m, dropped, 1));
		assert forall|j: int| 0 <= j < 2 implies #[trigger] edge(m, dropped, j) by { assert(j == 0 || j == 1); }
		assert(history(m, dropped));
		assert(!claim_fresh_gate(m, d, dropped, 2));
	}
	assert(claim_on_red(m, d, r, i));
	assert(!claim_on_red(m, d, Trace { t: r.t.update(i, r.t[0]), ..r }, i));
	assert(!claim_on_red(Model { human: |v: Role| false, ..m }, d, r, i));
	let bad = Trace { t: seq![r.t[1]], ..r };
	assert(!allowed(d, bad, 0, bad.t[0].orders@[0]));
	assert(!claim_outline(m, d, bad, 0));
}

proof fn release_claims(code: bool, x: Sample)
	requires shape(code, x),
{
	let d = ids(code);
	let m = model();
	let r = run(code, x, 2, false, 1);
	let b = slots(code);
	let i = r.e.len() as int;
	let p = r.e.take(i);
	reveal_with_fuel(sent, 7);
	reveal_with_fuel(seen, 6);
	assert(made(d, r, 0));
	assert(batch(d, r, 1, b));
	assert(latest(d, r, i, subject()));
	assert(latest(d, r, i - 1, subject()));
	assert(live(d, r, i, b));
	assert(live(d, r, i - 1, b));
	reveal_with_fuel(fold_gate, 6);
	assert(ready(fold_gate(b, p)));
	assert(ready(fold_gate(b, r.e.take(i - 1))));
	gate_law(b, p);
	gate_law(b, r.e.take(i - 1));
	assert(certified(b, p));
	assert(certified(b, r.e.take(i - 1)));
	assert(green(d, r, i - 1, subject()));
	assert(approved(m, d, r, i, subject(), b.first));
	if code {
		assert(approved(m, d, r, i, subject(), OrderNo(4)));
		assert(checked(m, d, r, i, b));
		assert(claim_test_before_merge(m, d, r, i));
	}
	assert(claim_independent_reviews(m, d, r, i));
	assert(yes(d, r, i, subject()));
	assert(claim_person_said_yes(m, d, r, i));
	if code {
		let merge = Event { order: OrderNo(6), issued: 6, what: What::Worked { values: x.values } };
		let done = Trace { t: r.t.push(turn(Phase::Done, 3, x.finish)), e: r.e.push(merge), ..r };
		assert(made(d, done, 0));
		assert(!made(d, done, 5));
		assert(latest(d, done, 6, subject()));
		assert(claim_right_result(m, d, done, 6));
	} else {
		assert(claim_right_result(m, d, r, i));
	}
	let wrong = Trace { t: r.t.update(i, turn(Phase::Done, 2, x.finish)), ..r };
	assert(wrong.t[i].orders@[0] == x.finish@[0]);
	assert(!latest(d, wrong, i, OrderNo(6)));
	assert(!claim_right_result(m, d, wrong, i));
}

proof fn refused_release(code: bool, x: Sample)
	requires shape(code, x),
{
	let d = ids(code);
	let m = model();
	let i = if code { 5int } else { 3int };
	let own = run(code, x, 2, true, 1);
	let no = run(code, x, 1, false, 1);
	let stale = run(code, x, 2, false, 0);
	reveal_with_fuel(sent, 6);
	assert(made(d, own, 0));
	assert(release(d, own.t[i].orders@[0]));
	assert(release(d, no.t[i].orders@[0]));
	if !code {
		let false_stop = Trace { t: no.t.update(i, turn(Phase::Stopped, 2, x.out)), ..no };
		assert(!claim_on_red(m, d, false_stop, i));
	}
	assert(release(d, stale.t[i].orders@[0]));
	assert forall|b: Batch| #[trigger] live(d, own, i, b) implies b == slots(code) by {
		let u = choose|u: int| 0 < u < i && #[trigger] batch(d, own, u, b);
		assert(u == 1);
	}
	assert(!approved(without_exclusions(), d, own, i, subject(), slots(code).first));
	assert(!claim_independent_reviews(without_exclusions(), d, no, i));
	assert(!claim_independent_reviews(without_exclusions(), d, own, i));
	assert(!claim_independent_reviews(m, d, own, i));
	assert(!claim_person_said_yes(m, d, no, i));
	assert(!claim_person_said_yes(m, d, stale, i));
	assert(!edge(m, stale, i - 1));
	if code {
		let broken = Trace { h: Facts { exit: |q: OrderNo| 1int, ..own.h }, ..own };
		assert(job(broken.t[i].orders@[0], d.merge));
		assert(!claim_test_before_merge(m, d, broken, i));
	}
}
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures out == 2
))]
pub fn examples() -> usize {
	let values: Vec<Val> = Vec::new();
	let empty: Vec<Order> = Vec::new();
	let mut plan = Vec::new();
	plan.push(Order::Work { step: Step(1), role: Role(1), after: Vec::new() });
	let mut draft = Vec::new();
	draft.push(Order::Work { step: Step(2), role: Role(1), after: Vec::new() });
	let mut gate = Vec::new();
	gate.push(Order::Check { step: Step(5), of: OrderNo(1) });
	gate.push(Order::Review { step: Step(6), role: Role(2), of: OrderNo(1) });
	gate.push(Order::Review { step: Step(6), role: Role(2), of: OrderNo(1) });
	let mut single = Vec::new();
	single.push(Order::Review { step: Step(6), role: Role(2), of: OrderNo(1) });
	let mut vote = Vec::new();
	vote.push(Order::Decide { step: Step(7), role: Role(3), of: OrderNo(1) });
	let mut after = Vec::new();
	after.push(OrderNo(1));
	let mut merge = Vec::new();
	merge.push(Order::Work { step: Step(4), role: Role(4), after });
	let mut done = Vec::new();
	done.push(Order::End { outcome: Outcome::Done, of: Some(OrderNo(1)) });
	let mut findings = Vec::new();
	findings.push(OrderNo(1));
	findings.push(OrderNo(2));
	let mut fix = Vec::new();
	fix.push(Order::Work { step: Step(3), role: Role(1), after: findings });
	let mut reviews = Vec::new();
	reviews.push(Order::Review { step: Step(6), role: Role(2), of: OrderNo(3) });
	let mut final_vote = Vec::new();
	final_vote.push(Order::Decide { step: Step(7), role: Role(3), of: OrderNo(3) });
	let mut final_done = Vec::new();
	final_done.push(Order::End { outcome: Outcome::Done, of: Some(OrderNo(3)) });
	let mut flags = Vec::new();
	flags.push(Val::Flag(false));
	let mut repair = Vec::new();
	repair.push(Order::Work { step: Step(3), role: Role(1), after: Vec::new() });
	let mut stop = Vec::new();
	stop.push(Order::End { outcome: Outcome::Stopped, of: None });
	let mut ask = Vec::new();
	ask.push(Order::Decide { step: Step(8), role: Role(3), of: OrderNo(1) });
	let mut required = Vec::new();
	required.push(Val::Flag(true));
	let mut safe = Vec::new();
	safe.push(Order::Check { step: Step(9), of: OrderNo(1) });
	let mut parallel = Vec::new();
	parallel.push(Order::Check { step: Step(9), of: OrderNo(1) });
	let mut version = Vec::new();
	version.push(OrderNo(1));
	parallel.push(Order::Work { step: Step(4), role: Role(4), after: version });
	let mut again = Vec::new();
	again.push(Order::Check { step: Step(9), of: OrderNo(6) });
	let mut repaired = Vec::new();
	repaired.push(OrderNo(6));
	let mut release = Vec::new();
	release.push(Order::Work { step: Step(4), role: Role(4), after: repaired });
	let mut deployed = Vec::new();
	deployed.push(Order::Check { step: Step(10), of: OrderNo(6) });
	let mut tester = Vec::new();
	tester.push(Order::Review { step: Step(11), role: Role(2), of: OrderNo(6) });
	let mut finish = Vec::new();
	finish.push(Order::End { outcome: Outcome::Done, of: Some(OrderNo(6)) });
	#[cfg(verus_only)]
	proof! {
		let code = Sample { values, empty, draft, gate, vote, out: merge, finish };
		let text = Sample { gate: single, out: done, ..code };
		assert(gate@ =~= seq![gate@[0], gate@[1], gate@[2]]);
		assert(single@ =~= seq![single@[0]]);
		assert(vote@ =~= seq![vote@[0]]);
		assert(after@ =~= seq![OrderNo(1)]);
		assert(finish@ =~= seq![finish@[0]]);
		assert(shape(true, code));
		assert(shape(false, text));
		assert(findings@ =~= seq![OrderNo(1), OrderNo(2)]);
		assert(reviews@ =~= seq![reviews@[0]]);
		assert(final_vote@ =~= seq![final_vote@[0]]);
		assert(final_done@ =~= seq![final_done@[0]]);
		assert(flags@ =~= seq![Val::Flag(false)]);
		assert(stop@ =~= seq![stop@[0]]);
		assert(ask@ =~= seq![ask@[0]]);
		assert(safe@ =~= seq![safe@[0]]);
		assert(deployed@ =~= seq![deployed@[0]]);
		assert(tester@ =~= seq![tester@[0]]);
		assert(required@ =~= seq![Val::Flag(true)]);
		merge_and_trial(false, code, flags, required, safe, deployed, tester);
		merge_and_trial(true, code, flags, required, safe, deployed, tester);
		assert(version@ =~= seq![OrderNo(1)]);
		assert(again@ =~= seq![again@[0]]);
		assert(repaired@ =~= seq![OrderNo(6)]);
		safety_orders(code, flags, safe, parallel, repair, again, release);
		invalid_turns(text, flags, repair, stop, ask);
		overlapping_orders(text);
		repaired_subject(text, fix, reviews, final_vote, final_done);
		valid_sample(true, code, 2, false);
		valid_sample(false, text, 2, false);
		valid_sample(true, code, 2, true);
		valid_sample(false, text, 2, true);
		valid_sample(true, code, 1, false);
		valid_sample(false, text, 1, false);
		gates(true, code);
		gates(false, text);
		release_claims(true, code);
		release_claims(false, text);
		refused_release(true, code);
		refused_release(false, text);
		first_turn(true, values, plan, empty);
		first_turn(false, values, draft, empty);
	}
	plan.len() + draft.len()
}

#[cfg(verus_only)]
verus! {
use crate::reviewed::*;

spec fn reviewed_profile() -> ReviewedIds {
	ReviewedIds {
		base: Ids { confirm: true, conditional: true, ask_before_merge: 1, safe: Step(7),
			tester: (Step(11), Role(2)), vote: (Step(12), Role(3)), ask: (Step(13), Role(3)),
			..ids(true) },
		plan_input: 0, delegate_input: 0, plan_vote: (Step(0), Role(0)), build: 0, again: 0,
		judge: (Step(0), Role(0)), data: Step(0),
		replans: 2, challenge: (Step(14), Role(2)),
		checks: [Step(5), Step(8), Step(9)], reviews: [(Step(6), Role(2)), (Step(15), Role(5))],
		confirmations: [Step(10), Step(16)],
	}
}

spec fn reviewed_model() -> Model {
	Model {
		command: |s: Step| if s == Step(17) { 5u32 } else { s.0 },
		follows: |p: u32, q: u32| p == 1 && q == 3 || p == 3 && q == 2,
		valid: |n: Needs| n.values@ == seq![Val::Flag(false)],
		release_choice: |s: Step| if s == Step(12) { 2u32 } else { 0u32 },
		excludes: |r: Role, w: Role| (r == Role(2) || r == Role(5)) && (w == Role(1) || w == Role(4))
			|| r == Role(5) && w == Role(2),
		..model()
	}
}

spec fn decisions() -> ReviewedIds {
	ReviewedIds {
		plan_input: 2, delegate_input: 3, plan_vote: (Step(18), Role(3)), build: 2, again: 3,
		judge: (Step(19), Role(6)), data: Step(20),
		..reviewed_profile()
	}
}

spec fn decision_rules() -> Model {
	let m = reviewed_model();
	Model {
		valid: |n: Needs| n.values.len() == 3 && n.values@[0] == Val::Flag(false)
			&& n.values@[1] == Val::Flag(true) && n.values@[2] is Flag,
		release_choice: |s: Step| if s == Step(18) { 2u32 } else { (m.release_choice)(s) },
		choice: |s: Step, c: u32| (m.choice)(s, c) || s == Step(18) && c == 3,
		excludes: |r: Role, w: Role| (m.excludes)(r, w) ||
			(r == Role(6) && (w == Role(1) || w == Role(2) || w == Role(4) || w == Role(5))),
		..m
	}
}

spec fn check(q: u32, issued: u32, of: u32, passed: bool) -> Event {
	Event { order: OrderNo(q), issued, what: What::Checked { of: OrderNo(of), passed } }
}

spec fn verdict(q: u32, issued: u32, of: u32, approved: bool) -> Event {
	Event { order: OrderNo(q), issued, what: What::Reviewed { of: OrderNo(of), approved, by: Who(q) } }
}

struct PlanCases {
	accepted: Trace,
	skipped: Trace,
	refused: Trace,
	missing: Trace,
	repeated: Trace,
	waiting: Trace,
	charged: Trace,
}

proof fn plans(values: Vec<Val>, flags: Vec<Val>, plan: Vec<Order>, challenge: Vec<Order>, build: Vec<Order>,
	empty: Vec<Order>, triple: Vec<Order>, fix: Vec<Order>) -> (cases: PlanCases)
	requires values.len() == 0, flags@ == seq![Val::Flag(false)],
		plan.len() == 1, job(plan@[0], ids(true).plan),
		plan@[0] matches Order::Work { after, .. } && after.len() == 0,
		challenge@ == seq![Order::Review { step: Step(14), role: Role(2), of: OrderNo(1) }],
		build.len() == 1, job(build@[0], ids(true).make),
		build@[0] matches Order::Work { after, .. } && after@ == seq![OrderNo(1), OrderNo(2)],
		empty.len() == 0, triple@ == check_orders(OrderNo(3), Some(Step(5)), Step(8), Step(9)),
		fix.len() == 1, job(fix@[0], ids(true).fix),
	ensures
		claim_outline(reviewed_model(), reviewed_profile().base, cases.accepted, 2),
		!claim_outline(reviewed_model(), reviewed_profile().base, cases.skipped, 2),
		claim_reviewed_plan_accepted(reviewed_model(), reviewed_profile(), cases.accepted, 2),
		!claim_reviewed_plan_accepted(reviewed_model(), reviewed_profile(), cases.refused, 2),
		claim_frontier(reviewed_model(), reviewed_profile().base, cases.accepted, 2),
		!claim_frontier(reviewed_model(), reviewed_profile().base, cases.missing, 2),
		claim_reviewed_progress(reviewed_model(), reviewed_profile(), cases.accepted, 2),
		!claim_reviewed_progress(reviewed_model(), reviewed_profile(), cases.repeated, 2),
		claim_reviewed_on_red(reviewed_model(), reviewed_profile(), cases.waiting, 4),
		!claim_reviewed_on_red(reviewed_model(), reviewed_profile(), cases.charged, 4),
{
	let m = reviewed_model();
	let d = reviewed_profile();
	let t = seq![turn(Phase::Planning, 2, plan), turn(Phase::Challenging(OrderNo(1)), 2, challenge), turn(Phase::Building, 3, build)];
	let start = Event { order: OrderNo(1), issued: 1, what: What::Worked { values } };
	let r = Trace { n: Needs { values: flags }, t, e: seq![start, verdict(2, 2, 1, true)], h: facts() };
	let refused = Trace { e: seq![start, verdict(2, 2, 1, false)], ..r };
	let skipped = Trace { t: t.update(1, turn(Phase::Planning, 2, challenge)), ..r };
	let missing = Trace { t: t.update(2, turn(Phase::Building, 3, empty)), ..r };
	let repeated = Trace { t: t.update(2, t[0]), ..refused };
	reveal_with_fuel(sent, 4);
	reveal_with_fuel(count, 4);
	reveal_with_fuel(seen, 3);
	assert forall|j: int| 0 <= j < 2 implies #[trigger] edge(m, r, j) by { assert(j == 0 || j == 1); }
	assert(history(m, r));
	assert(r.e.take(2)[0].order == subject());
	assert(latest_result(r.e.take(2), subject()));
	assert(pending(sent(t, 3), r.e.take(2), 3));
	assert forall|q: int| !(#[trigger] pending(sent(missing.t, 3), missing.e.take(2), q)) by {
		if q == 1 || q == 2 { assert(missing.e.take(2)[q - 1].order.0 == q); }
	}
	assert(r.e.take(2)[1].order == OrderNo(2));
	let deps = seq![OrderNo(1), OrderNo(2)];
	assert forall|j: int| 0 <= j < 2 implies crate::validate::answered(r.e.take(2), #[trigger] deps[j], false) by {
		assert(j == 0 || j == 1);
	}
	assert(claim_outline(m, d.base, r, 2));
	assert(job(refused.t[2].orders@[0], d.base.make));
	let g = blank(crate::reviewed::slots(OrderNo(3), 3, true));
	let failed = Event { order: OrderNo(4), issued: 6, what: What::Failed };
	let checked = t.push(turn(Phase::Checking(g), 3, triple));
	let waiting = Trace {
		t: checked.push(turn(Phase::Draining(put_checks(g, failed)), 3, empty)),
		e: r.e.push(Event { order: OrderNo(3), issued: 3, what: What::Worked { values } }).push(failed),
		h: Facts { filled: r.h.filled.insert((3int, Role(1))), ..r.h }, ..r
	};
	let charged = Trace { t: checked.push(Turn {
		state: State { phase: Phase::Repairing, rounds: Rounds { limit: 3, used: 1 } }, orders: fix,
	}), ..waiting };
	reveal_with_fuel(sent, 6);
	assert forall|j: int| 0 <= j < 4 implies #[trigger] edge(m, waiting, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3);
	}
	assert(history(m, waiting));
	assert forall|j: int| 0 <= j < 4 implies #[trigger] route(d, r.n, waiting.t[j].state, waiting.e[j], waiting.t[j + 1]) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3);
	}
	if let Order::Work { after, .. } = plan@[0] { assert(after@ =~= Seq::<OrderNo>::empty()); }
	assert(first_plan(d, r.t[0]));
	assert(!route(d, charged.n, charged.t[3].state, charged.e[3], charged.t[4]));
	assert(!claim_reviewed_on_red(m, d, charged, 4));
	PlanCases { accepted: r, skipped, refused, missing, repeated, waiting, charged }
}

struct Choices {
	accepted: Trace,
	after_stop: Trace,
	paid: Trace,
	free_plan: Trace,
}

proof fn chosen(values: Vec<Val>, flags: Vec<Val>, plan: Vec<Order>, challenge: Vec<Order>,
	vote: Vec<Order>, build: Vec<Order>, replan: Vec<Order>) -> (cases: Choices)
	requires values.len() == 0, flags@ == seq![Val::Flag(false), Val::Flag(true), Val::Flag(true)],
		plan.len() == 1, job(plan@[0], ids(true).plan),
		challenge@ == seq![Order::Review { step: Step(14), role: Role(2), of: subject() }],
		vote@ == seq![question(decisions().plan_vote, subject())],
		build.len() == 1, job(build@[0], ids(true).make),
		build@[0] matches Order::Work { after, .. } && after@ == seq![subject(), OrderNo(2), OrderNo(3)],
		replan.len() == 1, job(replan@[0], ids(true).plan),
		replan@[0] matches Order::Work { after, .. } && after@ == seq![subject(), OrderNo(2), OrderNo(3)],
	ensures
		claim_reviewed_plan_accepted(decision_rules(), decisions(), cases.accepted, 3),
		!claim_reviewed_plan_accepted(decision_rules(), decisions(), cases.after_stop, 3),
		claim_reviewed_progress(decision_rules(), decisions(), cases.paid, 3),
		!claim_reviewed_progress(decision_rules(), decisions(), cases.free_plan, 3),
{
	let m = decision_rules();
	let d = decisions();
	let t = seq![turn(Phase::Planning, 2, plan), turn(Phase::Challenging(subject()), 2, challenge),
		turn(Phase::PlanDecision(subject()), 2, vote), turn(Phase::Building, 3, build)];
	let choice = |c: u32| Event { order: OrderNo(3), issued: 3, what: What::Decided { choice: c, by: Who(3) } };
	let start = Event { order: subject(), issued: 1, what: What::Worked { values } };
	let r = Trace { n: Needs { values: flags }, t, e: seq![start, verdict(2, 2, 1, true), choice(2)], h: facts() };
	let stopped = Trace { e: r.e.update(2, choice(1)), ..r };
	let paid = Trace { e: r.e.update(2, choice(3)), t: t.update(3, Turn {
		state: State { phase: Phase::Planning, rounds: Rounds { used: 1, limit: 2 } }, orders: replan,
	}), ..r };
	let free = Trace { t: t.update(3, turn(Phase::Planning, 2, replan)), ..paid };
	reveal_with_fuel(sent, 5);
	reveal_with_fuel(seen, 4);
	reveal_with_fuel(count, 5);
	assert(r.e.take(2)[0].order == subject() && paid.e.take(2)[0].order == subject());
	assert(latest_result(r.e.take(2), subject()) && latest_result(paid.e.take(2), subject()));
	assert forall|j: int| 0 <= j < 3 implies #[trigger] edge(m, r, j) && #[trigger] edge(m, paid, j) by {
		assert(j == 0 || j == 1 || j == 2);
	}
	assert(history(m, r) && history(m, paid));
	assert(r.e.take(3)[0].order == subject());
	assert(latest_result(r.e.take(3), subject()));
	assert(accepted(m, d, r, 3, build@[0]));
	assert(!accepted(m, d, stopped, 3, build@[0]));
	assert(!claim_reviewed_plan_accepted(m, d, stopped, 3));
	Choices { accepted: r, after_stop: stopped, paid, free_plan: free }
}

proof fn failed_trial(values: Vec<Val>, flags: Vec<Val>, merge: Vec<Order>, trial: Vec<Order>, fix: Vec<Order>, missing: Vec<Order>) -> (cases: (Trace, Trace))
	requires values.len() == 0, flags@ == seq![Val::Flag(false)],
		merge.len() == 1, job(merge@[0], ids(true).merge),
		trial@ == seq![Order::Review { step: Step(11), role: Role(2), of: OrderNo(1) }],
		fix.len() == 1, job(fix@[0], ids(true).fix),
		fix@[0] matches Order::Work { after, .. } && after@ == seq![OrderNo(1), OrderNo(2)],
		missing.len() == 1, job(missing@[0], ids(true).fix),
		missing@[0] matches Order::Work { after, .. } && after@ == seq![OrderNo(1)],
	ensures
		claim_reviewed_repairs(reviewed_model(), reviewed_profile(), cases.0, 2),
		!claim_reviewed_repairs(reviewed_model(), reviewed_profile(), cases.1, 2),
{
	let m = reviewed_model();
	let d = reviewed_profile();
	let t = seq![turn(Phase::Merging(subject()), 3, merge), turn(Phase::Trying(subject()), 3, trial), turn(Phase::Repairing, 3, fix)];
	let start = Event { order: OrderNo(1), issued: 1, what: What::Worked { values } };
	let h = Facts { filled: facts().filled.insert((1int, Role(4))), ..facts() };
	let r = Trace { n: Needs { values: flags }, t, e: seq![start, verdict(2, 2, 1, false)], h };
	let bad = Trace { t: t.update(2, turn(Phase::Repairing, 3, missing)), ..r };
	reveal_with_fuel(sent, 4);
	reveal_with_fuel(count, 4);
	assert forall|j: int| 0 <= j < 2 implies #[trigger] edge(m, r, j) by { assert(j == 0 || j == 1); }
	assert(history(m, r));
	assert(r.e.take(2)[0].order == subject());
	assert(latest_result(r.e.take(2), subject()));
	assert(job(bad.t[2].orders@[0], d.base.fix));
	assert(!claim_reviewed_repairs(m, d, bad, 2)) by {
		if claim_reviewed_repairs(m, d, bad, 2) {
			assert(bad.t[2].orders@[0] == missing@[0]);
			assert(bad.t[1].state.phase == Phase::Trying(subject()));
			if let Order::Work { after, .. } = missing@[0] {
				assert(after@.len() == 1);
				assert(seq![subject(), bad.e[1].order].len() == 2);
				assert(after@ != seq![subject(), bad.e[1].order]);
			}
		}
	}
	(r, bad)
}

proof fn merged(values: Vec<Val>, flags: Vec<Val>, draft: Vec<Order>, triple: Vec<Order>, pair: Vec<Order>,
	safety: Vec<Order>, repeat: Vec<Order>, merge: Vec<Order>, empty: Vec<Order>,
	concurrent: Vec<Order>) -> (cases: (Trace, Trace, Trace, Trace))
	requires values.len() == 0, flags@ == seq![Val::Flag(false)], empty.len() == 0,
		draft.len() == 1, job(draft@[0], ids(true).make),
		triple@ == check_orders(subject(), Some(Step(5)), Step(8), Step(9)),
		pair@ == review_orders(subject(), (Step(6), Role(2)), (Step(15), Role(5))),
		safety@ == seq![Order::Check { step: Step(7), of: subject() }],
		repeat@ == seq![Order::Check { step: Step(17), of: subject() }, safety@[0]],
		concurrent.len() == 2, uses(ids(true), concurrent@[0], subject()), concurrent@[1] == repeat@[0],
		merge.len() == 1, uses(ids(true), merge@[0], subject()),
	ensures
		claim_reviewed_all_required(reviewed_model(), reviewed_profile(), cases.0, 7),
		!claim_reviewed_all_required(reviewed_model(), reviewed_profile(), cases.1, 7),
		!claim_reviewed_all_required(reviewed_model(), reviewed_profile(), cases.2, 8),
		!claim_reviewed_all_required(reviewed_model(), reviewed_profile(), cases.3, 7),
{
	let m = reviewed_model();
	let d = reviewed_profile();
	let s = subject();
	let g = blank(crate::reviewed::slots(s, 1, true));
	let h = Facts {
		filled: set![(1int, Role(1)), (5int, Role(2)), (6int, Role(5))],
		ran: |q: OrderNo| if q.0 == 2 { 5u32 } else if q.0 == 3 { 8u32 } else if q.0 == 4 { 9u32 } else { 7u32 },
		bound: |c: u32| if c == 5 { 2int } else if c == 8 { 3int } else if c == 9 { 4int } else { 7int },
		..facts()
	};
	let start = Event { order: s, issued: 1, what: What::Worked { values } };
	let checks = Phase::Checking(g);
	let reviews = Phase::Reviewing(blank(crate::reviewed::slots(s, 4, false)));
	let r = Trace {
		n: Needs { values: flags }, h,
		t: seq![turn(Phase::Building, 3, draft), turn(checks, 3, triple), turn(checks, 3, empty),
			turn(checks, 3, empty), turn(reviews, 3, pair), turn(reviews, 3, empty),
			turn(Phase::Weighing(s), 3, safety), turn(Phase::Merging(s), 3, merge)],
		e: seq![start, check(2, 4, 1, true), check(3, 4, 1, true), check(4, 4, 1, true),
			verdict(5, 6, 1, true), verdict(6, 6, 1, true), check(7, 7, 1, true)],
	};
	let red = Trace { e: r.e.update(6, check(7, 7, 1, false)), ..r };
	reveal_with_fuel(sent, 10);
	reveal_with_fuel(seen, 9);
	assert forall|j: int| 0 <= j < 7 implies #[trigger] edge(m, r, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4 || j == 5 || j == 6);
	}
	assert(history(m, r));
	assert(r.e.take(7)[0].order == subject());
	assert(latest_result(r.e.take(7), s));
	assert(checks_passed(m, d, r, 7, s));
	assert(reviewed_result(m, d, r, 7, s));
	let o = sent(r.t, 8);
	assert forall|k: int| 0 <= k < o.len() && (#[trigger] o[k] matches Order::Check { step, of }
		&& of == s && (m.command)(step) == (m.command)(d.base.safe)) implies k == 6 by {
		assert(k == 0 || k == 1 || k == 2 || k == 3 || k == 4 || k == 5 || k == 6 || k == 7);
	}
	assert forall|k: int| 0 <= k < o.len() implies (#[trigger] o[k] matches Order::Check { step, of }
		==> current_pass(m, r, 7, step, s, k)) by {
		assert(k == 0 || k == 1 || k == 2 || k == 3 || k == 4 || k == 5 || k == 6 || k == 7);
		assert(k < 7 ==> r.e[k].order.0 == k + 1);
		assert forall|n: int| k < n < 7 implies (#[trigger] r.e[n]).order.0 != k + 1 by {
			once(m, r, k, n);
		}
	}
	assert(permission(m, d, r, 7, s));
	assert(!permission(m, d, red, 7, s));

	let together = Model {
		excludes: |a: Role, b: Role| (m.excludes)(a, b) && !(a == Role(5) && b == Role(2)),
		..m
	};
	let open = Trace { t: r.t.update(7, turn(Phase::Merging(s), 3, concurrent)), ..r };
	assert forall|j: int| 0 <= j < 7 implies #[trigger] edge(together, r, j) && #[trigger] edge(m, open, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4 || j == 5 || j == 6);
	}
	assert(history(together, r) && history(m, open));
	assert(!claim_reviewed_all_required(together, d, r, 7));
	assert(sent(open.t, 8)[8] == repeat@[0]);
	assert(!current_pass(m, open, 7, Step(17), s, 8)) by {
		assert forall|j: int| 0 <= j < 7 implies (#[trigger] open.e[j]).order.0 != 9 by {
			assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4 || j == 5 || j == 6);
		}
	}
	assert(!claim_reviewed_all_required(m, d, open, 7));

	let repeated = Trace {
		t: r.t.update(6, turn(Phase::Weighing(s), 3, repeat)),
		e: r.e.update(6, check(8, 8, 1, true)),
		h: Facts {
			actor: |q: OrderNo| if q.0 == 7 { 2int } else if q.0 == 8 { 7int } else { q.0 as int },
			ran: |q: OrderNo| if q.0 == 7 { 5u32 } else { (h.ran)(q) },
			..h
		},
		..r
	};
	let failed = Trace {
		t: repeated.t.take(7).push(turn(Phase::Weighing(s), 3, empty)).push(r.t[7]),
		e: r.e.take(6).push(check(7, 8, 1, false)).push(check(8, 8, 1, true)),
		..repeated
	};
	assert forall|j: int| 0 <= j < 7 implies #[trigger] edge(m, repeated, j) && (#[trigger] repeated.e[j]).order.0 != 7 by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4 || j == 5 || j == 6);
	}
	assert forall|j: int| 0 <= j < 8 implies #[trigger] edge(m, failed, j) && ((#[trigger] failed.e[j]).order.0 != 7 || j == 6) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4 || j == 5 || j == 6 || j == 7);
	}
	assert(history(m, repeated) && history(m, failed));
	assert(sent(repeated.t, 8)[6] == repeat@[0]);
	assert(sent(failed.t, 9)[6] == repeat@[0]);
	assert(!permission(m, d, failed, 8, s));
	assert(!permission(m, d, repeated, 7, s));
	(r, red, failed, repeated)
}

struct Judgments {
	authorized: Trace,
	stale: Trace,
	disabled: Trace,
	data_failed: Trace,
	data_unavailable: Trace,
	missing_sibling: Trace,
}

proof fn judged(values: Vec<Val>, flags: Vec<Val>, disabled: Vec<Val>, draft: Vec<Order>,
	triple: Vec<Order>, pair: Vec<Order>, risks: Vec<Order>, judge: Vec<Order>, merge: Vec<Order>,
	empty: Vec<Order>) -> (cases: Judgments)
	requires values.len() == 0, empty.len() == 0,
		flags@ == seq![Val::Flag(false), Val::Flag(true), Val::Flag(true)],
		disabled@ == seq![Val::Flag(false), Val::Flag(true), Val::Flag(false)],
		draft.len() == 1, job(draft@[0], ids(true).make),
		triple@ == check_orders(subject(), Some(Step(5)), Step(8), Step(9)),
		pair@ == review_orders(subject(), (Step(6), Role(2)), (Step(15), Role(5))),
		risks@ == check_orders(subject(), None, Step(7), Step(20)),
		judge@ == seq![Order::Review { step: Step(19), role: Role(6), of: subject() }],
		merge.len() == 1, uses(ids(true), merge@[0], subject()),
	ensures
		claim_reviewed_all_required(decision_rules(), decisions(), cases.authorized, 9),
		!claim_reviewed_all_required(decision_rules(), decisions(), cases.stale, 9),
		!claim_reviewed_all_required(decision_rules(), decisions(), cases.disabled, 9),
		!claim_reviewed_all_required(decision_rules(), decisions(), cases.data_failed, 9),
		!claim_reviewed_all_required(decision_rules(), decisions(), cases.data_unavailable, 9),
		!claim_reviewed_all_required(decision_rules(), decisions(), cases.missing_sibling, 8),
{
	let m = decision_rules();
	let d = decisions();
	let s = subject();
	let h = Facts {
		filled: set![(1int, Role(1)), (5int, Role(2)), (6int, Role(5)), (9int, Role(6))],
		ran: |q: OrderNo| if q.0 == 2 { 5u32 } else if q.0 == 3 { 8u32 } else if q.0 == 4 { 9u32 }
			else if q.0 == 8 { 20u32 } else { 7u32 },
		bound: |c: u32| if c == 5 { 2int } else if c == 8 { 3int } else if c == 9 { 4int }
			else if c == 20 { 8int } else { 7int },
		..facts()
	};
	let checks = Phase::Checking(blank(crate::reviewed::slots(s, 1, true)));
	let reviews = Phase::Reviewing(blank(crate::reviewed::slots(s, 4, false)));
	let group = Phase::RiskChecks(blank(crate::reviewed::slots(s, 6, false)));
	let start = Event { order: s, issued: 1, what: What::Worked { values } };
	let r = Trace {
		n: Needs { values: flags }, h,
		t: seq![turn(Phase::Building, 3, draft), turn(checks, 3, triple), turn(checks, 3, empty),
			turn(checks, 3, empty), turn(reviews, 3, pair), turn(reviews, 3, empty),
			turn(group, 3, risks), turn(group, 3, empty), turn(Phase::Judging(s), 3, judge),
			turn(Phase::Merging(s), 3, merge)],
		e: seq![start, check(2, 4, 1, true), check(3, 4, 1, true), check(4, 4, 1, true),
			verdict(5, 6, 1, true), verdict(6, 6, 1, true), check(8, 8, 1, true), check(7, 8, 1, false),
			verdict(9, 9, 1, true)],
	};
	let stale = Trace { h: Facts { target: |q: OrderNo| if q.0 == 9 { 0int } else { 1int }, ..h }, ..r };
	let off = Trace { n: Needs { values: disabled }, ..r };
	let failed = Trace { e: r.e.update(6, check(8, 8, 1, false)), ..r };
	let absent = Trace { e: r.e.update(6, Event { order: OrderNo(8), issued: 8, what: What::Failed }), ..r };
	let missing = Trace { t: r.t.take(7).push(r.t[8]).push(r.t[9]), e: r.e.take(7).push(r.e[8]), ..r };
	reveal_with_fuel(sent, 11);
	reveal_with_fuel(seen, 10);
	assert forall|j: int| 0 <= j < 9 implies #[trigger] edge(m, r, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3 || j == 4 || j == 5 || j == 6 || j == 7 || j == 8);
	}
	assert(history(m, r));
	assert(r.e.take(9)[0].order == s);
	assert(latest_result(r.e.take(9), s));
	assert(reviewed_result(m, d, r, 9, s));
	assert(risk_evidence(m, d, r, 9, s, false));
	assert(judge_approved(m, d, r, 9, s));
	let o = sent(r.t, 10);
	assert forall|k: int| 0 <= k < o.len() implies (#[trigger] o[k] matches Order::Check { step, of } ==> {
		&&& (m.command)(step) == (m.command)(d.base.safe) ==> k == 6
		&&& (m.command)(step) == (m.command)(d.data) ==> k == 7
		&&& required_check(m, d, step) || k == 7 ==> current_pass(m, r, 9, step, s, k)
	}) by {
		assert(k == 0 || k == 1 || k == 2 || k == 3 || k == 4 || k == 5 || k == 6 || k == 7 || k == 8 || k == 9);
		if let Order::Check { step, .. } = o[k] {
			if k != 6 {
				let j = if k == 7 { 6int } else { k };
				assert(r.e[j].order.0 == k + 1);
				assert forall|n: int| j < n < 9 implies (#[trigger] r.e[n]).order.0 != k + 1 by { once(m, r, j, n); }
				assert(current_pass(m, r, 9, step, s, k));
			}
		}
	}
	assert(o[7] == Order::Check { step: d.data, of: s });
	assert(permission(m, d, r, 9, s));
	assert(!permission(m, d, stale, 9, s));
	assert(!permission(m, d, off, 9, s));
	assert(!permission(m, d, failed, 9, s));
	assert(!permission(m, d, absent, 9, s));
	assert(!permission(m, d, missing, 8, s));
	Judgments { authorized: r, stale, disabled: off, data_failed: failed, data_unavailable: absent, missing_sibling: missing }
}

proof fn tried(values: Vec<Val>, flags: Vec<Val>, merge: Vec<Order>, checks: Vec<Order>, trial: Vec<Order>,
	done: Vec<Order>, empty: Vec<Order>) -> (cases: (Trace, Trace))
	requires values.len() == 0, flags@ == seq![Val::Flag(false)], empty.len() == 0,
		merge.len() == 1, job(merge@[0], ids(true).merge),
		checks@ == check_orders(subject(), None, Step(10), Step(16)),
		trial@ == seq![Order::Review { step: Step(11), role: Role(2), of: subject() }],
		done@ == seq![Order::End { outcome: Outcome::Done, of: Some(subject()) }],
	ensures
		claim_reviewed_confirmed(reviewed_model(), reviewed_profile(), cases.0, 4),
		!claim_reviewed_confirmed(reviewed_model(), reviewed_profile(), cases.1, 4),
{
	let m = reviewed_model();
	let d = reviewed_profile();
	let s = subject();
	let h = Facts {
		filled: set![(1int, Role(4)), (4int, Role(2))],
		ran: |q: OrderNo| if q.0 == 2 { 10u32 } else { 16u32 },
		bound: |c: u32| if c == 10 { 2int } else { 3int },
		..facts()
	};
	let start = Event { order: s, issued: 1, what: What::Worked { values } };
	let phase = Phase::Confirming(blank(crate::reviewed::slots(s, 1, false)));
	let r = Trace {
		n: Needs { values: flags }, h,
		t: seq![turn(Phase::Merging(s), 3, merge), turn(phase, 3, checks), turn(phase, 3, empty),
			turn(Phase::Trying(s), 3, trial), turn(Phase::Done, 3, done)],
		e: seq![start, check(2, 3, 1, true), check(3, 3, 1, true), verdict(4, 4, 1, true)],
	};
	let stale = Trace { e: r.e.update(3, verdict(4, 4, 2, true)), ..r };
	reveal_with_fuel(sent, 6);
	reveal_with_fuel(seen, 5);
	assert forall|j: int| 0 <= j < 4 implies #[trigger] edge(m, r, j) by {
		assert(j == 0 || j == 1 || j == 2 || j == 3);
	}
	assert(history(m, r));
	assert(r.e.take(4)[0].order == subject());
	assert(latest_result(r.e.take(4), s));
	assert(both_passed(m, d, r, 3, s));
	(r, stale)
}
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures out == 3
))]
pub fn reviewed_examples() -> usize {
	let values: Vec<Val> = Vec::new();
	let empty: Vec<Order> = Vec::new();
	let mut flags = Vec::new();
	flags.push(Val::Flag(false));
	let mut plan = Vec::new();
	plan.push(Order::Work { step: Step(1), role: Role(1), after: Vec::new() });
	let mut challenge = Vec::new();
	challenge.push(Order::Review { step: Step(14), role: Role(2), of: OrderNo(1) });
	let mut deps = Vec::new();
	deps.push(OrderNo(1));
	deps.push(OrderNo(2));
	let mut build = Vec::new();
	build.push(Order::Work { step: Step(2), role: Role(1), after: deps });
	let mut draft = Vec::new();
	draft.push(Order::Work { step: Step(2), role: Role(1), after: Vec::new() });
	let (_, fresh) = crate::reviewed::check_batch(OrderNo(3), 3, Some(Step(5)), Step(8), Step(9));
	let (_, triple) = crate::reviewed::check_batch(OrderNo(1), 1, Some(Step(5)), Step(8), Step(9));
	let (_, pair) = crate::reviewed::review_batch(OrderNo(1), 4, (Step(6), Role(2)), (Step(15), Role(5)));
	let mut safety = Vec::new();
	safety.push(Order::Check { step: Step(7), of: OrderNo(1) });
	let mut repeat = Vec::new();
	repeat.push(Order::Check { step: Step(17), of: OrderNo(1) });
	repeat.push(Order::Check { step: Step(7), of: OrderNo(1) });
	let mut after = Vec::new();
	after.push(OrderNo(1));
	let mut merge = Vec::new();
	merge.push(Order::Work { step: Step(4), role: Role(4), after });
	let mut concurrent = Vec::new();
	let mut dependency = Vec::new();
	dependency.push(OrderNo(1));
	concurrent.push(Order::Work { step: Step(4), role: Role(4), after: dependency });
	concurrent.push(Order::Check { step: Step(17), of: OrderNo(1) });
	let (_, checks) = crate::reviewed::check_batch(OrderNo(1), 1, None, Step(10), Step(16));
	let mut trial = Vec::new();
	trial.push(Order::Review { step: Step(11), role: Role(2), of: OrderNo(1) });
	let mut done = Vec::new();
	done.push(Order::End { outcome: Outcome::Done, of: Some(OrderNo(1)) });
	let mut findings = Vec::new();
	findings.push(OrderNo(1));
	findings.push(OrderNo(2));
	let mut fix = Vec::new();
	fix.push(Order::Work { step: Step(3), role: Role(1), after: findings });
	let mut one = Vec::new();
	one.push(OrderNo(1));
	let mut missing = Vec::new();
	missing.push(Order::Work { step: Step(3), role: Role(1), after: one });
	let mut consent = Vec::new();
	consent.push(Val::Flag(false));
	consent.push(Val::Flag(true));
	consent.push(Val::Flag(true));
	let mut disabled = Vec::new();
	disabled.push(Val::Flag(false));
	disabled.push(Val::Flag(true));
	disabled.push(Val::Flag(false));
	let mut vote = Vec::new();
	vote.push(Order::Decide { step: Step(18), role: Role(3), of: OrderNo(1) });
	let mut approved = Vec::new();
	approved.push(OrderNo(1));
	approved.push(OrderNo(2));
	approved.push(OrderNo(3));
	let mut start = Vec::new();
	start.push(Order::Work { step: Step(2), role: Role(1), after: approved });
	let mut again = Vec::new();
	again.push(OrderNo(1));
	again.push(OrderNo(2));
	again.push(OrderNo(3));
	let mut replan = Vec::new();
	replan.push(Order::Work { step: Step(1), role: Role(1), after: again });
	let (_, risks) = crate::reviewed::check_batch(OrderNo(1), 6, None, Step(7), Step(20));
	let mut judge = Vec::new();
	judge.push(Order::Review { step: Step(19), role: Role(6), of: OrderNo(1) });
	#[cfg(verus_only)]
	proof! {
		assert(flags@ =~= seq![Val::Flag(false)]);
		assert(deps@ =~= seq![OrderNo(1), OrderNo(2)]);
		assert(challenge@ =~= seq![challenge@[0]]);
		assert(safety@ =~= seq![safety@[0]]);
		assert(repeat@ =~= seq![repeat@[0], safety@[0]]);
		assert(trial@ =~= seq![trial@[0]]);
		assert(done@ =~= seq![done@[0]]);
		assert(after@ =~= seq![OrderNo(1)]);
		assert(findings@ =~= deps@);
		assert(one@ =~= after@);
		assert(consent@ =~= seq![Val::Flag(false), Val::Flag(true), Val::Flag(true)]);
		assert(disabled@ =~= seq![Val::Flag(false), Val::Flag(true), Val::Flag(false)]);
		assert(approved@ =~= seq![OrderNo(1), OrderNo(2), OrderNo(3)]);
		assert(again@ =~= approved@);
		assert(vote@ =~= seq![vote@[0]]);
		assert(judge@ =~= seq![judge@[0]]);
		chosen(values, consent, plan, challenge, vote, start, replan);
		judged(values, consent, disabled, draft, triple, pair, risks, judge, merge, empty);
		plans(values, flags, plan, challenge, build, empty, fresh, fix);
		failed_trial(values, flags, merge, trial, fix, missing);
		assert(dependency@ =~= after@);
		merged(values, flags, draft, triple, pair, safety, repeat, merge, empty, concurrent);
		tried(values, flags, merge, checks, trial, done, empty);
	}
	triple.len()
}
