//! An event or turn occupies one whole frame of little-endian words.
//! Encoders return `None` if the frame exceeds [`MAX_BYTES`]. Decoders also reject
//! unknown tags, out-of-range fields, missing data and trailing bytes.

#[cfg(verus_only)]
use vstd::prelude::*;

use crate::kit::*;

/// The engine accepts at most 64 KiB in either direction.
#[cfg_attr(verus_only, verus_verify)]
pub const MAX_BYTES: usize = 65_536;

#[cfg(verus_only)]
verus! {
use vstd::bytes::spec_u64_to_le_bytes as le;
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures
		o is Some <==> *old(at) + 8 <= b.len(),
		o matches Some(x) ==> *final(at) == *old(at) + 8 && *final(at) <= b.len()
			&& b@.take(*final(at) as int) == b@.take(*old(at) as int) + le(x),
))]
fn read_word(b: &[u8], at: &mut usize) -> Option<u64> {
	let i = *at;
	if i > b.len() || b.len() - i < 8 {
		return None;
	}
	*at += 8;
	let bytes = [b[i], b[i + 1], b[i + 2], b[i + 3], b[i + 4], b[i + 5], b[i + 6], b[i + 7]];
	let x = u64::from_le_bytes(bytes);
	#[cfg(verus_only)]
	proof! {
		vstd::bytes::lemma_auto_spec_u64_to_from_le_bytes();
		assert(le(x) == bytes@);
		assert(b@.take(i + 8) =~= b@.take(i as int) + bytes@);
	}
	Some(x)
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures
		o is Some <==> old(b).len() + 8 <= MAX_BYTES,
		o is Some ==> final(b).len() == old(b).len() + 8 && final(b)@ == old(b)@ + le(x),
))]
fn write_word(b: &mut Vec<u8>, x: u64) -> Option<()> {
	if b.len() > MAX_BYTES - 8 {
		return None;
	}
	// Verus has a specification for from_le_bytes but none for to_le_bytes.
	let bytes = [
		(x & 0xff) as u8,
		((x >> 8) & 0xff) as u8,
		((x >> 16) & 0xff) as u8,
		((x >> 24) & 0xff) as u8,
		((x >> 32) & 0xff) as u8,
		((x >> 40) & 0xff) as u8,
		((x >> 48) & 0xff) as u8,
		((x >> 56) & 0xff) as u8,
	];
	b.extend_from_slice(&bytes);
	#[cfg(verus_only)]
	proof! {
		vstd::bytes::spec_u64_to_le_bytes_to_open(x);
		assert(le(x) =~= bytes@);
	}
	Some(())
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(n) ==> *final(at) == *old(at) + 8 && *final(at) <= b.len()
		&& b@.take(*final(at) as int) == b@.take(*old(at) as int) + le(n as u64)
))]
fn read_u32(b: &[u8], at: &mut usize) -> Option<u32> {
	let x = read_word(b, at)?;
	if x > u32::MAX as u64 { None } else { Some(x as u32) }
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(flag) ==> *final(at) == *old(at) + 8 && *final(at) <= b.len()
		&& b@.take(*final(at) as int) == b@.take(*old(at) as int) + le(flag as u64)
))]
fn read_flag(b: &[u8], at: &mut usize) -> Option<bool> {
	match read_word(b, at)? {
		0 => Some(false),
		1 => Some(true),
		_ => None,
	}
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(n) ==> *final(at) == *old(at) + 8 && *final(at) + 8 * n <= b.len()
		&& b@.take(*final(at) as int) == b@.take(*old(at) as int) + le(n as u64)
))]
fn read_count(b: &[u8], at: &mut usize) -> Option<usize> {
	let n = read_word(b, at)?;
	if n > ((b.len() - *at) / 8) as u64 { None } else { Some(n as usize) }
}

#[cfg(verus_only)]
verus! {
pub open spec fn fields<T>(items: Seq<T>, field: spec_fn(T) -> Seq<u8>) -> Seq<u8>
	decreases items.len(),
{
	if items.len() == 0 { Seq::empty() }
	else { fields(items.drop_last(), field) + field(items.last()) }
}

pub open spec fn value_bytes(v: Val) -> Seq<u8> {
	match v {
		Val::Number(n) => le(0) + le(n as u64),
		Val::Flag(f) => le(1) + le(f as u64),
		Val::Choice(c) => le(2) + le(c as u64),
		Val::Hidden => le(3),
	}
}

pub open spec fn event_bytes(e: Event) -> Seq<u8> {
	le(e.order.0 as u64) + le(e.issued as u64) + match e.what {
		What::Worked { values } => le(0) + le(values.len() as u64) + fields(values@, |x| value_bytes(x)),
		What::Checked { of, passed } => le(1) + le(of.0 as u64) + le(passed as u64),
		What::Reviewed { of, approved, by } => le(2) + le(of.0 as u64) + le(approved as u64) + le(by.0 as u64),
		What::Decided { choice, by } => le(3) + le(choice as u64) + le(by.0 as u64),
		What::Failed => le(4),
	}
}
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o is Some ==> final(b).len() <= MAX_BYTES && final(b)@ == old(b)@ + value_bytes(*v)
))]
fn write_value(b: &mut Vec<u8>, v: &Val) -> Option<()> {
	match *v {
		Val::Number(n) => {
			write_word(b, 0)?;
			write_word(b, n as u64)
		}
		Val::Flag(f) => {
			write_word(b, 1)?;
			write_word(b, f as u64)
		}
		Val::Choice(c) => {
			write_word(b, 2)?;
			write_word(b, c as u64)
		}
		Val::Hidden => write_word(b, 3),
	}
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(v) ==> *final(at) <= b.len()
		&& b@.take(*final(at) as int) == b@.take(*old(at) as int) + value_bytes(v)
))]
fn read_value(b: &[u8], at: &mut usize) -> Option<Val> {
	Some(match read_word(b, at)? {
		0 => {
			let x = read_word(b, at)?;
			#[cfg(verus_only)]
			proof! { assert((x as i64) as u64 == x) by(bit_vector); }
			Val::Number(x as i64)
		}
		1 => Val::Flag(read_flag(b, at)?),
		2 => Val::Choice(read_u32(b, at)?),
		3 => Val::Hidden,
		_ => return None,
	})
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(b) ==> b.len() <= MAX_BYTES && b@ == event_bytes(*e)
))]
pub fn encode_event(e: &Event) -> Option<Vec<u8>> {
	let mut b = Vec::new();
	write_word(&mut b, e.order.0 as u64)?;
	write_word(&mut b, e.issued as u64)?;
	match &e.what {
		What::Worked { values } => {
			write_word(&mut b, 0)?;
			write_word(&mut b, values.len() as u64)?;
			let mut i = 0;
			#[cfg_attr(verus_only, verus_spec(
				invariant
					i <= values.len(),
					b.len() <= MAX_BYTES,
					b@ == le(e.order.0 as u64) + le(e.issued as u64) + le(0) + le(values.len() as u64)
						+ fields(values@.take(i as int), |x| value_bytes(x)),
				decreases values.len() - i,
			))]
			while i < values.len() {
				write_value(&mut b, &values[i])?;
				#[cfg(verus_only)]
				proof! {
					assert(values@.take(i + 1).drop_last() =~= values@.take(i as int));
					assert(values@.take(i + 1).last() == values@[i as int]);
				}
				i += 1;
			}
			#[cfg(verus_only)]
			proof! {
				assert(values@.take(i as int) =~= values@);
			}
		}
		What::Checked { of, passed } => {
			write_word(&mut b, 1)?;
			write_word(&mut b, of.0 as u64)?;
			write_word(&mut b, *passed as u64)?;
		}
		What::Reviewed { of, approved, by } => {
			write_word(&mut b, 2)?;
			write_word(&mut b, of.0 as u64)?;
			write_word(&mut b, *approved as u64)?;
			write_word(&mut b, by.0 as u64)?;
		}
		What::Decided { choice, by } => {
			write_word(&mut b, 3)?;
			write_word(&mut b, *choice as u64)?;
			write_word(&mut b, by.0 as u64)?;
		}
		What::Failed => write_word(&mut b, 4)?,
	}
	Some(b)
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(e) ==> b.len() <= MAX_BYTES && b@ == event_bytes(e)
))]
pub fn decode_event(b: &[u8]) -> Option<Event> {
	if b.len() > MAX_BYTES {
		return None;
	}
	let mut at = 0;
	let order = OrderNo(read_u32(b, &mut at)?);
	let issued = read_u32(b, &mut at)?;
	let what = match read_word(b, &mut at)? {
		0 => {
			let n = read_count(b, &mut at)?;
			let mut values = Vec::new();
			#[cfg_attr(verus_only, verus_spec(
				invariant
					values.len() <= n, at <= b.len(),
					b@.take(at as int) == le(order.0 as u64) + le(issued as u64) + le(0)
						+ le(n as u64) + fields(values@, |x| value_bytes(x)),
				decreases n - values.len(),
			))]
			while values.len() < n {
				let v = read_value(b, &mut at)?;
				#[cfg(verus_only)]
				proof! {
					assert(values@.push(v).drop_last() =~= values@);
				}
				values.push(v);
			}
			What::Worked { values }
		}
		1 => What::Checked { of: OrderNo(read_u32(b, &mut at)?), passed: read_flag(b, &mut at)? },
		2 => What::Reviewed {
			of: OrderNo(read_u32(b, &mut at)?),
			approved: read_flag(b, &mut at)?,
			by: Who(read_u32(b, &mut at)?),
		},
		3 => What::Decided { choice: read_u32(b, &mut at)?, by: Who(read_u32(b, &mut at)?) },
		4 => What::Failed,
		_ => return None,
	};
	if at != b.len() {
		return None;
	}
	#[cfg(verus_only)]
	proof! { assert(b@.take(at as int) =~= b@); }
	Some(Event { order, issued, what })
}

#[cfg(verus_only)]
verus! {
pub open spec fn order_bytes(o: Order) -> Seq<u8> {
	match o {
		Order::Work { step, role, after } => le(0) + le(step.0 as u64) + le(role.0 as u64)
			+ le(after.len() as u64) + fields(after@, |q: OrderNo| le(q.0 as u64)),
		Order::Check { step, of } => le(1) + le(step.0 as u64) + le(of.0 as u64),
		Order::Review { step, role, of } => le(2) + le(step.0 as u64) + le(role.0 as u64) + le(of.0 as u64),
		Order::Decide { step, role } => le(3) + le(step.0 as u64) + le(role.0 as u64),
		Order::End { outcome, of } => le(4) + le(if outcome is Done { 0 } else { 1 })
			+ match of { None => le(0), Some(q) => le(1) + le(q.0 as u64) },
	}
}

pub open spec fn turn_bytes(t: Turn<Vec<u64>>) -> Seq<u8> {
	le(t.state.len() as u64) + fields(t.state@, |x| le(x))
		+ le(t.orders.len() as u64) + fields(t.orders@, |x| order_bytes(x))
}
}

#[cfg_attr(verus_only, verus_spec(r =>
	ensures r is Some ==> final(b).len() <= MAX_BYTES && final(b)@ == old(b)@ + order_bytes(*o)
))]
fn write_order(b: &mut Vec<u8>, o: &Order) -> Option<()> {
	match o {
		Order::Work { step, role, after } => {
			write_word(b, 0)?;
			write_word(b, step.0 as u64)?;
			write_word(b, role.0 as u64)?;
			write_word(b, after.len() as u64)?;
			let mut i = 0;
			#[cfg_attr(verus_only, verus_spec(
				invariant
					i <= after.len(), b.len() <= MAX_BYTES,
					b@ == old(b)@ + le(0) + le(step.0 as u64) + le(role.0 as u64)
						+ le(after.len() as u64) + fields(after@.take(i as int), |q: OrderNo| le(q.0 as u64)),
				decreases after.len() - i,
			))]
			while i < after.len() {
				write_word(b, after[i].0 as u64)?;
				#[cfg(verus_only)]
				proof! {
					assert(after@.take(i + 1).drop_last() =~= after@.take(i as int));
					assert(after@.take(i + 1).last() == after@[i as int]);
				}
				i += 1;
			}
			#[cfg(verus_only)]
			proof! { assert(after@.take(i as int) =~= after@); }
		}
		Order::Check { step, of } => {
			write_word(b, 1)?;
			write_word(b, step.0 as u64)?;
			write_word(b, of.0 as u64)?;
		}
		Order::Review { step, role, of } => {
			write_word(b, 2)?;
			write_word(b, step.0 as u64)?;
			write_word(b, role.0 as u64)?;
			write_word(b, of.0 as u64)?;
		}
		Order::Decide { step, role } => {
			write_word(b, 3)?;
			write_word(b, step.0 as u64)?;
			write_word(b, role.0 as u64)?;
		}
		Order::End { outcome, of } => {
			write_word(b, 4)?;
			let tag = match outcome {
				Outcome::Done => 0,
				Outcome::Stopped => 1,
			};
			write_word(b, tag)?;
			write_word(b, of.is_some() as u64)?;
			if let Some(q) = of {
				write_word(b, q.0 as u64)?;
			}
		}
	}
	Some(())
}

#[cfg_attr(verus_only, verus_spec(r =>
	ensures r matches Some(o) ==> *final(at) <= b.len()
		&& b@.take(*final(at) as int) == b@.take(*old(at) as int) + order_bytes(o)
))]
fn read_order(b: &[u8], at: &mut usize) -> Option<Order> {
	Some(match read_word(b, at)? {
		0 => {
			let step = Step(read_u32(b, at)?);
			let role = Role(read_u32(b, at)?);
			let n = read_count(b, at)?;
			let mut after = Vec::new();
			#[cfg_attr(verus_only, verus_spec(
				invariant
					after.len() <= n, *at <= b.len(),
					b@.take(*at as int) == b@.take(*old(at) as int) + le(0) + le(step.0 as u64) + le(role.0 as u64)
						+ le(n as u64) + fields(after@, |q: OrderNo| le(q.0 as u64)),
				decreases n - after.len(),
			))]
			while after.len() < n {
				let q = OrderNo(read_u32(b, at)?);
				#[cfg(verus_only)]
				proof! { assert(after@.push(q).drop_last() =~= after@); }
				after.push(q);
			}
			Order::Work { step, role, after }
		}
		1 => Order::Check { step: Step(read_u32(b, at)?), of: OrderNo(read_u32(b, at)?) },
		2 => {
			Order::Review { step: Step(read_u32(b, at)?), role: Role(read_u32(b, at)?), of: OrderNo(read_u32(b, at)?) }
		}
		3 => Order::Decide { step: Step(read_u32(b, at)?), role: Role(read_u32(b, at)?) },
		4 => {
			let outcome = match read_word(b, at)? {
				0 => Outcome::Done,
				1 => Outcome::Stopped,
				_ => return None,
			};
			let of = if read_flag(b, at)? { Some(OrderNo(read_u32(b, at)?)) } else { None };
			Order::End { outcome, of }
		}
		_ => return None,
	})
}

/// The generated outline owns the meaning of the state words.
#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(b) ==> b.len() <= MAX_BYTES && b@ == turn_bytes(*t)
))]
pub fn encode_turn(t: &Turn<Vec<u64>>) -> Option<Vec<u8>> {
	let mut b = Vec::new();
	write_word(&mut b, t.state.len() as u64)?;
	let mut i = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			i <= t.state.len(), b.len() <= MAX_BYTES,
			b@ == le(t.state.len() as u64) + fields(t.state@.take(i as int), |x| le(x)),
		decreases t.state.len() - i,
	))]
	while i < t.state.len() {
		write_word(&mut b, t.state[i])?;
		#[cfg(verus_only)]
		proof! {
			assert(t.state@.take(i + 1).drop_last() =~= t.state@.take(i as int));
			assert(t.state@.take(i + 1).last() == t.state@[i as int]);
		}
		i += 1;
	}
	#[cfg(verus_only)]
	proof! { assert(t.state@.take(i as int) =~= t.state@); }
	write_word(&mut b, t.orders.len() as u64)?;
	let mut j = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			j <= t.orders.len(), b.len() <= MAX_BYTES,
			b@ == le(t.state.len() as u64) + fields(t.state@, |x| le(x))
				+ le(t.orders.len() as u64) + fields(t.orders@.take(j as int), |x| order_bytes(x)),
		decreases t.orders.len() - j,
	))]
	while j < t.orders.len() {
		write_order(&mut b, &t.orders[j])?;
		#[cfg(verus_only)]
		proof! {
			assert(t.orders@.take(j + 1).drop_last() =~= t.orders@.take(j as int));
			assert(t.orders@.take(j + 1).last() == t.orders@[j as int]);
		}
		j += 1;
	}
	#[cfg(verus_only)]
	proof! { assert(t.orders@.take(j as int) =~= t.orders@); }
	Some(b)
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(t) ==> b.len() <= MAX_BYTES && b@ == turn_bytes(t)
))]
pub fn decode_turn(b: &[u8]) -> Option<Turn<Vec<u64>>> {
	if b.len() > MAX_BYTES {
		return None;
	}
	let mut at = 0;
	let words = read_count(b, &mut at)?;
	let mut state = Vec::new();
	#[cfg_attr(verus_only, verus_spec(
		invariant
			state.len() <= words, at <= b.len(),
			b@.take(at as int) == le(words as u64) + fields(state@, |x| le(x)),
		decreases words - state.len(),
	))]
	while state.len() < words {
		let x = read_word(b, &mut at)?;
		#[cfg(verus_only)]
		proof! { assert(state@.push(x).drop_last() =~= state@); }
		state.push(x);
	}
	let n = read_count(b, &mut at)?;
	let mut orders = Vec::new();
	#[cfg_attr(verus_only, verus_spec(
		invariant
			orders.len() <= n, at <= b.len(),
			b@.take(at as int) == le(state.len() as u64) + fields(state@, |x| le(x))
				+ le(n as u64) + fields(orders@, |x| order_bytes(x)),
		decreases n - orders.len(),
	))]
	while orders.len() < n {
		let o = read_order(b, &mut at)?;
		#[cfg(verus_only)]
		proof! { assert(orders@.push(o).drop_last() =~= orders@); }
		orders.push(o);
	}
	if at != b.len() {
		return None;
	}
	#[cfg(verus_only)]
	proof! { assert(b@.take(at as int) =~= b@); }
	Some(Turn { state, orders })
}
