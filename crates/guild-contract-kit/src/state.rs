#[cfg(verus_only)]
use vstd::prelude::*;

use crate::kit::*;

/// The outline assigns phase numbers. The payload shape determines the
/// number of opaque state words in a turn and in the following input.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Payload {
	Plain,
	Subject(OrderNo),
	Checking(Gate),
}

#[cfg(verus_only)]
verus! {
pub open spec fn optional(q: Option<OrderNo>) -> u64 {
	match q { Some(n) => n.0 as u64, None => 0 }
}

pub open spec fn mark(m: Mark) -> u64 {
	match m { Mark::Pending => 0, Mark::No => 1, Mark::Pass => 2, Mark::Yes(w) => (3 + w.0) as u64 }
}

pub open spec fn state_words(n: u32, r: Rounds, data: Payload) -> Seq<u64> {
	let prefix = seq![r.used as u64, r.limit as u64, n as u64];
	match data {
		Payload::Plain => prefix,
		Payload::Subject(q) => prefix + seq![q.0 as u64],
		Payload::Checking(g) => prefix + seq![g.b.of.0 as u64, optional(g.b.test),
			g.b.first.0 as u64, optional(g.b.second), mark(g.t), mark(g.a), mark(g.z)],
	}
}
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures out matches Some(n) ==> n == optional(q)
))]
fn optional_word(q: Option<OrderNo>) -> Option<u64> {
	match q {
		None => Some(0),
		Some(OrderNo(0)) => None,
		Some(n) => Some(n.0 as u64),
	}
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures optional(out) == n as u64
))]
fn optional_order(n: u32) -> Option<OrderNo> {
	if n == 0 { None } else { Some(OrderNo(n)) }
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures out == mark(m)
))]
fn mark_word(m: Mark) -> u64 {
	match m {
		Mark::Pending => 0,
		Mark::No => 1,
		Mark::Pass => 2,
		Mark::Yes(w) => 3 + w.0 as u64,
	}
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures out matches Some(m) ==> mark(m) == n
))]
fn read_mark(n: u64) -> Option<Mark> {
	match n {
		0 => Some(Mark::Pending),
		1 => Some(Mark::No),
		2 => Some(Mark::Pass),
		_ if n - 3 <= u32::MAX as u64 => Some(Mark::Yes(Who((n - 3) as u32))),
		_ => None,
	}
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures out matches Some(v) ==> v@ == state_words(n, r, data)
))]
pub fn encode_state(n: u32, r: Rounds, data: Payload) -> Option<Vec<u64>> {
	if n == 0 {
		return None;
	}
	let mut v = Vec::new();
	v.push(r.used as u64);
	v.push(r.limit as u64);
	v.push(n as u64);
	match data {
		Payload::Plain => (),
		Payload::Subject(q) => {
			if q.0 == 0 {
				return None;
			}
			v.push(q.0 as u64);
		}
		Payload::Checking(g) => {
			if g.b.of.0 == 0 || g.b.first.0 == 0 {
				return None;
			}
			v.push(g.b.of.0 as u64);
			v.push(optional_word(g.b.test)?);
			v.push(g.b.first.0 as u64);
			v.push(optional_word(g.b.second)?);
			v.push(mark_word(g.t));
			v.push(mark_word(g.a));
			v.push(mark_word(g.z));
		}
	}
	#[cfg(verus_only)]
	proof! { assert(v@ =~= state_words(n,r,data)); }
	Some(v)
}

#[cfg_attr(verus_only, verus_spec(out =>
	ensures out matches Some(s) ==> s.0 > 0 && words@ == state_words(s.0,s.1,s.2)
))]
pub fn decode_state(words: &[u64]) -> Option<(u32, Rounds, Payload)> {
	let max = u32::MAX as u64;
	if words.len() < 3 || words[0] > max || words[1] > max || words[2] == 0 || words[2] > max {
		return None;
	}
	let r = Rounds { used: words[0] as u32, limit: words[1] as u32 };
	let n = words[2] as u32;
	let data = match words.len() {
		3 => Payload::Plain,
		4 if words[3] != 0 && words[3] <= max => Payload::Subject(OrderNo(words[3] as u32)),
		10 => {
			if words[3] == 0 || words[3] > max || words[4] > max || words[5] == 0 || words[5] > max || words[6] > max {
				return None;
			}
			let b = Batch {
				of: OrderNo(words[3] as u32),
				test: optional_order(words[4] as u32),
				first: OrderNo(words[5] as u32),
				second: optional_order(words[6] as u32),
			};
			Payload::Checking(Gate { b, t: read_mark(words[7])?, a: read_mark(words[8])?, z: read_mark(words[9])? })
		}
		_ => return None,
	};
	#[cfg(verus_only)]
	proof! { assert(words@ =~= state_words(n,r,data)); }
	Some((n, r, data))
}
