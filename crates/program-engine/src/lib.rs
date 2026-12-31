//! Synchronous, deterministic WebAssembly contracts. Each invocation starts with
//! fresh memory and fuel. The caller checks the returned state and orders against
//! the contract's outline before applying them.
//!
//! An async host should share a [BlockingPool] across loads and calls. Save
//! [Engine::contract_id] in the first history entry and [Run::steps] on each
//! call. Compare results on every replay and fuel only for the same meter.
//!
//! The optional `code` feature adds stateless JavaScript and TypeScript replay.
//! The host must set a transport byte limit before reading or deserializing a
//! history. Replay checks up to 1,024 entries with separate 4 MiB budgets for
//! answers (including rejections) and for request names and arguments.

#![cfg_attr(
	feature = "code",
	allow(clippy::result_large_err, reason = "Mismatch carries both history entries in the public replay API")
)]

const _: () = assert!(usize::BITS == 64);

#[cfg(feature = "code")]
mod code;
#[cfg(feature = "code")]
mod json;
#[cfg(feature = "code")]
mod replay;
#[cfg(feature = "code")]
pub use {
	code::CodeId,
	json::{Json, parse_json},
	replay::{Entry, Language, Outcome, Program, Request},
};

mod limits;
mod module;

use std::{fmt, sync::Arc};

pub use limits::Limits;
pub use module::{Engine, Module};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

/// Identifies the contract ABI, execution dependencies and fuel schedule.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EngineId {
	pub release: String,
	pub runtime: String,
	pub metering: String,
	pub profile: String,
	pub abi: String,
}

/// The host can keep this record without retaining the engine executable.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContractId {
	pub engine: EngineId,
	pub module_sha256: [u8; 32],
	pub limits: Limits,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Export {
	Start,
	Next,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Run<T> {
	pub value: T,
	/// Fuel consumed by the whole invocation, including the input function.
	pub steps: u64,
}

impl Run<Vec<u8>> {
	/// A different meter may charge different fuel for the same state and orders.
	pub fn agrees_with(&self, current: &ContractId, recorded: &Self, original: &ContractId) -> bool {
		current.module_sha256 == original.module_sha256
			&& current.engine.abi == original.engine.abi
			&& self.steps <= original.limits.fuel
			&& recorded.steps <= original.limits.fuel
			&& self.value == recorded.value
			&& (current.engine.metering != original.engine.metering || self.steps == recorded.steps)
	}
}

impl<T> fmt::Debug for Run<T> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Run").field("steps", &self.steps).finish_non_exhaustive()
	}
}

#[derive(Clone, Eq, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
	#[error("invalid WebAssembly module")]
	InvalidModule,
	/// Namespace and field name. Neither is safe to log.
	#[error("imports are forbidden")]
	Import(String, String),
	#[error("invalid contract interface or word range")]
	BadAbi,
	#[error("unsupported version")]
	Version,
	#[error("fuel exhausted")]
	Steps,
	#[error("memory or table limit exceeded")]
	Memory,
	/// The host could not allocate memory. Retry outside the program history.
	#[error("host out of memory")]
	HostMemory,
	#[error("program too large")]
	ProgramSize,
	#[error("input too large")]
	InputSize,
	#[error("output too large")]
	OutputSize,
	#[error("stack limit exceeded")]
	Depth,
	#[cfg(feature = "code")]
	#[error("answer too large")]
	AnswerSize,
	#[cfg(feature = "code")]
	#[error("request limit exceeded")]
	RequestLimit,
	#[cfg(feature = "code")]
	#[error("invalid JSON data")]
	InvalidJson,
	#[cfg(feature = "code")]
	#[error("unsupported TypeScript syntax")]
	UnsupportedSyntax,
	#[cfg(feature = "code")]
	#[error("program error at {line}:{column}")]
	Program { message: String, line: u32, column: u32 },
	#[cfg(feature = "code")]
	#[error("prelude error at {line}:{column}")]
	Prelude { message: String, line: u32, column: u32 },
	#[cfg(feature = "code")]
	#[error("replay diverged at entry {entry}")]
	Mismatch { entry: usize, recorded: Option<Entry>, actual: Option<Entry> },
	#[cfg(feature = "code")]
	#[error("program stalled")]
	Stalled,
	#[error("guest trapped")]
	Trap,
}

impl fmt::Debug for Error {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Display::fmt(self, f)
	}
}

/// A shared bound on the CPU work an async host submits to Tokio.
pub struct BlockingPool {
	admitted: Arc<Semaphore>,
	running: Arc<Semaphore>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PoolError {
	#[error("blocking queue full")]
	Busy,
	#[error("blocking task failed")]
	Failed,
}

impl BlockingPool {
	/// Returns None for zero workers or an unrepresentable total capacity.
	pub fn new(workers: usize, queue: usize) -> Option<Self> {
		let capacity = workers.checked_add(queue)?;
		if workers == 0 || capacity > Semaphore::MAX_PERMITS {
			return None;
		}
		Some(Self { admitted: Arc::new(Semaphore::new(capacity)), running: Arc::new(Semaphore::new(workers)) })
	}

	/// Refuse excess work immediately. Canceling the waiter releases a queue
	/// place, but canceling after dispatch cannot free a still-running worker.
	pub async fn run<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static) -> Result<T, PoolError> {
		let place = self.admitted.clone().try_acquire_owned().map_err(|_| PoolError::Busy)?;
		let worker = self.running.clone().acquire_owned().await.map_err(|_| PoolError::Failed)?;
		tokio::task::spawn_blocking(move || {
			let _permits = (place, worker);
			work()
		})
		.await
		.map_err(|_| PoolError::Failed)
	}
}
