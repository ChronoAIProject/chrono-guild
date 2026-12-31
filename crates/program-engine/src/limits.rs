use serde::{Deserialize, Serialize};
use wasmi::{CompilationMode, Config, EnforcedLimits, StoreLimits, StoreLimitsBuilder};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;
pub(crate) const TABLE_ELEMENTS: usize = 4096;

/// Byte counts, except for fuel and the number of WebAssembly call frames.
/// A caller may lower any limit. Larger values never raise a policy maximum.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Limits {
	pub fuel: u64,
	pub memory: usize,
	pub program: usize,
	pub input: usize,
	/// For individual answers in a history. A contract takes only input.
	pub answer: usize,
	pub output: usize,
	pub depth: u32,
}

impl Limits {
	pub const CONTRACT: Self = Self {
		fuel: 250_000_000,
		memory: 16 * MIB,
		program: 2 * MIB,
		input: 64 * KIB,
		answer: 64 * KIB,
		output: 64 * KIB,
		depth: 1024,
	};

	/// The values to record for a contract call.
	pub fn contract(self) -> Self {
		let max = Self::CONTRACT;
		Self {
			fuel: self.fuel.min(max.fuel),
			memory: self.memory.min(max.memory),
			program: self.program.min(max.program),
			input: self.input.min(max.input),
			answer: self.answer.min(max.answer),
			output: self.output.min(max.output),
			depth: self.depth.min(max.depth),
		}
	}

	pub(crate) fn store(self) -> StoreLimits {
		StoreLimitsBuilder::new()
			.instances(1)
			.memories(1)
			.memory_size(self.memory)
			.tables(1)
			.table_elements(TABLE_ELEMENTS)
			.trap_on_grow_failure(true)
			.build()
	}
}

impl Default for Limits {
	fn default() -> Self {
		Self::CONTRACT
	}
}

pub(crate) fn config(depth: u32) -> Config {
	let mut config = Config::default();
	config
		.consume_fuel(true)
		.compilation_mode(CompilationMode::Eager)
		.enforced_limits(EnforcedLimits::strict())
		.allow_start_fn(false)
		.ignore_custom_sections(true)
		.wasm_multi_memory(false)
		.set_max_recursion_depth(depth as usize)
		.set_max_stack_height(2 * MIB);
	config
}
