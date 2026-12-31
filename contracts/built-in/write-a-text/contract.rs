use crate::kit::*;
use crate::outline::*;
use crate::trace::*;
#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_spec(out =>
    ensures out.state == (State { phase, rounds }), out.orders@ == seq![order]
))]
fn issue(phase: Phase, rounds: Rounds, order: Order) -> Turn<State> {
	let mut orders = Vec::new();
	orders.push(order);
	Turn { state: State { phase, rounds }, orders }
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures initial(n, out)
))]
pub fn start(n: Needs) -> Turn<State> {
	issue(Phase::Building, rounds(2), Order::Work { step: Step(1), role: Role(1), after: Vec::new() })
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures reacts(n, s, e, out)
))]
pub fn next(n: Needs, s: State, e: Event) -> Turn<State> {
	let z = s.rounds;
	match s.phase {
		Phase::Building | Phase::Repairing => {
			if let What::Worked { .. } = e.what {
				if e.issued < 4_294_967_295 {
					let b = Batch { of: e.order, test: None, first: OrderNo(e.issued + 1), second: None };
					let review = Order::Review { step: Step(2), role: Role(2), of: e.order };
					return issue(Phase::Checking(begin(b)), z, review);
				}
			}
		}
		Phase::Checking(g) => {
			let x = record(g, &e);
			if !settled(x) {
				return Turn { state: State { phase: Phase::Checking(x), rounds: z }, orders: Vec::new() };
			}
			let of = x.b.of;
			if opens(x) {
				return issue(Phase::Deciding(of), z, Order::Decide { step: Step(4), role: Role(3), of });
			}
			if let Some(more) = try_round(z) {
				let mut after = Vec::new();
				after.push(of);
				after.push(x.b.first);
				#[cfg(verus_only)]
				proof! { assert(after@ =~= seq![of, x.b.first]); }
				return issue(Phase::Repairing, more, Order::Work { step: Step(3), role: Role(1), after });
			}
			return issue(Phase::Asking, z, Order::Decide { step: Step(5), role: Role(3), of });
		}
		Phase::Deciding(q) => {
			if let What::Decided { choice: 1, .. } = e.what {
				return issue(Phase::Done, z, Order::End { outcome: Outcome::Done, of: Some(q) });
			}
		}
		_ => (),
	}
	// Both answers to the last question, refusal and failed work stop here.
	issue(Phase::Stopped, z, Order::End { outcome: Outcome::Stopped, of: None })
}

#[cfg(verus_only)]
verus! {
pub open spec fn writing(t: Turn<State>, step: Step, after: Seq<OrderNo>) -> bool {
	&&& t.orders@.len() == 1
	&&& t.orders@[0] matches Order::Work { step: w, role, after: a }
		&& w == step && role == Role(1) && a@ == after
}

pub open spec fn initial(n: Needs, t: Turn<State>) -> bool {
	&&& t.state.phase is Building
	&&& t.state.rounds == (Rounds { used: 0, limit: 2 })
	&&& writing(t, Step(1), seq![])
}

pub open spec fn reacts(n: Needs, s: State, e: Event, t: Turn<State>) -> bool {
	let p = t.state.phase;
	let z = t.state.rounds;
	let a = t.orders@;
	match s.phase {
		old if (old is Building || old is Repairing) && e.what is Worked && e.issued < 4_294_967_295 => {
			let b = Batch { of: e.order, test: None, first: OrderNo((e.issued + 1) as u32), second: None };
			&&& z == s.rounds && p == Phase::Checking(blank(b))
			&&& a == seq![Order::Review { step: Step(2), role: Role(2), of: e.order }]
		}
		Phase::Checking(g) => {
			let x = put(g, e);
			let of = x.b.of;
			if !complete(x) {
				z == s.rounds && p == Phase::Checking(x) && a.len() == 0
			} else if ready(x) {
				z == s.rounds && p == Phase::Deciding(of) && a == seq![question(ids().vote, of)]
			} else if let Some(more) = grant(s.rounds) {
				z == more && p is Repairing && writing(t, Step(3), seq![of, x.b.first])
			} else {
				z == s.rounds && p is Asking && a == seq![Order::Decide { step: Step(5), role: Role(3), of }]
			}
		}
		Phase::Deciding(q) if e.what matches What::Decided { choice: 1, .. } => {
			&&& z == s.rounds && p is Done
			&&& a == seq![Order::End { outcome: Outcome::Done, of: Some(q) }]
		}
		_ => {
			&&& z == s.rounds && p is Stopped
			&&& a == seq![Order::End { outcome: Outcome::Stopped, of: None }]
		}
	}
}

// One answer consumes the only outstanding order. Drafts and reviews
// alternate, so their positions also give the number of revisions used.
spec fn shape(t: Turn<State>, i: int) -> bool {
	let a = t.orders@;
	let z = t.state.rounds;
	let phase_ok = match t.state.phase {
		phase if phase is Building || phase is Repairing => {
			i == 2 * z.used && (job(a[0], ids().make) || job(a[0], ids().fix))
		},
		Phase::Checking(g) => {
			&&& i == 2 * z.used + 1 && g.b.first.0 == i + 1
			&&& g.b.test is None && g.b.second is None && g.a is Pending
			&&& a == seq![Order::Review { step: Step(2), role: Role(2), of: g.b.of }]
		},
		Phase::Deciding(q) => a == seq![question(ids().vote, q)],
		Phase::Asking => a[0] is Decide,
		Phase::Done | Phase::Stopped => a[0] is End,
		_ => false,
	};
	phase_ok && a.len() == 1 && z.limit == 2 && z.used <= 2
}

proof fn serial(r: Trace, i: int)
	requires history(model(), r), (0 <= i < r.t.len()),
	ensures
		shape(r.t[i], i),
		sent(r.t, i).len() == i,
		sent(r.t, i + 1).len() == i + 1,
		sent(r.t, i + 1)[i] == r.t[i].orders@[0],
		forall|k: int| 0 <= k < i ==> (#[trigger] r.e[k]).order.0 == k + 1,
	decreases i,
{
	if i > 0 {
		let j = i - 1;
		serial(r, j);
		every_edge(model(), r, j);
		let q = r.e[j].order.0 as int;
		if q < i {
			assert(r.e.take(j)[q - 1] == r.e[q - 1]);
		}
		assert(q == i);
		assert forall|k: int| 0 <= k < i implies (#[trigger] r.e[k]).order.0 == k + 1 by {
			if k < j { assert(r.e[k].order.0 == k + 1); }
		}
		if let Phase::Checking(g) = r.t[j].state.phase {
			assert(complete(put(g, r.e[j])));
		}
	}
}

// Recover the step, the answer to it and the actual transition at this index.
proof fn transition(r: Trace, i: int)
	requires history(model(), r), (0 < i < r.t.len()),
	ensures
		shape(r.t[i - 1], i - 1),
		r.e[i - 1].order.0 == i && r.e[i - 1].issued == i,
		fits(model(), r.h, r.t[i - 1].orders@[0], r.e[i - 1]),
		reacts(r.n, r.t[i - 1].state, r.e[i - 1], r.t[i]),
		made(ids(), r, i - 1) <==> r.e[i - 1].what is Worked,
		r.t[i - 1].state.phase matches Phase::Checking(g) ==> complete(put(g, r.e[i - 1])),
{
	serial(r, i);
	serial(r, i - 1);
	every_edge(model(), r, i - 1);
}

// A review immediately follows the work that supplied its subject.
proof fn reading(r: Trace, i: int, g: Gate)
	requires history(model(), r), (0 <= i < r.t.len()), r.t[i].state.phase == Phase::Checking(g),
	ensures
		i > 0, batch(ids(), r, i, g.b),
		latest(ids(), r, i, g.b.of),
		g == blank(g.b),
{
	if i > 0 { transition(r, i); }
	serial(r, i);
	assert(made(ids(), r, i - 1));
}

// The review and, if present, the vote cannot replace the draft.
proof fn current(r: Trace, u: int, i: int, b: Batch)
	requires
		history(model(), r), 0 < u < i < r.t.len(), batch(ids(), r, u, b),
		forall|k: int| u <= k < i ==> !#[trigger] made(ids(), r, k),
	ensures live(ids(), r, i, b),
{
	assert(made(ids(), r, u - 1));
	assert(latest(ids(), r, i, b.of));
}

proof fn fresh_fold(b: Batch, es: Seq<Event>)
	requires
		b.test is None, b.second is None,
		forall|k: int| 0 <= k < es.len() ==> (#[trigger] es[k]).order.0 < b.first.0,
	ensures fold_gate(b, es) == blank(b),
	decreases es.len(),
{
	if es.len() > 0 {
		assert forall|k: int| 0 <= k < es.drop_last().len()
			implies (#[trigger] es.drop_last()[k]).order.0 < b.first.0 by {
			assert(es.drop_last()[k] == es[k]);
		}
		fresh_fold(b, es.drop_last());
	}
}

proof fn new_gate(r: Trace, i: int, g: Gate)
	requires history(model(), r), (0 <= i < r.t.len()), r.t[i].state.phase == Phase::Checking(g),
	ensures g == fold_gate(g.b, r.e.take(i)),
{
	serial(r, i);
	reading(r, i, g);
	assert forall|k: int| 0 <= k < i implies (#[trigger] r.e.take(i)[k]).order.0 < g.b.first.0 by {
		assert(r.e.take(i)[k] == r.e[k]);
	}
	fresh_fold(g.b, r.e.take(i));
}

// The only answer since opening this review is the one that settles it.
proof fn reviewed(r: Trace, i: int, g: Gate)
	requires history(model(), r), (0 < i < r.t.len()), r.t[i - 1].state.phase == Phase::Checking(g),
	ensures
		batch(ids(), r, i - 1, g.b),
		live(ids(), r, i, g.b),
		g == fold_gate(g.b, r.e.take(i).drop_last()), !complete(g),
		fold_gate(g.b, r.e.take(i)) == put(g, r.e[i - 1]),
		ready(put(g, r.e[i - 1])) ==> certified(g.b, r.e.take(i)),
		!ready(put(g, r.e[i - 1])) ==> red(ids(), r, i, g.b),
{
	transition(r, i);
	reading(r, i - 1, g);
	current(r, i - 1, i, g.b);
	new_gate(r, i - 1, g);
	let p = r.e.take(i);
	assert(p.drop_last() =~= r.e.take(i - 1));
	assert(fold_gate(g.b, p) == put(g, r.e[i - 1]));
	gate_law(g.b, p);
}

// A vote can only follow an approval of the subject of this review.
proof fn voting(r: Trace, u: int, q: OrderNo)
	requires history(model(), r), 0 <= u < r.t.len(), r.t[u].state.phase == Phase::Deciding(q),
	ensures
		u > 0,
		r.t[u - 1].state.phase matches Phase::Checking(g) && g.b.of == q
			&& batch(ids(), r, u - 1, g.b) && ready(put(g, r.e[u - 1]))
			&& certified(g.b, r.e.take(u)),
		green(ids(), r, u, q),
{
	if u > 0 { transition(r, u); }
	if let Phase::Checking(g) = r.t[u - 1].state.phase {
		reviewed(r, u, g);
		assert(live(ids(), r, u, g.b));
	}
}

// promise outline
pub proof fn outline(r: Trace, i: int)
	requires history(model(), r), (0 <= i < r.t.len()),
	ensures claim_outline(model(), ids(), r, i),
{
	serial(r, i);
	progress(r, i);
	frontier(r, i);
	start_order(r, i);
	let p = r.e.take(i);
	let o = sent(r.t, i + 1);
	assert forall|q: int| #[trigger] pending(o, p, q) implies q == i + 1 by {
		if q <= i { assert(p[q - 1] == r.e[q - 1]); }
	}
	if i > 0 {
		transition(r, i);
		serial(r, i - 1);
		assert(p[i - 1] == r.e[i - 1]);
		if let Phase::Checking(g) = r.t[i - 1].state.phase {
			reading(r, i - 1, g);
			assert(p[i - 2] == r.e[i - 2]);
		}
		if let Order::End { outcome: Outcome::Done, .. } = r.t[i].orders@[0] {
			right_result(r, i);
			if let Phase::Deciding(q) = r.t[i - 1].state.phase {
				voting(r, i - 1, q);
				transition(r, i - 1);
				assert(p[i - 2] == r.e[i - 2]);
				assert(p[i - 3] == r.e[i - 3]);
			}
		}
	}
}

// promise start_order
pub proof fn start_order(r: Trace, i: int)
	requires history(model(), r), (0 <= i < r.t.len()),
	ensures claim_start_order(model(), ids(), r, i),
{
	if i > 0 { transition(r, i); }
}

// promise fresh_gate
pub proof fn fresh_gate(r: Trace, i: int)
	requires history(model(), r), (0 <= i < r.t.len()),
	ensures claim_fresh_gate(model(), ids(), r, i),
{
	if i > 0 { transition(r, i); }
	if let Phase::Checking(g) = r.t[i].state.phase {
		reading(r, i, g);
		new_gate(r, i, g);
		assert(batch(ids(), r, i, g.b));
	}
}

// promise repairs
pub proof fn repairs(r: Trace, i: int)
	requires history(model(), r), (0 <= i < r.t.len()),
	ensures claim_repairs(model(), ids(), r, i),
	decreases i,
{
	serial(r, i);
	let o = sent(r.t, i + 1);
	assert(o.drop_last() =~= sent(r.t, i));
	if i > 0 {
		repairs(r, i - 1);
		transition(r, i);
		if let Phase::Checking(g) = r.t[i - 1].state.phase {
			reviewed(r, i, g);
		}
	} else {
		assert(count(sent(r.t, i), ids().fix) == 0);
	}
}

// promise on_red
pub proof fn on_red(r: Trace, i: int)
	requires history(model(), r), (0 <= i < r.t.len()),
	ensures claim_on_red(model(), ids(), r, i),
{
	if i > 0 {
		transition(r, i);
		assert(r.e.take(i).last() == r.e[i - 1]);
		if let Phase::Checking(g) = r.t[i - 1].state.phase {
			reviewed(r, i, g);
		}
		// A decision consumes the last unit of rank.
		outline(r, i);
		serial(r, i - 1);
		right_result(r, i);
		progress(r, i);
		frontier(r, i);
	}
}

// promise independent_reviews
pub proof fn independent_reviews(r: Trace, i: int)
	requires history(model(), r), (0 <= i < r.t.len()),
	ensures claim_independent_reviews(model(), ids(), r, i),
{
	if i > 0 {
		transition(r, i);
		right_result(r, i);
		let u = i - 1;
		if let Phase::Deciding(q) = r.t[u].state.phase {
			voting(r, u, q);
			transition(r, u);
			if let Phase::Checking(g) = r.t[u - 1].state.phase {
				let b = g.b;
				current(r, u - 1, i, b);
				let h = r.h;
				let a = (h.actor)(b.first);
				let v = ids().review.1;
				let by = (h.number)(who(model(), h, v, a));
				let review = What::Reviewed { of: q, approved: true, by };
				assert(r.e[u - 1].what == review);
				assert(r.e.take(i)[u - 1] == r.e[u - 1]);
				seen_iff(r.e.take(i), b.first, review);
				assert(seen(r.e.take(i)).contains((b.first, review)));
				assert(certified(b, r.e.take(i)));
				assert forall|j: int| 0 <= j < i && #[trigger] made(ids(), r, j)
					implies h.filled.contains(((h.actor)(r.e[j].order), Role(1))) by {
					every_edge(model(), r, j);
				}
				assert(live(ids(), r, i, b));
			}
		}
	}
}

// promise person_said_yes
pub proof fn person_said_yes(r: Trace, i: int)
	requires history(model(), r), (0 <= i < r.t.len()),
	ensures claim_person_said_yes(model(), ids(), r, i),
{
	if i > 0 {
		transition(r, i);
		right_result(r, i);
		let u = i - 1;
		if let Phase::Deciding(q) = r.t[u].state.phase {
			voting(r, u, q);
			serial(r, u);
			assert(edge(model(), r, u));
			assert(decision_target(r.h, r.e.take(u), q, r.e[u].order));
			if release(ids(), r.t[i].orders@[0]) {
				assert(uses(ids(), r.t[i].orders@[0], q));
			}
		}
	}
}

// promise right_result
pub proof fn right_result(r: Trace, i: int)
	requires history(model(), r), (0 <= i < r.t.len()),
	ensures claim_right_result(model(), ids(), r, i),
{
	if i > 0 {
		transition(r, i);
		let u = i - 1;
		if let Phase::Deciding(q) = r.t[u].state.phase {
			voting(r, u, q);
			transition(r, u);
			if let Phase::Checking(g) = r.t[u - 1].state.phase {
				current(r, u - 1, i, g.b);
			}
		}
	}
}

// promise frontier
pub proof fn frontier(r: Trace, i: int)
	requires history(model(), r), (0 <= i < r.t.len()),
	ensures claim_frontier(model(), ids(), r, i),
{
	serial(r, i);
	let o = sent(r.t, i + 1);
	let p = r.e.take(i);
	assert forall|q: int| #[trigger] pending(o, p, q) implies q == i + 1 by {
		if q <= i { assert(p[q - 1] == r.e[q - 1]); }
	}
	if o[i] is End {
		if i > 0 { transition(r, i); }
		if i < r.e.len() { every_edge(model(), r, i); }
	} else {
		assert forall|k: int| 0 <= k < p.len() implies (#[trigger] p[k]).order.0 != i + 1 by {
			assert(p[k] == r.e[k]);
		}
		assert(pending(o, p, i + 1));
	}
}

// promise progress
pub proof fn progress(r: Trace, i: int)
	requires history(model(), r), (0 <= i < r.t.len()),
	ensures claim_progress(model(), ids(), r, i),
	decreases i,
{
	serial(r, i);
	if i > 0 {
		transition(r, i);
		progress(r, i - 1);
	}
}
}
