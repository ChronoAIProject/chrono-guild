// Only this generated crate assigns ABI names. Every call has fresh memory.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use contract_logic::{
	kit::Turn,
	state::{decode_state, encode_state, Payload},
	wire::{decode_start, decode_next, encode_turn, MAX_BYTES},
	outline::{self, Phase, State},
};

static BUFFER: [AtomicU64; MAX_BYTES / 8] = [const { AtomicU64::new(0) }; MAX_BYTES / 8];

#[unsafe(no_mangle)]
pub extern "C" fn input() -> u32 {
	BUFFER.as_ptr() as u32
}

fn result(t: Turn<State>) -> u64 {
	let (n, data) = match t.state.phase {
		// WRITE PHASE
	};
	let state = encode_state(n, t.state.rounds, data).unwrap();
	let bytes = encode_turn(&Turn { state, orders: t.orders }).unwrap();
	for (i, word) in bytes.as_chunks::<8>().0.iter().enumerate() {
		BUFFER[i].store(u64::from_le_bytes(*word), Relaxed);
	}
	((bytes.len() as u64) << 32) | u64::from(input())
}

fn run(bytes: u32, next: bool) -> u64 {
	assert!(bytes.is_multiple_of(8) && bytes as usize <= BUFFER.len() * 8);
	let data: Vec<_> = BUFFER[..bytes as usize / 8].iter().flat_map(|x| x.load(Relaxed).to_le_bytes()).collect();
	let turn = if next {
		let (needs, words, event) = decode_next(&data).unwrap();
		let (n, rounds, data) = decode_state(&words).unwrap();
		let phase = match (n, data) {
			// READ PHASE
			_ => unreachable!(),
		};
		outline::next(needs, State { phase, rounds }, event)
	} else {
		outline::start(decode_start(&data).unwrap())
	};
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
