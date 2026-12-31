use serde::{Deserialize, Serialize};
use wasmi::{
	CompilationMode, Config, EnforcedLimits, ResourceLimiter, StoreLimits, StoreLimitsBuilder,
	errors::{LimiterError, MemoryError, TableError},
};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
pub(crate) const TABLE_ELEMENTS: usize = 4096;

/// Byte counts, except for fuel, WebAssembly call frames and log lines.
/// A caller may lower any limit. Larger values never raise a policy maximum.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Limits {
	pub fuel: u64,
	pub memory: u64,
	pub program: u64,
	pub input: u64,
	/// For individual answers in a history. A contract takes only input.
	pub answer: u64,
	pub output: u64,
	pub depth: u32,
	/// Code only. Zero disables logging. Contracts omit both fields.
	#[cfg(feature = "code")]
	#[serde(default, skip_serializing_if = "is_zero")]
	pub log_lines: u32,
	#[cfg(feature = "code")]
	#[serde(default, skip_serializing_if = "is_zero")]
	pub log_bytes: u64,
}

#[cfg(feature = "code")]
fn is_zero<T: Default + PartialEq>(value: &T) -> bool {
	*value == T::default()
}

impl Limits {
	pub const CONTRACT: Self = Self {
		fuel: 250_000_000,
		memory: 16 * MIB,
		program: MIB,
		input: 64 * KIB,
		answer: 64 * KIB,
		output: 64 * KIB,
		depth: 1024,
		#[cfg(feature = "code")]
		log_lines: 0,
		#[cfg(feature = "code")]
		log_bytes: 0,
	};

	#[cfg(feature = "code")]
	pub const CODE: Self = Self {
		fuel: 2_000_000_000,
		memory: 64 * MIB,
		program: 32 * KIB,
		answer: MIB,
		output: 256 * KIB,
		log_lines: 16,
		log_bytes: KIB,
		..Self::CONTRACT
	};

	#[cfg(feature = "code")]
	pub fn code(self) -> Self {
		self.capped(Self::CODE)
	}

	/// The values to record for a contract call.
	pub fn contract(self) -> Self {
		self.capped(Self::CONTRACT)
	}

	fn capped(self, max: Self) -> Self {
		Self {
			fuel: self.fuel.min(max.fuel),
			memory: self.memory.min(max.memory),
			program: self.program.min(max.program),
			input: self.input.min(max.input),
			answer: self.answer.min(max.answer),
			output: self.output.min(max.output),
			depth: self.depth.min(max.depth),
			#[cfg(feature = "code")]
			log_lines: self.log_lines.min(max.log_lines),
			#[cfg(feature = "code")]
			log_bytes: self.log_bytes.min(max.log_bytes),
		}
	}

	pub(crate) fn store(self) -> Budget {
		let limits = StoreLimitsBuilder::new()
			.instances(1)
			.memories(1)
			.memory_size(self.memory as usize)
			.tables(1)
			.table_elements(TABLE_ELEMENTS)
			.trap_on_grow_failure(true)
			.build();
		Budget { limits, host_memory: false }
	}
}

/// StoreLimits traps every failed growth. Let Wasmi propagate fuel failures
/// and remember allocation failures that it would otherwise turn into -1.
pub(crate) struct Budget {
	limits: StoreLimits,
	pub(crate) host_memory: bool,
}

impl ResourceLimiter for Budget {
	fn memory_growing(&mut self, current: usize, desired: usize, maximum: Option<usize>) -> Result<bool, LimiterError> {
		self.limits.memory_growing(current, desired, maximum)
	}

	fn table_growing(&mut self, current: usize, desired: usize, maximum: Option<usize>) -> Result<bool, LimiterError> {
		self.limits.table_growing(current, desired, maximum)
	}

	fn memory_grow_failed(&mut self, error: &MemoryError) -> Result<(), LimiterError> {
		if matches!(error, MemoryError::OutOfFuel { .. }) {
			return Ok(());
		}
		self.host_memory = matches!(error, MemoryError::OutOfSystemMemory);
		self.limits.memory_grow_failed(error)
	}

	fn table_grow_failed(&mut self, error: &TableError) -> Result<(), LimiterError> {
		if matches!(error, TableError::OutOfFuel { .. }) {
			return Ok(());
		}
		self.host_memory = matches!(error, TableError::OutOfSystemMemory);
		self.limits.table_grow_failed(error)
	}

	fn instances(&self) -> usize {
		self.limits.instances()
	}

	fn tables(&self) -> usize {
		self.limits.tables()
	}

	fn memories(&self) -> usize {
		self.limits.memories()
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
		.wasm_mutable_global(true)
		.wasm_sign_extension(true)
		.wasm_saturating_float_to_int(true)
		.wasm_multi_value(false)
		.wasm_multi_memory(false)
		.wasm_bulk_memory(true)
		.wasm_reference_types(true)
		.wasm_tail_call(true)
		.wasm_extended_const(true)
		.wasm_custom_page_sizes(false)
		.wasm_memory64(false)
		.wasm_wide_arithmetic(false)
		.wasm_simd(false)
		.wasm_relaxed_simd(false)
		.floats(true)
		.set_min_stack_height(1000)
		.set_max_cached_stacks(2)
		.set_max_recursion_depth(depth as usize)
		.set_max_stack_height(2 * MIB as usize);
	config
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn config_rejects_disabled_proposals_without_the_section_checks() {
		let engine = wasmi::Engine::new(&config(1024));
		for source in ["(module (memory i64 1))", "(module (func (local v128)))", "(module (memory 1) (memory 1))"] {
			assert!(wasmi::Module::new(&engine, wat::parse_str(source).unwrap()).is_err());
		}
	}

	#[test]
	fn saved_byte_counts_are_fixed_width() {
		let l = Limits::CONTRACT;
		for field in [l.memory, l.program, l.input, l.answer, l.output] {
			assert_eq!(std::any::type_name_of_val(&field), "u64");
		}
	}
}
