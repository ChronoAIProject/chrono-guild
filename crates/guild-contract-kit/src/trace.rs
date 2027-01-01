use crate::kit::*;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg(verus_only)]
verus! {
use crate::outline::{Phase, State, confirming_phase, weighing_phase};
use crate::validate::{StepRule, valid_batch};

pub enum Principal { Actor(int), Owner(int) }

pub struct Facts {
	pub actor: spec_fn(OrderNo) -> int,
	pub owner: spec_fn(int) -> int,
	pub filled: Set<(int, Role)>,
	pub people: Set<int>,
	pub number: spec_fn(Principal) -> Who,
	pub key: spec_fn(Who) -> Principal,
	pub result: spec_fn(OrderNo) -> int,
	pub target: spec_fn(OrderNo) -> int,
	pub ran: spec_fn(OrderNo) -> u32,
	pub bound: spec_fn(u32) -> int,
	pub exit: spec_fn(OrderNo) -> int,
}

pub struct Model {
	pub phase_number: spec_fn(Phase) -> u32,
	pub follows: spec_fn(u32, u32) -> bool,
	pub in_state: spec_fn(u32, Step) -> bool,
	pub declared: spec_fn(Step, u32, Role) -> bool,
	pub limits: (u32, u32, u32),
	pub release_choice: spec_fn(Step) -> u32,
	pub valid: spec_fn(Needs) -> bool,
	pub output: spec_fn(Step, Seq<Val>) -> bool,
	pub command: spec_fn(Step) -> u32,
	pub owners: spec_fn(Role) -> bool,
	pub excludes: spec_fn(Role, Role) -> bool,
	pub human: spec_fn(Role) -> bool,
	pub choice: spec_fn(Step, u32) -> bool,
	pub initial: spec_fn(Needs, Turn<State>) -> bool,
	pub reacts: spec_fn(Needs, State, Event, Turn<State>) -> bool,
}

pub struct Trace {
	pub n: Needs,
	pub t: Seq<Turn<State>>,
	pub e: Seq<Event>,
	pub h: Facts,
}

pub open spec fn sent(t: Seq<Turn<State>>, n: int) -> Seq<Order>
	decreases n,
{
	if n <= 0 {
		Seq::empty()
	} else {
		sent(t, n - 1) + t[n - 1].orders@
	}
}

pub open spec fn pending(o: Seq<Order>, p: Seq<Event>, q: int) -> bool {
	&&& 1 <= q <= o.len() && !(o[q - 1] is End)
	&&& forall|k: int| 0 <= k < p.len() ==>
		(#[trigger] p[k]).order.0 != q
}

pub open spec fn who(m: Model, h: Facts, r: Role, a: int) -> Principal {
	if (m.owners)(r) {
		Principal::Owner((h.owner)(a))
	} else {
		Principal::Actor(a)
	}
}

pub open spec fn valid_by(m: Model, h: Facts, r: Role, a: int, by: Who) -> bool {
	let key = who(m, h, r, a);
	&&& (h.number)(key) == by && (h.key)(by) == key
	&&& h.filled.contains((a, r))
	&&& (m.human)(r) ==> h.people.contains(a)
}

pub open spec fn fits(m: Model, h: Facts, o: Order, e: Event) -> bool {
	let q = e.order;
	let a = (h.actor)(q);
	match (o, e.what) {
		(Order::End { .. }, _) => false,
		(_, What::Failed) => true,
		(Order::Work { step, role, .. }, What::Worked { values }) =>
			(m.output)(step, values@)
			&& h.filled.contains((a, role)),
		(Order::Check { step, of }, What::Checked { of: s, passed }) => {
			let c = (m.command)(step);
			s == of && (passed ==>
				(h.ran)(q) == c && a == (h.bound)(c)
				&& (h.exit)(q) == 0
				&& (h.target)(q) == (h.result)(of))
		},
		(Order::Review { role, of, .. },
			What::Reviewed { of: s, approved, by }) => {
			&&& s == of && valid_by(m, h, role, a, by)
			&&& approved ==>
				(h.target)(q) == (h.result)(of) &&
				forall|p: int, r: Role|
					#[trigger] h.filled.contains((p, r))
					&& (m.excludes)(role, r) ==>
						who(m, h, role, p) != who(m, h, role, a)
		},
		(Order::Decide { step, role, of },
			What::Decided { choice, by }) =>
			valid_by(m, h, role, a, by) && (h.target)(q) == (h.result)(of)
			&& (m.choice)(step, choice),
		_ => false,
	}
}

pub open spec fn latest_result(p: Seq<Event>, q: OrderNo) -> bool {
	crate::validate::latest_work(p, q)
}

pub proof fn retain_result(p: Seq<Event>, e: Event, q: OrderNo)
	requires latest_result(p, q), !(e.what is Worked),
	ensures latest_result(p.push(e), q),
{
	crate::validate::keep_subject(p, e, q, false);
}

pub open spec fn decision_target(h: Facts, p: Seq<Event>, of: OrderNo, q: OrderNo) -> bool {
	&&& (h.target)(q) == (h.result)(of)
	&&& crate::validate::latest_work(p, of)
}

pub open spec fn answers(m: Model, h: Facts, o: Seq<Order>, p: Seq<Event>, e: Event) -> bool {
	let q = e.order.0 as int;
	&&& e.issued == o.len()
	&&& pending(o, p, q)
	&&& fits(m, h, o[q - 1], e)
	&&& o[q - 1] matches Order::Decide { step, role, of } ==> {
		let escalation = (m.release_choice)(step) == 0;
		&&& !escalation || ((m.human)(role) && h.people.contains((h.actor)(e.order)))
		&&& (h.target)(e.order) == (h.result)(of)
		&&& crate::validate::recent(p, of, escalation)
	}
}

pub open spec fn edge(m: Model, r: Trace, i: int) -> bool {
	&&& answers(m, r.h, sent(r.t, i + 1), r.e.take(i), r.e[i])
	&&& (m.reacts)(r.n, r.t[i].state, r.e[i], r.t[i + 1])
}

pub open spec fn history(m: Model, r: Trace) -> bool {
	&&& (m.valid)(r.n)
	&&& r.t.len() == r.e.len() + 1
	&&& (m.initial)(r.n, r.t[0])
	&&& forall|i: int| 0 <= i < r.e.len() ==>
		#[trigger] edge(m, r, i)
}

pub proof fn every_edge(m: Model, r: Trace, i: int)
	requires history(m, r), 0 <= i < r.e.len(),
	ensures
		pending(sent(r.t, i + 1), r.e.take(i),
			r.e[i].order.0 as int),
		r.e[i].issued == sent(r.t, i + 1).len(),
		(m.reacts)(r.n, r.t[i].state, r.e[i], r.t[i + 1]),
		fits(m, r.h, sent(r.t, i + 1)[r.e[i].order.0 - 1], r.e[i]),
{
	assert(edge(m, r, i));
}

pub proof fn once(m: Model, r: Trace, i: int, j: int)
	requires history(m, r), 0 <= i < j < r.e.len(),
	ensures r.e[i].order != r.e[j].order,
{
	every_edge(m, r, j);
	assert(r.e.take(j)[i] == r.e[i]);
}

pub proof fn sent_prefix(t: Seq<Turn<State>>, i: int, j: int)
	requires 0 <= i <= j <= t.len(),
	ensures sent(t, i).is_prefix_of(sent(t, j)),
	decreases j - i,
{
	if i < j {
		sent_prefix(t, i, j - 1);
		assert forall|k: int| 0 <= k < sent(t, i).len()
			implies #[trigger] sent(t, i)[k] == sent(t, j)[k] by {
			assert(sent(t, i)[k] == sent(t, j - 1)[k]);
		}
	}
}

// The validator's accepted prefix consists exactly of the answers up to
// this turn, interpreted against the orders outstanding at each delivery.
pub proof fn received_prefix(m: Model, r: Trace, i: int)
	requires history(m, r), 0 <= i < r.t.len(),
	ensures crate::validate::received(m, r.h, sent(r.t, i), r.e.take(i)),
{
	let o = sent(r.t, i);
	let p = r.e.take(i);
	assert forall|j: int| 0 <= j < p.len() implies {
		let e = #[trigger] p[j];
		&&& e.issued <= o.len()
		&&& answers(m, r.h, o.take(e.issued as int), p.take(j), e)
	} by {
		assert(edge(m, r, j));
		sent_prefix(r.t, j + 1, i);
		assert(o.take(p[j].issued as int) =~= sent(r.t, j + 1));
		assert(p.take(j) =~= r.e.take(j));
	}
}

pub struct Ids {
	pub code: bool,
	pub confirm: bool,
	pub conditional: bool,
	pub repairs: u32,
	pub ask_before_merge: u32,
	pub safe: Step,
	pub deployed: Step,
	pub tester: (Step, Role),
	pub plan: (Step, Role),
	pub make: (Step, Role),
	pub fix: (Step, Role),
	pub merge: (Step, Role),
	pub test: Step,
	pub review: (Step, Role),
	pub vote: (Step, Role),
	pub ask: (Step, Role),
	pub yes: u32,
}

pub open spec fn job(o: Order, id: (Step, Role)) -> bool {
	o matches Order::Work { step, role, .. } && (step, role) == id
}

pub open spec fn count(o: Seq<Order>, id: (Step, Role)) -> nat
	decreases o.len(),
{
	if o.len() == 0 { 0 } else {
		count(o.drop_last(), id) + if job(o.last(), id) { 1nat } else { 0nat }
	}
}

pub open spec fn made(d: Ids, r: Trace, j: int) -> bool {
	let e = r.e[j];
	let o = sent(r.t, j + 1)[e.order.0 - 1];
	e.what is Worked && (job(o, d.make) || job(o, d.fix))
}

pub open spec fn latest(d: Ids, r: Trace, i: int, s: OrderNo) -> bool {
	exists|j: int| 0 <= j < i && #[trigger] made(d, r, j)
		&& r.e[j].order == s
		&& forall|k: int| j < k < i ==> !#[trigger] made(d, r, k)
}

pub open spec fn batch(d: Ids, r: Trace, u: int, b: Batch) -> bool {
	let n = sent(r.t, u).len();
	let a = r.t[u].orders@;
	let v = Order::Review { step: d.review.0, role: d.review.1, of: b.of };
	&&& u > 0 && made(d, r, u - 1) && r.e[u - 1].order == b.of
	&&& if d.code {
		&&& b.test is Some && (b.test->0).0 == n + 1
		&&& b.first.0 == n + 2
		&&& b.second is Some && (b.second->0).0 == n + 3
		&&& a == seq![Order::Check { step: d.test, of: b.of }, v, v]
	} else {
		b.test is None && b.second is None && b.first.0 == n + 1 && a == seq![v]
	}
}

pub open spec fn live(d: Ids, r: Trace, i: int, b: Batch) -> bool {
	latest(d, r, i, b.of)
	&& exists|u: int| 0 < u < i && #[trigger] batch(d, r, u, b)
}

pub open spec fn green(d: Ids, r: Trace, i: int, s: OrderNo) -> bool {
	exists|b: Batch| b.of == s && #[trigger] live(d, r, i, b)
		&& certified(b, r.e.take(i))
}

pub open spec fn question(id: (Step, Role), of: OrderNo) -> Order {
	Order::Decide { step: id.0, role: id.1, of }
}

pub open spec fn yes(d: Ids, r: Trace, i: int, s: OrderNo) -> bool {
	let u = i - 1;
	let e = r.e[u];
	&&& 0 < u && r.t[u].orders@ == seq![question(d.vote, s)]
	&&& r.t[u].state.phase == Phase::Deciding(s)
	&&& green(d, r, u, s) && e.order.0 == sent(r.t, u).len() + 1
	&&& e.what matches What::Decided { choice, .. } && d.yes != 0 && choice == d.yes
	&&& decision_target(r.h, r.e.take(u), s, e.order)
	&&& r.h.people.contains((r.h.actor)(e.order))
}

pub open spec fn findings(d: Ids, b: Batch) -> Seq<OrderNo> {
	if d.code { seq![b.of, b.test->0, b.first, b.second->0] }
	else { seq![b.of, b.first] }
}

pub open spec fn left(m: Mark) -> int {
	if m is Pending { 1 } else { 0 }
}

pub open spec fn code_rank(s: State) -> int {
	let n = 3 - s.rounds.used;
	match s.phase {
		Phase::Planning => 19,
		Phase::Building | Phase::Repairing => 4 * n + 6,
		Phase::Checking(g) => 4 * n + 2 + left(g.t) + left(g.a) + left(g.z),
		Phase::Deciding(_) => 2,
		Phase::Merging(_) | Phase::Asking => 1,
		_ => 0,
	}
}

pub open spec fn text_rank(s: State) -> int {
	let n = 2 - s.rounds.used;
	match s.phase {
		Phase::Building | Phase::Repairing => 2 * n + 3,
		Phase::Checking(g) => 2 * n + 1 + left(g.a),
		Phase::Deciding(_) | Phase::Asking => 1,
		_ => 0,
	}
}

pub open spec fn prior(r: Trace, i: int, q: OrderNo) -> bool {
	exists|j: int| 0 <= j < i && (#[trigger] r.e[j]).order == q
}

pub open spec fn allowed(d: Ids, r: Trace, i: int, o: Order) -> bool {
	match o {
		Order::Work { after, .. } => {
			&&& job(o, d.make) || job(o, d.fix)
				|| (d.code && (job(o, d.plan) || job(o, d.merge)))
			&&& forall|k: int| 0 <= k < after@.len() ==>
				prior(r, i, #[trigger] after@[k])
		},
		Order::Check { step, of } => d.code && step == d.test && latest(d, r, i, of),
		Order::Review { step, role, of } =>
			(step, role) == d.review && latest(d, r, i, of),
		Order::Decide { of, .. } => latest(d, r, i, of) && (o == question(d.vote, of) || o == question(d.ask, of)),
		Order::End { outcome: Outcome::Done, of } =>
			of is Some && prior(r, i, of->0),
		Order::End { of, .. } => of is None,
	}
}

pub open spec fn red(d: Ids, r: Trace, i: int, b: Batch) -> bool {
	let g = fold_gate(b, r.e.take(i));
	live(d, r, i, b) && complete(g) && !ready(g)
}

pub open spec fn release(d: Ids, o: Order) -> bool {
	if d.code { job(o, d.merge) }
	else { o matches Order::End { outcome: Outcome::Done, .. }}
}

pub open spec fn uses(d: Ids, o: Order, s: OrderNo) -> bool {
	if d.code {
		job(o, d.merge) && (o matches Order::Work { after, .. } && after@ == seq![s])
	} else {
		o == Order::End { outcome: Outcome::Done, of: Some(s) }
	}
}

pub open spec fn approved(m: Model, d: Ids, r: Trace, i: int, s: OrderNo, q: OrderNo) -> bool {
	let h = r.h;
	let a = (h.actor)(q);
	let v = d.review.1;
	let by = (h.number)(who(m, h, v, a));
	&&& seen(r.e.take(i)).contains((q, What::Reviewed { of: s, approved: true, by }))
	&&& valid_by(m, h, v, a, by) && (h.target)(q) == (h.result)(s)
	&&& forall|j: int| 0 <= j < i && #[trigger] made(d, r, j) ==> (h.actor)(r.e[j].order) != a
	&&& forall|p: int, w: Role| #[trigger] h.filled.contains((p, w))
		&& (m.excludes)(v, w) ==> who(m, h, v, p) != who(m, h, v, a)
}

pub open spec fn checked(m: Model, d: Ids, r: Trace, i: int, b: Batch) -> bool {
	let h = r.h;
	let q = b.test->0;
	let c = (m.command)(d.test);
	&&& b.test is Some
	&&& seen(r.e.take(i)).contains((q, What::Checked { of: b.of, passed: true }))
	&&& (h.ran)(q) == c && (h.actor)(q) == (h.bound)(c)
	&&& (h.exit)(q) == 0 && (h.target)(q) == (h.result)(b.of)
}

// The safety check is a separate decision about one already reviewed
// subject. Only an explicit false input can take the automatic branch.
pub open spec fn vote_required(d: Ids, n: Needs) -> bool {
	!d.conditional || !(1 <= d.ask_before_merge <= n.values.len()
		&& n.values@[d.ask_before_merge - 1] == Val::Flag(false))
}

pub open spec fn passed_on(m: Model, h: Facts, step: Step, of: OrderNo, e: Event) -> bool {
	let c = (m.command)(step);
	let q = e.order;
	&&& e.what == What::Checked { of, passed: true }
	&&& (h.ran)(q) == c && (h.actor)(q) == (h.bound)(c)
	&&& (h.exit)(q) == 0 && (h.target)(q) == (h.result)(of)
}

pub open spec fn merge_permission(m: Model, d: Ids, r: Trace, i: int, q: OrderNo) -> bool {
	let e = r.e[i - 1];
	let t = r.t[i - 1];
	let o = sent(r.t, i);
	&&& i > 0 && 1 <= q.0 <= o.len()
	&&& (job(o[q.0 - 1], d.make) || job(o[q.0 - 1], d.fix))
	&&& crate::validate::latest_work(r.e.take(i), q)
	&&& e.order.0 == o.len()
	&&& if t.state.phase == Phase::Deciding(q) {
		&&& t.orders@ == seq![question(d.vote, q)]
		&&& e.what matches What::Decided { choice, .. } && choice == d.yes
		&&& (r.h.target)(e.order) == (r.h.result)(q)
		&&& r.h.people.contains((r.h.actor)(e.order))
	} else {
		&&& !vote_required(d, r.n)
		&&& weighing_phase(t.state.phase) == Some(q)
		&&& t.orders@ == seq![Order::Check { step: d.safe, of: q }]
		&&& passed_on(m, r.h, d.safe, q, e)
		&&& green(d, r, i - 1, q)
		// Count orders, including checks alongside this merge. An alias
		// for the same command needs its own passing answer too.
		&&& forall|k: int| 0 <= k < sent(r.t, i + 1).len() &&
			(#[trigger] sent(r.t, i + 1)[k] matches Order::Check { step, of }
				&& of == q && (m.command)(step) == (m.command)(d.safe)) ==>
			exists|j: int| 0 <= j < i && (#[trigger] r.e[j]).order.0 == k + 1
				&& passed_on(m, r.h, d.safe, q, r.e[j])
	}
}

// promise person_where_needed For each merge a person chose “{release}” for the latest change, or no vote was required, its gate was green and every safe check on it passed.
pub open spec fn claim_person_where_needed(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	&&& d.code && d.confirm && d.conditional
	&&& d.yes != 0 && d.yes == (m.release_choice)(d.vote.0) && (m.choice)(d.vote.0, d.yes)
	&&& forall|j: int| 0 <= j < a.len() && job(#[trigger] a[j], d.merge) ==>
		exists|q: OrderNo| #[trigger] uses(d, a[j], q) && merge_permission(m, d, r, i, q)
}

// The deployment check and trial are sequential. Their order numbers and
// subjects come from the actual turns immediately after the merge.
pub open spec fn deployment(d: Ids, r: Trace, u: int, b: Batch) -> bool {
	let e = r.e[u - 1];
	let t = r.t[u];
	&&& 0 < u && e.what is Worked && e.order == b.of
	&&& job(sent(r.t, u)[e.order.0 - 1], d.merge)
	&&& e.order.0 == sent(r.t, u).len()
	&&& b.test is Some && (b.test->0).0 == e.order.0 + 1
	&&& b.first.0 == e.order.0 + 2 && b.second is None
	&&& confirming_phase(t.state.phase) == Some(blank(b))
	&&& t.orders@ == seq![Order::Check { step: d.deployed, of: b.of }]
}

pub open spec fn trial(m: Model, d: Ids, r: Trace, u: int, b: Batch) -> bool {
	let e = r.e[u - 1];
	let t = r.t[u];
	&&& u >= 2 && deployment(d, r, u - 1, b)
	&&& Some(e.order) == b.test && passed_on(m, r.h, d.deployed, b.of, e)
	&&& confirming_phase(t.state.phase) == Some(put(blank(b), e))
	&&& t.orders@ == seq![Order::Review { step: d.tester.0, role: d.tester.1, of: b.of }]
}

pub open spec fn independent_tester(m: Model, d: Ids, r: Trace, i: int, q: OrderNo) -> bool {
	let v = d.tester.1;
	let a = (r.h.actor)(q);
	&&& (m.excludes)(v, d.make.1) && (m.excludes)(v, d.fix.1) && (m.excludes)(v, d.merge.1)
	&&& forall|j: int| 0 <= j < i && #[trigger] made(d, r, j) ==>
		who(m, r.h, v, (r.h.actor)(r.e[j].order)) != who(m, r.h, v, a)
}

pub open spec fn confirmation(m: Model, d: Ids, r: Trace, i: int, q: OrderNo) -> bool {
	let e = r.e[i - 1];
	&&& i >= 3 && crate::validate::latest_work(r.e.take(i), q)
	&&& exists|b: Batch| #[trigger] trial(m, d, r, i - 1, b) && b.of == q && b.first == e.order
	&&& e.what matches What::Reviewed { of, approved, by } && of == q && approved
		&& valid_by(m, r.h, d.tester.1, (r.h.actor)(e.order), by)
	&&& (r.h.target)(e.order) == (r.h.result)(q)
	&&& independent_tester(m, d, r, i, e.order)
	&&& who(m, r.h, d.tester.1, (r.h.actor)(q)) != who(m, r.h, d.tester.1, (r.h.actor)(e.order))
}

// promise confirmed Done names the latest successful merge. The deployment check passed and a tester approved that exact result. The tester cannot be a maker, repairer or merger.
pub open spec fn claim_confirmed(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let t = r.t[i];
	let a = t.orders@;
	&&& d.code && d.confirm
	&&& (t.state.phase is Done || exists|j: int| 0 <= j < a.len()
		&& (#[trigger] a[j] matches Order::End { outcome: Outcome::Done, .. })) ==> {
		&&& t.state.phase is Done && a.len() == 1
		&&& a[0] matches Order::End { outcome: Outcome::Done, of: Some(q) } && confirmation(m, d, r, i, q)
	}
}

pub open spec fn confirmation_repair(m: Model, d: Ids, r: Trace, i: int, after: Seq<OrderNo>) -> bool {
	let e = r.e[i - 1];
	i >= 2 && exists|b: Batch| #![trigger deployment(d, r, i - 1, b)] #![trigger trial(m, d, r, i - 1, b)] {
		&&& crate::validate::latest_work(r.e.take(i), b.of)
		&&& (deployment(d, r, i - 1, b) && b.test == Some(e.order)
			&& e.what == What::Checked { of: b.of, passed: false }
			&& after == seq![b.of, e.order])
			|| (trial(m, d, r, i - 1, b) && b.first == e.order
				&& (e.what matches What::Reviewed { of, approved, .. } && of == b.of && !approved)
				&& after == seq![b.of, b.test->0, b.first])
	}
}

pub open spec fn confirm_rank(d: Ids, s: State) -> int {
	let n = 9 * (d.repairs - s.rounds.used);
	match s.phase {
		Phase::Planning => n + 11,
		Phase::Building | Phase::Repairing => n + 10,
		Phase::Checking(g) => n + 6 + left(g.t) + left(g.a) + left(g.z),
		Phase::Deciding(_) => n + 5,
		Phase::Merging(_) => n + 4,
		Phase::Asking => 1,
		_ => if weighing_phase(s.phase) is Some { n + 6 }
			else if let Some(g) = confirming_phase(s.phase) { n + 2 + left(g.t) }
			else { 0 },
	}
}

pub open spec fn rank(d: Ids, s: State) -> int {
	if d.confirm { confirm_rank(d, s) } else if d.code { code_rank(s) } else { text_rank(s) }
}

pub open spec fn stopped_turn(t: Turn<State>) -> bool {
	t.state.phase is Stopped && t.orders@ == seq![Order::End { outcome: Outcome::Stopped, of: None }]
}

pub open spec fn decision_refused(m: Model, r: Trace, i: int) -> bool {
	let e = r.e[i - 1];
	let o = sent(r.t, i)[e.order.0 - 1];
	i > 0 && (o matches Order::Decide { step, .. } &&
		((m.release_choice)(step) == 0 || !(e.what matches What::Decided { choice, .. }
			&& choice == (m.release_choice)(step))))
}

// promise outline After the first turn, each phase stays the same or follows a listed edge, including the final turn. Each non-End order uses an allowed step and role and refers to answered orders.
pub open spec fn claim_outline(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let t = r.t[i];
	let phase = (m.phase_number)(t.state.phase);
	let allow = |step: Step, rule: StepRule| {
		&&& (m.in_state)(phase, step)
		&&& match rule {
			StepRule::Work(role) => (m.declared)(step, 1, role),
			StepRule::Check => (m.declared)(step, 2, Role(0)),
			StepRule::Review(role) => (m.declared)(step, 3, role),
			StepRule::Decide(role) => (m.declared)(step, 4, role) && (m.release_choice)(step) != 0,
			StepRule::Escalate(role) => (m.declared)(step, 4, role) && (m.release_choice)(step) == 0
				&& (m.human)(role),
		}
	};
	&&& phase > 0
	&&& i > 0 ==> {
		let previous = (m.phase_number)(r.t[i - 1].state.phase);
		previous == phase || (m.follows)(previous, phase)
	}
	&&& valid_batch(allow, m.limits.0, m.limits.1, sent(r.t, i), r.e.take(i), t.orders@)
	&&& decision_refused(m, r, i) ==> t.orders@ == seq![Order::End { outcome: Outcome::Stopped, of: None }]
}

// promise start_order The first turn orders a plan for code or a draft for text. Code builds once on a successful plan.
pub open spec fn claim_start_order(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	let s = r.t[i].state;
	let p = r.e.take(i);
	&&& i == 0 ==> a.len() == 1 &&
		s.phase == (if d.code { Phase::Planning } else { Phase::Building })
	&&& d.code && i == 1 && p.last().what is Worked ==>
		a.len() == 1 && job(a[0], d.make) && s.phase is Building
	&&& forall|j: int| 0 <= j < a.len() ==> {
		let w = #[trigger] a[j];
		&&& i == 0 ==> job(w, if d.code { d.plan } else { d.make })
			&& (w matches Order::Work { after, .. } && after@.len() == 0)
		&&& d.code && job(w, d.plan) ==> i == 0
		&&& job(w, d.make) ==> if d.code {
			i == 1 && a.len() == 1 && r.e[0].what is Worked
			&& (w matches Order::Work { after, .. } && after@ == seq![r.e[0].order])
		} else { i == 0 }
	}
}

// promise fresh_gate Each successful version starts a fresh gate. While checking, it tracks answers for that latest version.
pub open spec fn claim_fresh_gate(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let s = r.t[i].state;
	let p = r.e.take(i);
	&&& i > 0 ==> (r.t[i - 1].state.phase matches Phase::Checking(g) ==> {
		let next = put(g, r.e[i - 1]);
		!complete(next) ==> s.phase == Phase::Checking(next) && r.t[i].orders@.len() == 0
	})
	&&& i > 0 && made(d, r, i - 1) ==>
		exists|b: Batch| #[trigger] batch(d, r, i, b)
			&& s.phase == Phase::Checking(blank(b))
	&&& d.confirm && i > 0 && p.last().what is Worked
		&& job(sent(r.t, i)[p.last().order.0 - 1], d.merge) ==>
		exists|b: Batch| #[trigger] deployment(d, r, i, b)
	&&& d.confirm ==> (confirming_phase(s.phase) matches Some(g) ==> {
		&&& crate::validate::latest_work(p, g.b.of)
		&&& deployment(d, r, i, g.b) || trial(m, d, r, i, g.b)
	})
	&&& s.phase matches Phase::Checking(g) ==> {
		&&& exists|u: int| 0 < u <= i && #[trigger] batch(d, r, u, g.b)
		&&& latest(d, r, i, g.b.of)
		&&& d.confirm ==> crate::validate::latest_work(p, g.b.of)
		&&& g == fold_gate(g.b, p) && !complete(g)
	}
}

// confirming repairs Each repair links the result and the issued findings of its failed gate. Both gates share {repairs}.
// promise repairs Each repair uses the subject and all findings from a failed gate. Code has at most three repairs and text at most two.
pub open spec fn claim_repairs(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	let s = r.t[i].state;
	let z = s.rounds;
	let o = sent(r.t, i + 1);
	let cap = if d.confirm { d.repairs as int } else if d.code { 3int } else { 2int };
	&&& z.limit == cap && z.used == count(o, d.fix) && z.used <= cap
	&&& forall|j: int| 0 <= j < a.len() && job(#[trigger] a[j], d.fix) ==>
		a.len() == 1 && (a[j] matches Order::Work { after, .. } && (
			(exists|b: Batch| #[trigger] red(d, r, i, b) && after@ == findings(d, b)
				&& (!d.confirm || crate::validate::latest_work(r.e.take(i), b.of)))
			|| (d.confirm && confirmation_repair(m, d, r, i, after@))))
}

// Recover the gate from the issued batch and the delivered answers. A
// phase can report those marks, but cannot decide which answers count.
pub open spec fn gate_response(d: Ids, r: Trace, i: int, b: Batch) -> bool {
	let old = r.t[i - 1].state;
	let a = r.t[i].orders@;
	let s = r.t[i].state;
	let p = r.e.take(i);
	let q = p.last().order;
	let x = fold_gate(b, p);
	let cap = if d.confirm { d.repairs as int } else if d.code { 3int } else { 2int };
	&&& b.test == Some(q) || b.first == q || b.second == Some(q)
	&&& old.phase matches Phase::Checking(g) ==> g == fold_gate(b, p.drop_last())
	&&& live(d, r, i, b)
	&&& !complete(fold_gate(b, p.drop_last()))
	&&& !complete(x) ==> a.len() == 0 && s.phase == Phase::Checking(x)
	&&& ready(x) ==> if d.confirm && !vote_required(d, r.n) {
		a == seq![Order::Check { step: d.safe, of: b.of }] && weighing_phase(s.phase) == Some(b.of)
	} else { d.yes != 0 && a == seq![question(d.vote, b.of)] && s.phase == Phase::Deciding(b.of) }
	&&& complete(x) && !ready(x) ==> if old.rounds.used < cap {
		a.len() == 1 && job(a[0], d.fix) && s.phase is Repairing
	} else { a == seq![question(d.ask, b.of)] && s.phase is Asking }
}

// confirming on_red The pre-merge gate waits for all three answers. A nonpass requests repair or help. A pass follows the voting rule. Safety nonpass requests a vote. Refused or failed decisions and answered handoffs stop the run.
// promise on_red A partial gate waits, a failed gate repairs or asks a person, and a passing gate asks for a vote. Refusal or escalation stops the run.
pub open spec fn claim_on_red(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	let s = r.t[i].state;
	let p = r.e.take(i);
	let cap = if d.confirm { d.repairs as int } else if d.code { 3int } else { 2int };
	let done = s.phase is Done;
	let stop = stopped_turn(r.t[i]);
	&&& (m.human)(d.ask.1)
	&&& decision_refused(m, r, i) ==> stop
	&&& i > 0 ==> {
		let old = r.t[i - 1].state;
		let answered_order = sent(r.t, i)[p.last().order.0 - 1];
		&&& match answered_order {
			Order::Check { step, of } if d.confirm && step == d.safe =>
				weighing_phase(old.phase) == Some(of),
			Order::Check { step, .. } if d.confirm && step == d.deployed =>
				confirming_phase(old.phase) is Some,
			Order::Review { step, .. } if d.confirm && step == d.tester.0 =>
				confirming_phase(old.phase) is Some,
			Order::Check { .. } | Order::Review { .. } => match old.phase {
				Phase::Checking(g) => gate_response(d, r, i, g.b),
				_ => exists|b: Batch| #[trigger] gate_response(d, r, i, b),
			},
			_ => !(old.phase is Checking),
		}
		&&& old.phase is Asking ==> stop
		&&& (sent(r.t, i)[p.last().order.0 - 1] matches Order::Decide { step, role, .. }
			&& (step, role) == d.ask) ==> stop
		&&& old.phase matches Phase::Deciding(q) ==> {
			if p.last().what matches What::Decided { choice, .. } && d.yes != 0 && choice == d.yes {
				&&& sent(r.t, i)[p.last().order.0 - 1] == question(d.vote, q)
				&&& d.yes == (m.release_choice)(d.vote.0)
				&&& a.len() == 1 && uses(d, a[0], q)
				&& if d.code { s.phase == Phase::Merging(q) } else { done }
			} else { stop }
		}
		&&& if d.confirm {
			let e = p.last();
			let prev = r.t[i - 1];
			let old_order = sent(r.t, i)[e.order.0 - 1];
			&&& old_order is Work && e.what is Failed ==> a == seq![question(d.ask, e.order)] && s.phase is Asking
			&&& weighing_phase(old.phase) matches Some(q) ==> {
				&&& !vote_required(d, r.n)
				&&& prev.orders@ == seq![Order::Check { step: d.safe, of: q }]
				&&& e.order.0 == sent(r.t, i).len()
				&&& if passed_on(m, r.h, d.safe, q, e) {
					s.phase == Phase::Merging(q) && a.len() == 1 && uses(d, a[0], q)
				} else { s.phase == Phase::Deciding(q) && a == seq![question(d.vote, q)] }
			}
			&&& old.phase is Merging && e.what is Worked ==>
				exists|b: Batch| #[trigger] deployment(d, r, i, b)
			&&& confirming_phase(old.phase) matches Some(g) ==> {
				let b = g.b;
				&&& deployment(d, r, i - 1, b) || trial(m, d, r, i - 1, b)
				&&& e.order.0 == sent(r.t, i).len()
				&&& if e.what is Failed {
					s.phase is Asking && a == seq![question(d.ask, b.of)]
				} else if e.what is Checked && passed_on(m, r.h, d.deployed, b.of, e) {
					trial(m, d, r, i, b)
				} else if e.what matches What::Reviewed { approved, .. } && approved {
					trial(m, d, r, i - 1, b) && done && a == seq![Order::End { outcome: Outcome::Done, of: Some(b.of) }]
				} else if old.rounds.used < cap {
					s.phase is Repairing && a.len() == 1 && job(a[0], d.fix)
				} else { s.phase is Asking && a == seq![question(d.ask, b.of)] }
			}
		} else {
			&&& old.phase is Merging && p.last().what is Worked ==> done
			&&& !(answered_order is Check || answered_order is Review) && p.last().what is Failed ==> stop
		}
	}
}

// promise test_before_merge Each merge depends only on the latest version with a passing check by the bound runner on that result.
pub open spec fn claim_test_before_merge(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	&&& forall|j: int| 0 <= j < a.len() && d.code && job(#[trigger] a[j], d.merge)
		==> exists|b: Batch| #[trigger] live(d, r, i, b)
			&& uses(d, a[j], b.of) && checked(m, d, r, i, b)
			&& (!d.confirm || crate::validate::latest_work(r.e.take(i), b.of))
}

// confirming independent_reviews Each merge needs two distinct eligible reviewers. Done needs a tester who is neither a maker, repairer nor merger. No reviewer whose approval counts made or repaired an earlier version.
// promise independent_reviews Release needs two distinct eligible reviewers for code or one for text. No reviewer whose approval counts made or repaired an earlier version.
pub open spec fn claim_independent_reviews(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	let p = r.e.take(i);
	let h = r.h;
	let v = d.review.1;
	&&& (m.excludes)(v, d.make.1) && (m.excludes)(v, d.fix.1)
	&&& d.confirm ==> claim_confirmed(m, d, r, i)
	&&& forall|j: int| 0 <= j < a.len() && release(d, #[trigger] a[j]) ==>
		exists|b: Batch| #[trigger] live(d, r, i, b) && uses(d, a[j], b.of)
		&& (!d.confirm || crate::validate::latest_work(p, b.of))
		&& certified(b, p) && approved(m, d, r, i, b.of, b.first)
		&& (!d.code || (b.second is Some
			&& approved(m, d, r, i, b.of, b.second->0)
			&& who(m, h, v, (h.actor)(b.first)) != who(m, h, v, (h.actor)(b.second->0))))
}

// promise person_said_yes A person chose “{release}” on the latest successful result immediately before release.
pub open spec fn claim_person_said_yes(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	&&& d.yes != 0 && d.yes == (m.release_choice)(d.vote.0) && (m.choice)(d.vote.0, d.yes)
	&&& forall|j: int| 0 <= j < a.len() && release(d, #[trigger] a[j]) ==>
		exists|q: OrderNo| #[trigger] uses(d, a[j], q) && yes(d, r, i, q)
}

// promise right_result Done names the last successful merge order referring to the latest change, or the latest draft.
pub open spec fn claim_right_result(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	let s = r.t[i].state;
	let o = sent(r.t, i + 1);
	let p = r.e.take(i);
	let done = s.phase is Done;
	&&& done ==> a.len() == 1 && (a[0] matches Order::End { outcome: Outcome::Done, .. })
	&&& forall|j: int| 0 <= j < a.len() ==>
		((#[trigger] a[j]) matches Order::End { outcome: Outcome::Done, of } ==> {
			let q = of->0;
			&&& of is Some && done
			&&& if d.code {
				&&& if d.confirm { crate::validate::latest_work(p, q) }
					else { i > 0 && p.last().order == q && p.last().what is Worked }
				&&& exists|x: OrderNo| #[trigger] latest(d, r, i, x)
					&& uses(d, o[q.0 - 1], x)
			} else { latest(d, r, i, q) }
		})
}

// promise frontier Open turns have pending work. A terminal turn emits just one end order with nothing pending or following.
pub open spec fn claim_frontier(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let a = r.t[i].orders@;
	let s = r.t[i].state;
	let o = sent(r.t, i + 1);
	let p = r.e.take(i);
	let done = s.phase is Done;
	let stop = s.phase is Stopped;
	let end = done || stop;
	&&& end ==> i == r.e.len() && a.len() == 1 && a[0] is End
		&& (stop <==> a[0] == Order::End { outcome: Outcome::Stopped, of: None })
	&&& !end ==> forall|j: int| 0 <= j < a.len() ==> !(#[trigger] a[j] is End)
	&&& !end <==> exists|q: int| #[trigger] pending(o, p, q)
}

// confirming progress Each answer lowers a nonnegative rank. The run takes at most {answers} answers and {orders} orders.
// promise progress Each answer lowers a nonnegative rank. Code takes at most 19 answers and 20 orders, text at most 7 answers and 8 orders.
pub open spec fn claim_progress(m: Model, d: Ids, r: Trace, i: int) -> bool {
	let s = r.t[i].state;
	let o = sent(r.t, i + 1);
	let lim = if d.confirm { 11 + 9 * d.repairs } else if d.code { 19int } else { 7int };
	let done = s.phase is Done;
	let stop = s.phase is Stopped;
	let end = done || stop;
	&&& 0 <= rank(d, s) <= lim - i
	&&& end <==> rank(d, s) == 0
	&&& i > 0 ==> rank(d, s) < rank(d, r.t[i - 1].state)
	&&& o.len() <= (if end { lim + 1 } else { lim })
}

pub open spec fn goals(m: Model, d: Ids, r: Trace, i: int) -> bool {
	&&& claim_outline(m, d, r, i)
	&&& claim_start_order(m, d, r, i)
	&&& claim_fresh_gate(m, d, r, i)
	&&& claim_repairs(m, d, r, i)
	&&& claim_on_red(m, d, r, i)
	&&& claim_test_before_merge(m, d, r, i)
	&&& claim_independent_reviews(m, d, r, i)
	&&& if d.conditional { claim_person_where_needed(m, d, r, i) } else { claim_person_said_yes(m, d, r, i) }
	&&& d.confirm ==> claim_confirmed(m, d, r, i)
	&&& claim_right_result(m, d, r, i)
	&&& claim_frontier(m, d, r, i)
	&&& claim_progress(m, d, r, i)
}
}

/// Whether this order can still receive an answer.
#[cfg_attr(verus_only, verus_spec(ok =>
	ensures ok == pending(orders@, events@, q.0 as int)
))]
pub fn is_pending(orders: &[Order], events: &[Event], q: OrderNo) -> bool {
	let n = q.0 as usize;
	if n == 0 || n > orders.len() || matches!(orders[n - 1], Order::End { .. }) {
		return false;
	}
	let mut i = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			i <= events.len(),
			forall|k: int| 0 <= k < i ==> (#[trigger] events@[k]).order.0 != q.0,
		decreases events.len() - i,
	))]
	while i < events.len() {
		if events[i].order.0 == q.0 {
			return false;
		}
		i += 1;
	}
	true
}
