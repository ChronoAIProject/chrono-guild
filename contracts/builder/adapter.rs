// Only this generated crate assigns ABI names. Every call has fresh memory.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use contract_logic::{
	kit::*,
	outline::{self, Phase, State},
};

static BUFFER: [AtomicU64; 8192] = [const { AtomicU64::new(0) }; 8192];

#[unsafe(no_mangle)]
pub extern "C" fn input() -> u32 {
	BUFFER.as_ptr() as u32
}

struct Reader {
	at: usize,
	end: usize,
}

impl Reader {
	fn word(&mut self) -> u64 {
		assert!(self.at < self.end);
		self.at += 1;
		BUFFER[self.at - 1].load(Relaxed)
	}

	fn number(&mut self) -> u32 {
		self.word().try_into().unwrap()
	}

	fn flag(&mut self) -> bool {
		match self.word() {
			0 => false,
			1 => true,
			_ => unreachable!(),
		}
	}

	fn values(&mut self) -> Vec<Val> {
		let mut v = Vec::new();
		for _ in 0..self.number() {
			v.push(match self.word() {
				0 => Val::Hidden,
				1 => Val::Number(self.word() as i64),
				2 => Val::Flag(self.flag()),
				3 => Val::Choice(self.number()),
				_ => unreachable!(),
			});
		}
		v
	}

	fn mark(&mut self) -> Mark {
		match self.word() {
			0 => Mark::Pending,
			1 => Mark::No,
			2 => Mark::Pass,
			3 => Mark::Yes(Who(self.number())),
			_ => unreachable!(),
		}
	}

	fn optional(&mut self) -> Option<OrderNo> {
		match self.number() {
			0 => None,
			n => Some(OrderNo(n)),
		}
	}

	fn gate(&mut self) -> Gate {
		Gate {
			b: Batch {
				of: OrderNo(self.number()),
				test: self.optional(),
				first: OrderNo(self.number()),
				second: self.optional(),
			},
			t: self.mark(),
			a: self.mark(),
			z: self.mark(),
		}
	}

	fn state(&mut self) -> State {
		let rounds = Rounds { used: self.number(), limit: self.number() };
		let phase = match self.word() {
			// READ PHASE
			_ => unreachable!(),
		};
		State { phase, rounds }
	}

	fn event(&mut self) -> Event {
		let order = OrderNo(self.number());
		let issued = self.number();
		let what = match self.word() {
			1 => What::Worked { values: self.values() },
			2 => What::Checked { of: OrderNo(self.number()), passed: self.flag() },
			3 => What::Reviewed { of: OrderNo(self.number()), approved: self.flag(), by: Who(self.number()) },
			4 => What::Decided { choice: self.number(), by: Who(self.number()) },
			5 => What::Failed,
			_ => unreachable!(),
		};
		Event { order, issued, what }
	}
}

fn mark(v: &mut Vec<u32>, m: Mark) {
	match m {
		Mark::Pending => v.push(0),
		Mark::No => v.push(1),
		Mark::Pass => v.push(2),
		Mark::Yes(w) => v.extend([3, w.0]),
	}
}

fn optional(q: Option<OrderNo>) -> u32 {
	q.map_or(0, |q| {
		assert_ne!(q.0, 0);
		q.0
	})
}

fn gate(v: &mut Vec<u32>, g: Gate) {
	v.extend([g.b.of.0, optional(g.b.test), g.b.first.0, optional(g.b.second)]);
	mark(v, g.t);
	mark(v, g.a);
	mark(v, g.z);
}

fn result(t: Turn<State>) -> u64 {
	let mut v = vec![0, t.state.rounds.used, t.state.rounds.limit];
	match t.state.phase {
		// WRITE PHASE
	}
	v[0] = v.len() as u32 - 1;
	v.push(t.orders.len() as u32);
	for order in t.orders {
		match order {
			Order::Work { step, role, after } => {
				v.extend([1, step.0, role.0, after.len() as u32]);
				v.extend(after.into_iter().map(|q| q.0));
			}
			Order::Check { step, of } => v.extend([2, step.0, of.0]),
			Order::Review { step, role, of } => v.extend([3, step.0, role.0, of.0]),
			Order::Decide { step, role } => v.extend([4, step.0, role.0]),
			Order::End { outcome, of } => {
				let done = matches!(outcome, Outcome::Done);
				v.extend([5, u32::from(done), optional(of)]);
			}
		}
	}
	let len = v.len() * 8;
	for (i, word) in v.into_iter().enumerate() {
		BUFFER[i].store(word.into(), Relaxed);
	}
	((len as u64) << 32) | u64::from(input())
}

fn run(bytes: u32, next: bool) -> u64 {
	assert!(bytes.is_multiple_of(8) && bytes as usize <= BUFFER.len() * 8);
	let mut r = Reader { at: 0, end: bytes as usize / 8 };
	let n = Needs { values: r.values() };
	let turn = if next { outline::next(n, r.state(), r.event()) } else { outline::start(n) };
	assert_eq!(r.at, r.end);
	result(turn)
}

#[unsafe(no_mangle)]
pub extern "C" fn start(bytes: u32) -> u64 {
	run(bytes, false)
}

#[unsafe(no_mangle)]
pub extern "C" fn next(bytes: u32) -> u64 {
	run(bytes, true)
}
