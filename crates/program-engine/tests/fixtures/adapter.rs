// Standalone wasm32 guest. Only this adapter gives functions their ABI names.
#![no_std]

mod contract;

use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

static WORDS: [AtomicU64; 8192] = [const { AtomicU64::new(0) }; 8192];

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
	core::arch::wasm32::unreachable()
}

#[unsafe(no_mangle)]
pub extern "C" fn input() -> u32 {
	WORDS.as_ptr() as u32
}

fn result([count, order]: [u64; 2]) -> u64 {
	WORDS[0].store(count, Relaxed);
	WORDS[1].store(order, Relaxed);
	(16 << 32) | u64::from(input())
}

#[unsafe(no_mangle)]
pub extern "C" fn start(bytes: u32) -> u64 {
	if bytes != 8 {
		core::arch::wasm32::unreachable()
	}
	result(contract::start(WORDS[0].load(Relaxed)))
}

#[unsafe(no_mangle)]
pub extern "C" fn next(bytes: u32) -> u64 {
	if bytes != 24 {
		core::arch::wasm32::unreachable()
	}
	result(contract::next(WORDS[0].load(Relaxed), WORDS[1].load(Relaxed), WORDS[2].load(Relaxed)))
}
