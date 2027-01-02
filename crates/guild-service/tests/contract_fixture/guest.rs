use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use kit::{kit::*, wire::*};

static WORDS: [AtomicU64; MAX_BYTES / 8] = [const { AtomicU64::new(0) }; MAX_BYTES / 8];

#[unsafe(no_mangle)]
pub extern "C" fn input() -> u32 {
	WORDS.as_ptr() as u32
}

fn read(bytes: u32) -> Vec<u8> {
	WORDS[..bytes as usize / 8].iter().flat_map(|word| word.load(Relaxed).to_le_bytes()).collect()
}

fn issue(phase: u64, orders: Vec<Order>) -> u64 {
	let bytes = encode_turn(&Turn { state: vec![0, 0, phase], orders }).unwrap();
	for (slot, word) in WORDS.iter().zip(bytes.as_chunks::<8>().0) {
		slot.store(u64::from_le_bytes(*word), Relaxed);
	}
	((bytes.len() as u64) << 32) | u64::from(input())
}

fn mode(needs: &Needs) -> i64 {
	match needs.values[0] {
		Val::Number(number) => number,
		Val::Flag(_) => 3,
		_ => unreachable!(),
	}
}

#[unsafe(no_mangle)]
pub extern "C" fn start(bytes: u32) -> u64 {
	let needs = decode_start(&read(bytes)).unwrap();
	let mut number = mode(&needs);
	if number == -1 {
		loop {
			std::hint::spin_loop()
		}
	}
	if number >= 3 {
		number = 1;
	}
	issue(1, vec![Order::Work { step: Step(number as u32), role: Role(1), after: vec![] }])
}

#[unsafe(no_mangle)]
pub extern "C" fn next(bytes: u32) -> u64 {
	let (needs, state, event) = decode_next(&read(bytes)).unwrap();
	let mode = mode(&needs);
	if mode == 12 {
		core::arch::wasm32::memory_grow::<0>(256);
	}
	let done = |q| issue(4, vec![Order::End { outcome: Outcome::Done, of: Some(OrderNo(q)) }]);
	let stop = || issue(4, vec![Order::End { outcome: Outcome::Stopped, of: None }]);
	let ask = |q| issue(3, vec![Order::Decide { step: Step(4), role: Role(3), of: OrderNo(q) }]);
	match state[2] {
		1 if mode == 6 && matches!(event.what, What::Failed) => ask(event.order.0),
		1 if matches!(event.what, What::Failed) => stop(),
		1 if mode == 3 => done(event.order.0),
		1 if mode == 8 && event.order.0 < 23 => {
			issue(1, vec![Order::Work { step: Step(1), role: Role(1), after: vec![] }])
		}
		1 if mode == 8 => done(event.order.0),
		1 if mode == 9 => issue(2, vec![Order::Work { step: Step(2), role: Role(2), after: vec![event.order] }]),
		2 if mode == 9 => done(event.order.0),
		1 if mode == 4 || mode == 5 || mode == 7 => ask(event.order.0),
		1 if event.order.0 > 1 => ask(event.order.0),
		1 if mode == 11 => issue(
			2,
			vec![
				Order::Review { step: Step(3), role: Role(2), of: event.order },
				Order::Review { step: Step(2), role: Role(4), of: event.order },
			],
		),
		1 if mode == 10 => {
			let review = || Order::Review { step: Step(3), role: Role(2), of: event.order };
			issue(2, vec![review(), review()])
		}
		1 | 7 => issue(
			if mode == 5 { 10 } else { 2 },
			vec![
				Order::Check { step: Step(2), of: event.order },
				Order::Review { step: Step(3), role: Role(2), of: event.order },
			],
		),
		2 => {
			let red = !matches!(event.what, What::Checked { passed: true, .. } | What::Reviewed { approved: true, .. });
			issue(if red { 6 } else { 5 }, vec![])
		}
		5 if matches!(event.what, What::Checked { passed: true, .. } | What::Reviewed { approved: true, .. }) => ask(1),
		5 | 6 => issue(
			1,
			vec![Order::Work {
				step: Step(if mode == 10 { 2 } else { 1 }),
				role: Role(1),
				after: vec![OrderNo(1), OrderNo(2), OrderNo(3)],
			}],
		),
		3 if mode == 7 && matches!(event.what, What::Failed) => done(1),
		3 if mode == 5 && matches!(event.what, What::Decided { choice: 1, .. }) => {
			issue(7, vec![Order::Work { step: Step(1), role: Role(1), after: vec![event.order] }])
		}
		10 if matches!(event.what, What::Checked { passed: true, .. }) => issue(8, vec![]),
		10 if matches!(event.what, What::Reviewed { approved: true, .. }) => issue(9, vec![]),
		8 if matches!(event.what, What::Reviewed { approved: true, .. }) => done(3),
		9 if matches!(event.what, What::Checked { passed: true, .. }) => done(3),
		3 if matches!(event.what, What::Decided { choice: 1, .. }) => done(if event.issued == 5 { 4 } else { 1 }),
		_ => stop(),
	}
}
