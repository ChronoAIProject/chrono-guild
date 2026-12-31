#![forbid(unsafe_code)]

// A run asks for one success at a time until it reaches the target.
const ASK: u64 = 1;
const DONE: u64 = 2;

pub fn start(target: u64) -> [u64; 2] {
	[0, if target == 0 { DONE } else { ASK }]
}

pub fn next(target: u64, count: u64, success: u64) -> [u64; 2] {
	let count = count.saturating_add(u64::from(success == 1 && count < target));
	[count, if count >= target { DONE } else { ASK }]
}
