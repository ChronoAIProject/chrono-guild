//! Each input and output occupies one whole frame of little-endian words.
//! Encoders return `None` if the frame exceeds [`MAX_BYTES`]. Decoders also reject
//! unknown tags, out-of-range fields, missing data and trailing bytes.

#[cfg(verus_only)]
use vstd::prelude::*;

use crate::kit::*;

/// Store this with the module and history when starting a run.
#[cfg_attr(verus_only, verus_verify)]
pub const FORMAT_VERSION: u64 = 1;

#[cfg_attr(verus_only, verus_verify)]
pub const MAX_NUMBER: i64 = 9_007_199_254_740_991;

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
	ensures o matches Some(n) ==> n > 0 && *final(at) == *old(at) + 8 && *final(at) <= b.len()
		&& b@.take(*final(at) as int) == b@.take(*old(at) as int) + le(n as u64)
))]
fn read_id(b: &[u8], at: &mut usize) -> Option<u32> {
	let x = read_u32(b, at)?;
	if x == 0 { None } else { Some(x) }
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o is Some ==> n > 0 && final(b).len() <= MAX_BYTES && final(b)@ == old(b)@ + le(n as u64)
))]
fn write_id(b: &mut Vec<u8>, n: u32) -> Option<()> {
	if n == 0 { None } else { write_word(b, n as u64) }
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
		Val::Absent => le(4),
	}
}

pub open spec fn values_bytes(v: Seq<Val>) -> Seq<u8> {
	le(v.len() as u64) + fields(v, |x| value_bytes(x))
}

pub open spec fn state_bytes(s: Seq<u64>) -> Seq<u8> {
	le(s.len() as u64) + fields(s, |x| le(x))
}

pub open spec fn event_bytes(e: Event) -> Seq<u8> {
	le(e.order.0 as u64) + le(e.issued as u64) + match e.what {
		What::Worked { values } => le(0) + values_bytes(values@),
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
			if !(-MAX_NUMBER..=MAX_NUMBER).contains(&n) {
				return None;
			}
			write_word(b, 0)?;
			write_word(b, n as u64)
		}
		Val::Flag(f) => {
			write_word(b, 1)?;
			write_word(b, f as u64)
		}
		Val::Choice(c) => {
			write_word(b, 2)?;
			write_id(b, c)
		}
		Val::Hidden => write_word(b, 3),
		Val::Absent => write_word(b, 4),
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
			if !(-MAX_NUMBER..=MAX_NUMBER).contains(&(x as i64)) {
				return None;
			}
			Val::Number(x as i64)
		}
		1 => Val::Flag(read_flag(b, at)?),
		2 => Val::Choice(read_id(b, at)?),
		3 => Val::Hidden,
		4 => Val::Absent,
		_ => return None,
	})
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o is Some ==> final(b).len() <= MAX_BYTES && final(b)@ == old(b)@ + values_bytes(values@)
))]
fn write_values(b: &mut Vec<u8>, values: &[Val]) -> Option<()> {
	write_word(b, values.len() as u64)?;
	let mut i = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			i <= values.len(),
			b.len() <= MAX_BYTES,
			b@ == old(b)@ + le(values.len() as u64)
				+ fields(values@.take(i as int), |x| value_bytes(x)),
		decreases values.len() - i,
	))]
	while i < values.len() {
		write_value(b, &values[i])?;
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
	Some(())
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(x) ==> *final(at) <= b.len()
		&& b@.take(*final(at) as int) == b@.take(*old(at) as int) + values_bytes(x@)
))]
fn read_values(b: &[u8], at: &mut usize) -> Option<Vec<Val>> {
	let n = read_count(b, at)?;
	let mut values = Vec::new();
	#[cfg_attr(verus_only, verus_spec(
		invariant
			values.len() <= n, *at <= b.len(),
			b@.take(*at as int) == b@.take(*old(at) as int)
				+ le(n as u64) + fields(values@, |x| value_bytes(x)),
		decreases n - values.len(),
	))]
	while values.len() < n {
		let v = read_value(b, at)?;
		#[cfg(verus_only)]
		proof! {
			assert(values@.push(v).drop_last() =~= values@);
		}
		values.push(v);
	}
	Some(values)
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o is Some ==> final(b).len() <= MAX_BYTES && final(b)@ == old(b)@ + event_bytes(*e)
))]
fn write_event(b: &mut Vec<u8>, e: &Event) -> Option<()> {
	if e.order.0 > e.issued {
		return None;
	}
	write_id(b, e.order.0)?;
	write_id(b, e.issued)?;
	match &e.what {
		What::Worked { values } => {
			write_word(b, 0)?;
			write_values(b, values)?;
		}
		What::Checked { of, passed } => {
			write_word(b, 1)?;
			write_id(b, of.0)?;
			write_word(b, *passed as u64)?;
		}
		What::Reviewed { of, approved, by } => {
			write_word(b, 2)?;
			write_id(b, of.0)?;
			write_word(b, *approved as u64)?;
			write_word(b, by.0 as u64)?;
		}
		What::Decided { choice, by } => {
			write_word(b, 3)?;
			write_id(b, *choice)?;
			write_word(b, by.0 as u64)?;
		}
		What::Failed => write_word(b, 4)?,
	}
	Some(())
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(x) ==> *final(at) <= b.len()
		&& b@.take(*final(at) as int) == b@.take(*old(at) as int) + event_bytes(x)
))]
fn read_event(b: &[u8], at: &mut usize) -> Option<Event> {
	let order = OrderNo(read_id(b, at)?);
	let issued = read_id(b, at)?;
	if order.0 > issued {
		return None;
	}
	let what = match read_word(b, at)? {
		0 => What::Worked { values: read_values(b, at)? },
		1 => What::Checked { of: OrderNo(read_id(b, at)?), passed: read_flag(b, at)? },
		2 => What::Reviewed { of: OrderNo(read_id(b, at)?), approved: read_flag(b, at)?, by: Who(read_u32(b, at)?) },
		3 => What::Decided { choice: read_id(b, at)?, by: Who(read_u32(b, at)?) },
		4 => What::Failed,
		_ => return None,
	};
	Some(Event { order, issued, what })
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o is Some ==> final(b).len() <= MAX_BYTES && final(b)@ == old(b)@ + state_bytes(state@)
))]
fn write_state(b: &mut Vec<u8>, state: &[u64]) -> Option<()> {
	write_word(b, state.len() as u64)?;
	let mut i = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			i <= state.len(), b.len() <= MAX_BYTES,
			b@ == old(b)@ + le(state.len() as u64) + fields(state@.take(i as int), |x| le(x)),
		decreases state.len() - i,
	))]
	while i < state.len() {
		write_word(b, state[i])?;
		#[cfg(verus_only)]
		proof! {
			assert(state@.take(i + 1).drop_last() =~= state@.take(i as int));
			assert(state@.take(i + 1).last() == state@[i as int]);
		}
		i += 1;
	}
	#[cfg(verus_only)]
	proof! { assert(state@.take(i as int) =~= state@); }
	Some(())
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(x) ==> *final(at) <= b.len()
		&& b@.take(*final(at) as int) == b@.take(*old(at) as int) + state_bytes(x@)
))]
fn read_state(b: &[u8], at: &mut usize) -> Option<Vec<u64>> {
	let words = read_count(b, at)?;
	let mut state = Vec::new();
	#[cfg_attr(verus_only, verus_spec(
		invariant
			state.len() <= words, *at <= b.len(),
			b@.take(*at as int) == b@.take(*old(at) as int) + le(words as u64) + fields(state@, |x| le(x)),
		decreases words - state.len(),
	))]
	while state.len() < words {
		let x = read_word(b, at)?;
		#[cfg(verus_only)]
		proof! { assert(state@.push(x).drop_last() =~= state@); }
		state.push(x);
	}
	Some(state)
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(b) ==> b.len() <= MAX_BYTES && b@ == le(FORMAT_VERSION) + event_bytes(*e)
))]
pub fn encode_event(e: &Event) -> Option<Vec<u8>> {
	let mut b = Vec::new();
	write_word(&mut b, FORMAT_VERSION)?;
	write_event(&mut b, e)?;
	Some(b)
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(x) ==> b.len() <= MAX_BYTES && b@ == le(FORMAT_VERSION) + event_bytes(x)
))]
pub fn decode_event(b: &[u8]) -> Option<Event> {
	if b.len() > MAX_BYTES {
		return None;
	}
	let mut at = 0;
	if read_word(b, &mut at)? != FORMAT_VERSION {
		return None;
	}
	let event = read_event(b, &mut at)?;
	if at != b.len() {
		return None;
	}
	#[cfg(verus_only)]
	proof! { assert(b@.take(at as int) =~= b@); }
	Some(event)
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(b) ==> b.len() <= MAX_BYTES && b@ == le(FORMAT_VERSION) + values_bytes(n.values@)
))]
pub fn encode_start(n: &Needs) -> Option<Vec<u8>> {
	let mut b = Vec::new();
	write_word(&mut b, FORMAT_VERSION)?;
	write_values(&mut b, &n.values)?;
	Some(b)
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(x) ==> b.len() <= MAX_BYTES && b@ == le(FORMAT_VERSION) + values_bytes(x.values@)
))]
pub fn decode_start(b: &[u8]) -> Option<Needs> {
	if b.len() > MAX_BYTES {
		return None;
	}
	let mut at = 0;
	if read_word(b, &mut at)? != FORMAT_VERSION {
		return None;
	}
	let values = read_values(b, &mut at)?;
	if at != b.len() {
		return None;
	}
	#[cfg(verus_only)]
	proof! { assert(b@.take(at as int) =~= b@); }
	Some(Needs { values })
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(b) ==> b.len() <= MAX_BYTES && b@ == le(FORMAT_VERSION) + values_bytes(n.values@) + state_bytes(state@) + event_bytes(*e)
))]
pub fn encode_next(n: &Needs, state: &[u64], e: &Event) -> Option<Vec<u8>> {
	let mut b = Vec::new();
	write_word(&mut b, FORMAT_VERSION)?;
	write_values(&mut b, &n.values)?;
	write_state(&mut b, state)?;
	write_event(&mut b, e)?;
	Some(b)
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(x) ==> b.len() <= MAX_BYTES && b@ == le(FORMAT_VERSION) + values_bytes(x.0.values@) + state_bytes(x.1@) + event_bytes(x.2)
))]
pub fn decode_next(b: &[u8]) -> Option<(Needs, Vec<u64>, Event)> {
	if b.len() > MAX_BYTES {
		return None;
	}
	let mut at = 0;
	if read_word(b, &mut at)? != FORMAT_VERSION {
		return None;
	}
	let values = read_values(b, &mut at)?;
	let state = read_state(b, &mut at)?;
	let event = read_event(b, &mut at)?;
	if at != b.len() {
		return None;
	}
	#[cfg(verus_only)]
	proof! { assert(b@.take(at as int) =~= b@); }
	Some((Needs { values }, state, event))
}

#[cfg(verus_only)]
verus! {
pub open spec fn order_bytes(o: Order) -> Seq<u8> {
	match o {
		Order::Work { step, role, after } => le(0) + le(step.0 as u64) + le(role.0 as u64)
			+ le(after.len() as u64) + fields(after@, |q: OrderNo| le(q.0 as u64)),
		Order::Check { step, of } => le(1) + le(step.0 as u64) + le(of.0 as u64),
		Order::Review { step, role, of } => le(2) + le(step.0 as u64) + le(role.0 as u64) + le(of.0 as u64),
		Order::Decide { step, role, of } => le(3) + le(step.0 as u64) + le(role.0 as u64) + le(of.0 as u64),
		Order::End { outcome, of } => le(4) + le(if outcome is Done { 0 } else { 1 })
			+ match of { None => le(0), Some(q) => le(1) + le(q.0 as u64) },
	}
}

pub open spec fn orders_bytes(o: Seq<Order>) -> Seq<u8> {
	le(o.len() as u64) + fields(o, |x| order_bytes(x))
}

pub open spec fn turn_bytes(t: Turn<Vec<u64>>) -> Seq<u8> {
	le(FORMAT_VERSION) + state_bytes(t.state@) + orders_bytes(t.orders@)
}
}

#[cfg_attr(verus_only, verus_spec(r =>
	ensures r is Some ==> final(b).len() <= MAX_BYTES && final(b)@ == old(b)@
		+ le(after.len() as u64) + fields(after@, |q: OrderNo| le(q.0 as u64))
))]
fn write_after(b: &mut Vec<u8>, after: &[OrderNo]) -> Option<()> {
	write_word(b, after.len() as u64)?;
	let mut i = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			i <= after.len(), b.len() <= MAX_BYTES,
			b@ == old(b)@ + le(after.len() as u64) + fields(after@.take(i as int), |q: OrderNo| le(q.0 as u64)),
		decreases after.len() - i,
	))]
	while i < after.len() {
		write_id(b, after[i].0)?;
		#[cfg(verus_only)]
		proof! {
			assert(after@.take(i + 1).drop_last() =~= after@.take(i as int));
			assert(after@.take(i + 1).last() == after@[i as int]);
		}
		i += 1;
	}
	#[cfg(verus_only)]
	proof! { assert(after@.take(i as int) =~= after@); }
	Some(())
}

#[cfg_attr(verus_only, verus_spec(r =>
	ensures r is Some ==> final(b).len() <= MAX_BYTES && final(b)@ == old(b)@ + order_bytes(*o)
))]
fn write_order(b: &mut Vec<u8>, o: &Order) -> Option<()> {
	match o {
		Order::Work { step, role, after } => {
			write_word(b, 0)?;
			write_id(b, step.0)?;
			write_id(b, role.0)?;
			write_after(b, after)?;
		}
		Order::Check { step, of } => {
			write_word(b, 1)?;
			write_id(b, step.0)?;
			write_id(b, of.0)?;
		}
		Order::Review { step, role, of } => {
			write_word(b, 2)?;
			write_id(b, step.0)?;
			write_id(b, role.0)?;
			write_id(b, of.0)?;
		}
		Order::Decide { step, role, of } => {
			write_word(b, 3)?;
			write_id(b, step.0)?;
			write_id(b, role.0)?;
			write_id(b, of.0)?;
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
				write_id(b, q.0)?;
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
			let step = Step(read_id(b, at)?);
			let role = Role(read_id(b, at)?);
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
				let q = OrderNo(read_id(b, at)?);
				#[cfg(verus_only)]
				proof! { assert(after@.push(q).drop_last() =~= after@); }
				after.push(q);
			}
			Order::Work { step, role, after }
		}
		1 => Order::Check { step: Step(read_id(b, at)?), of: OrderNo(read_id(b, at)?) },
		2 => Order::Review { step: Step(read_id(b, at)?), role: Role(read_id(b, at)?), of: OrderNo(read_id(b, at)?) },
		3 => Order::Decide { step: Step(read_id(b, at)?), role: Role(read_id(b, at)?), of: OrderNo(read_id(b, at)?) },
		4 => {
			let outcome = match read_word(b, at)? {
				0 => Outcome::Done,
				1 => Outcome::Stopped,
				_ => return None,
			};
			let of = if read_flag(b, at)? { Some(OrderNo(read_id(b, at)?)) } else { None };
			Order::End { outcome, of }
		}
		_ => return None,
	})
}

#[cfg_attr(verus_only, verus_spec(r =>
	ensures r is Some ==> final(b).len() <= MAX_BYTES && final(b)@ == old(b)@ + orders_bytes(orders@)
))]
fn write_orders(b: &mut Vec<u8>, orders: &[Order]) -> Option<()> {
	write_word(b, orders.len() as u64)?;
	let mut j = 0;
	#[cfg_attr(verus_only, verus_spec(
		invariant
			j <= orders.len(), b.len() <= MAX_BYTES,
			b@ == old(b)@
				+ le(orders.len() as u64) + fields(orders@.take(j as int), |x| order_bytes(x)),
		decreases orders.len() - j,
	))]
	while j < orders.len() {
		write_order(b, &orders[j])?;
		#[cfg(verus_only)]
		proof! {
			assert(orders@.take(j + 1).drop_last() =~= orders@.take(j as int));
			assert(orders@.take(j + 1).last() == orders@[j as int]);
		}
		j += 1;
	}
	#[cfg(verus_only)]
	proof! { assert(orders@.take(j as int) =~= orders@); }
	Some(())
}

#[cfg_attr(verus_only, verus_spec(r =>
	ensures r matches Some(o) ==> *final(at) <= b.len()
		&& b@.take(*final(at) as int) == b@.take(*old(at) as int) + orders_bytes(o@)
))]
fn read_orders(b: &[u8], at: &mut usize) -> Option<Vec<Order>> {
	let n = read_count(b, at)?;
	let mut orders = Vec::new();
	#[cfg_attr(verus_only, verus_spec(
		invariant
			orders.len() <= n, *at <= b.len(),
			b@.take(*at as int) == b@.take(*old(at) as int)
				+ le(n as u64) + fields(orders@, |x| order_bytes(x)),
		decreases n - orders.len(),
	))]
	while orders.len() < n {
		let o = read_order(b, at)?;
		#[cfg(verus_only)]
		proof! { assert(orders@.push(o).drop_last() =~= orders@); }
		orders.push(o);
	}
	Some(orders)
}

/// A stored state is a complete frame. Its payload is the first list in a turn.
#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(b) ==> b.len() <= MAX_BYTES && b@ == le(FORMAT_VERSION) + state_bytes(state@)
))]
pub fn encode_state_frame(state: &[u64]) -> Option<Vec<u8>> {
	let mut b = Vec::new();
	write_word(&mut b, FORMAT_VERSION)?;
	write_state(&mut b, state)?;
	Some(b)
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(state) ==> b.len() <= MAX_BYTES && b@ == le(FORMAT_VERSION) + state_bytes(state@)
))]
pub fn decode_state_frame(b: &[u8]) -> Option<Vec<u64>> {
	let mut at = 0;
	if b.len() > MAX_BYTES || read_word(b, &mut at)? != FORMAT_VERSION {
		return None;
	}
	let state = read_state(b, &mut at)?;
	if at != b.len() {
		return None;
	}
	#[cfg(verus_only)]
	proof! { assert(b@.take(at as int) =~= b@); }
	Some(state)
}

/// Drop just the version word when joining this frame to the state frame.
#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(b) ==> b.len() <= MAX_BYTES && b@ == le(FORMAT_VERSION) + orders_bytes(orders@)
))]
pub fn encode_orders(orders: &[Order]) -> Option<Vec<u8>> {
	let mut b = Vec::new();
	write_word(&mut b, FORMAT_VERSION)?;
	write_orders(&mut b, orders)?;
	Some(b)
}

#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(orders) ==> b.len() <= MAX_BYTES && b@ == le(FORMAT_VERSION) + orders_bytes(orders@)
))]
pub fn decode_orders(b: &[u8]) -> Option<Vec<Order>> {
	let mut at = 0;
	if b.len() > MAX_BYTES || read_word(b, &mut at)? != FORMAT_VERSION {
		return None;
	}
	let orders = read_orders(b, &mut at)?;
	if at != b.len() {
		return None;
	}
	#[cfg(verus_only)]
	proof! { assert(b@.take(at as int) =~= b@); }
	Some(orders)
}

/// The generated outline owns the meaning of the state words.
#[cfg_attr(verus_only, verus_spec(o =>
	ensures o matches Some(b) ==> b.len() <= MAX_BYTES && b@ == turn_bytes(*t)
))]
pub fn encode_turn(t: &Turn<Vec<u64>>) -> Option<Vec<u8>> {
	let mut b = Vec::new();
	write_word(&mut b, FORMAT_VERSION)?;
	write_state(&mut b, &t.state)?;
	write_orders(&mut b, &t.orders)?;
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
	if read_word(b, &mut at)? != FORMAT_VERSION {
		return None;
	}
	let state = read_state(b, &mut at)?;
	let orders = read_orders(b, &mut at)?;
	if at != b.len() {
		return None;
	}
	#[cfg(verus_only)]
	proof! { assert(b@.take(at as int) =~= b@); }
	Some(Turn { state, orders })
}
