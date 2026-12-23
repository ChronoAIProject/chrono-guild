//! Keeps large futures out of the stack frame of whoever waits for them.

use std::pin::Pin;

/// Starts the work in a frame that is gone before the work runs.
///
/// A build without optimizations gives every future that a function makes its own room in that function's
/// frame, also those of the branches it does not take. `Box::pin(work())` makes the future there too, before
/// it moves. Here only the pointer stays with the caller.
#[inline(never)]
pub fn boxed<'a, W: Future + Send + 'a>(
	start: impl FnOnce() -> W,
) -> Pin<Box<dyn Future<Output = W::Output> + Send + 'a>> {
	Box::pin(start())
}
