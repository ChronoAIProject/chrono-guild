use std::{
	collections::VecDeque,
	fmt,
	ops::Range,
	sync::{Arc, Mutex},
};

use sha2::{Digest, Sha256};
use wasmi::{
	ExternType, Instance, Store, TrapCode,
	ValType::{I32, I64},
	errors::{ErrorKind, InstantiationError, MemoryError, TableError},
};
use wasmparser::{ElementItems, Parser, Payload};

use crate::{ContractId, EngineId, Error, Export, Limits, Run, limits};

const CACHE_SIZE: usize = 8;
const CACHE_BYTES: usize = 4 * 1024 * 1024;

/// A bounded cache scoped to one engine identity.
pub struct Engine {
	cache: Mutex<VecDeque<Module>>,
	#[cfg(feature = "code")]
	pub(crate) guests: crate::code::Guests,
}

/// Immutable, validated code. Dropping the last copy also releases the
/// underlying Wasmi engine, which owns the translated functions.
#[derive(Clone)]
pub struct Module {
	hash: [u8; 32],
	bytes: Arc<[u8]>,
	depth: u32,
	code: wasmi::Module,
}

impl Module {
	pub fn sha256(&self) -> [u8; 32] {
		self.hash
	}
}

impl fmt::Debug for Module {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Module").field("sha256", &self.hash).finish_non_exhaustive()
	}
}

impl Engine {
	pub fn new() -> Result<Self, Error> {
		Ok(Self {
			cache: Mutex::new(VecDeque::new()),
			#[cfg(feature = "code")]
			guests: Default::default(),
		})
	}

	pub fn identity(&self) -> EngineId {
		EngineId {
			release: env!("CARGO_PKG_VERSION").into(),
			runtime: include_str!("runtime.txt").into(),
			metering: "wasmi-2.0.6-default-eager".into(),
			profile: "contract-v1".into(),
			abi: "wasm32-le64-v1".into(),
		}
	}

	pub fn contract_id(&self, module: &Module, limits: Limits) -> ContractId {
		ContractId { engine: self.identity(), module_sha256: module.sha256(), limits: limits.contract() }
	}

	/// Check section limits, validate the whole binary, then check exports before caching.
	pub fn load(&self, wasm: &[u8]) -> Result<Module, Error> {
		if wasm.len() as u64 > Limits::CONTRACT.program {
			return Err(Error::ProgramSize);
		}
		self.compile(wasm, Sha256::digest(wasm).into(), Limits::CONTRACT.depth)
	}

	fn compile(&self, wasm: &[u8], hash: [u8; 32], depth: u32) -> Result<Module, Error> {
		let matches = |m: &&Module| m.hash == hash && m.depth == depth;
		if let Some(m) = self.cache.lock().unwrap().iter().find(matches) {
			return Ok(m.clone());
		}

		// Never hold the cache lock during validation, translation or execution.
		check_sections(wasm)?;
		let engine = wasmi::Engine::new(&limits::config(depth));
		let code = wasmi::Module::new(&engine, wasm).map_err(translation_error)?;
		check_exports(&code)?;
		let module = Module { hash, bytes: wasm.into(), depth, code };

		let mut cache = self.cache.lock().unwrap();
		if let Some(m) = cache.iter().find(matches) {
			return Ok(m.clone());
		}
		let mut bytes = wasm.len() + cache.iter().map(|m| m.bytes.len()).sum::<usize>();
		while cache.len() == CACHE_SIZE || bytes > CACHE_BYTES {
			bytes -= cache.pop_front().unwrap().bytes.len();
		}
		cache.push_back(module.clone());
		Ok(module)
	}

	/// Input and output are sequences of little-endian u64 words. All lengths
	/// and addresses in the interface count bytes.
	pub fn call(&self, m: &Module, export: Export, input: &[u8], limits: Limits) -> Result<Run<Vec<u8>>, Error> {
		let limits = limits.contract();
		if m.bytes.len() as u64 > limits.program {
			return Err(Error::ProgramSize);
		}
		if input.len() as u64 > limits.input {
			return Err(Error::InputSize);
		}
		if !input.len().is_multiple_of(8) {
			return Err(Error::BadAbi);
		}
		if limits.depth == 0 {
			return Err(Error::Depth);
		}
		// Wasmi fixes the stack bounds at translation time.
		let restricted;
		let code = if limits.depth == m.depth {
			&m.code
		} else {
			restricted = self.compile(&m.bytes, m.hash, limits.depth)?;
			&restricted.code
		};

		let mut store = Store::new(code.engine(), limits.store());
		store.limiter(|limit| limit);
		store.set_fuel(limits.fuel).map_err(trap)?;
		let instance = Instance::new(&mut store, code, &[]).map_err(|e| store_error(&store, e))?;
		let memory = instance.get_memory(&store, "memory").ok_or(Error::BadAbi)?;
		let pointer = instance.get_typed_func::<(), i32>(&store, "input").map_err(|_| Error::BadAbi)?;
		let address = pointer.call(&mut store, ()).map_err(|e| store_error(&store, e))? as u32;
		let range = words(address, input.len(), memory.data_size(&store))?;
		memory.data_mut(&mut store)[range].copy_from_slice(input);

		let name = match export {
			Export::Start => "start",
			Export::Next => "next",
		};
		let function = instance.get_typed_func::<i32, i64>(&store, name).map_err(|_| Error::BadAbi)?;
		let packed = function.call(&mut store, input.len() as i32).map_err(|e| store_error(&store, e))? as u64;
		let len = (packed >> 32) as usize;
		if len as u64 > limits.output {
			return Err(Error::OutputSize);
		}
		let range = words(packed as u32, len, memory.data_size(&store))?;
		Ok(Run { value: memory.data(&store)[range].to_vec(), steps: limits.fuel - store.get_fuel().map_err(trap)? })
	}
}

fn words(address: u32, len: usize, size: usize) -> Result<Range<usize>, Error> {
	let start = address as usize;
	let end = start.checked_add(len).ok_or(Error::BadAbi)?;
	if !start.is_multiple_of(8) || !len.is_multiple_of(8) || end > size {
		return Err(Error::BadAbi);
	}
	Ok(start..end)
}

// Inspect declarations first so even an unsupported import names its origin.
// Wasmi then validates and translates the complete module with strict limits.
pub(crate) fn check_sections(wasm: &[u8]) -> Result<(), Error> {
	const FUNCTION_LOCALS: u32 = 1024;
	const MODULE_LOCALS: u32 = 100_000;
	const TYPES: u32 = 1000;
	let mut remaining_locals = MODULE_LOCALS;
	let mut remaining_elements = limits::TABLE_ELEMENTS as u32;
	for section in Parser::new(0).parse_all(wasm) {
		match section.map_err(|_| Error::InvalidModule)? {
			Payload::Version { num, .. } if num != 1 => return Err(Error::Version),
			Payload::ImportSection(imports) => {
				if let Some(import) = imports.into_iter().next() {
					let import = import.map_err(|_| Error::InvalidModule)?;
					let name = |s: &str| s[..s.floor_char_boundary(100)].to_owned();
					return Err(Error::Import(name(import.module), name(import.name)));
				}
			}
			Payload::StartSection { .. } => return Err(Error::BadAbi),
			Payload::TableSection(tables) => {
				if tables.count() > 1 {
					return Err(Error::Memory);
				}
				for table in tables {
					let ty = table.map_err(|_| Error::InvalidModule)?.ty;
					if ty.table64 || ty.shared {
						return Err(Error::BadAbi);
					}
					if ty.initial > limits::TABLE_ELEMENTS as u64 {
						return Err(Error::Memory);
					}
				}
			}
			Payload::MemorySection(memories) => {
				if memories.count() > 1 {
					return Err(Error::Memory);
				}
				for memory in memories {
					let ty = memory.map_err(|_| Error::InvalidModule)?;
					if ty.memory64 || ty.shared || ty.page_size_log2.is_some() {
						return Err(Error::BadAbi);
					}
					if ty.initial > Limits::CONTRACT.memory / 65536 {
						return Err(Error::Memory);
					}
				}
			}
			Payload::TypeSection(types) => {
				if types.count() > TYPES {
					return Err(Error::InvalidModule);
				}
				// Each supported group contains exactly one function type.
				for ty in types.into_iter_err_on_gc_types() {
					ty.map_err(|_| Error::InvalidModule)?;
				}
			}
			Payload::ElementSection(segments) => {
				for segment in segments {
					let count = match segment.map_err(|_| Error::InvalidModule)?.items {
						ElementItems::Functions(items) => items.count(),
						ElementItems::Expressions(_, items) => items.count(),
					};
					remaining_elements = remaining_elements.checked_sub(count).ok_or(Error::InvalidModule)?;
				}
			}
			Payload::CodeSectionEntry(body) => {
				let mut remaining = FUNCTION_LOCALS;
				for local in body.get_locals_reader().map_err(|_| Error::InvalidModule)? {
					let (count, _) = local.map_err(|_| Error::InvalidModule)?;
					remaining = remaining.checked_sub(count).ok_or(Error::InvalidModule)?;
					remaining_locals = remaining_locals.checked_sub(count).ok_or(Error::InvalidModule)?;
				}
			}
			_ => {}
		}
	}
	Ok(())
}

fn check_exports(module: &wasmi::Module) -> Result<(), Error> {
	if module.exports().count() != 4 || !matches!(module.get_export("memory"), Some(ExternType::Memory(_))) {
		return Err(Error::BadAbi);
	}
	for (name, params, result) in [("input", &[][..], I32), ("start", &[I32][..], I64), ("next", &[I32][..], I64)] {
		let Some(ExternType::Func(ty)) = module.get_export(name) else {
			return Err(Error::BadAbi);
		};
		if ty.params() != params || ty.results() != [result] {
			return Err(Error::BadAbi);
		}
	}
	Ok(())
}

pub(crate) fn translation_error(error: wasmi::Error) -> Error {
	// Wasmi 2.0.6 exposes the Translation variant but keeps its inner enum private.
	match error.kind() {
		ErrorKind::Translation(reason) => translation_reason(&reason.to_string()),
		_ => Error::InvalidModule,
	}
}

fn translation_reason(reason: &str) -> Error {
	match reason {
		"ran out of system memory during translation" => Error::HostMemory,
		_ => Error::InvalidModule,
	}
}

pub(crate) fn store_error(store: &Store<limits::Budget>, error: wasmi::Error) -> Error {
	if store.data().host_memory { Error::HostMemory } else { trap(error) }
}

pub(crate) fn trap(error: wasmi::Error) -> Error {
	use InstantiationError::{FailedToInstantiateMemory, FailedToInstantiateTable};

	match (error.as_trap_code(), error.kind()) {
		(Some(TrapCode::OutOfFuel), _) => Error::Steps,
		(Some(TrapCode::StackOverflow), _) => Error::Depth,
		(Some(TrapCode::OutOfSystemMemory), _)
		| (_, ErrorKind::Memory(MemoryError::OutOfSystemMemory) | ErrorKind::Table(TableError::OutOfSystemMemory))
		| (
			_,
			ErrorKind::Instantiation(
				FailedToInstantiateMemory(MemoryError::OutOfSystemMemory)
				| FailedToInstantiateTable(TableError::OutOfSystemMemory),
			),
		) => Error::HostMemory,
		(Some(TrapCode::GrowthOperationLimited), _)
		| (_, ErrorKind::Instantiation(FailedToInstantiateMemory(_) | FailedToInstantiateTable(_))) => Error::Memory,
		_ => Error::Trap,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_validated_modules_stay_in_the_bounded_cache() {
		let engine = Engine::new().unwrap();
		assert_eq!(engine.load(b"invalid").unwrap_err(), Error::InvalidModule);
		assert!(engine.cache.lock().unwrap().is_empty());

		let wasm = include_bytes!("../tests/fixtures/fold.wasm");
		let first = engine.load(wasm).unwrap();
		let owner = first.code.engine().weak();
		assert!(wasmi::Engine::same(first.code.engine(), engine.load(wasm).unwrap().code.engine()));
		for n in 1..=CACHE_SIZE {
			// A different custom section changes the digest but not the program.
			let mut other = wasm.to_vec();
			other.extend_from_slice(&[0, 3, 1, b'x', n as u8]);
			assert_ne!(first.sha256(), engine.load(&other).unwrap().sha256());
		}
		assert_eq!(engine.cache.lock().unwrap().len(), CACHE_SIZE);
		engine.call(&first, Export::Start, &60u64.to_le_bytes(), Limits::CONTRACT).unwrap();
		drop(first);
		assert!(owner.upgrade().is_none());
	}

	// Pad the fixture with a custom section whose length takes three LEB128 bytes.
	fn padded_module(size: usize, tag: u8) -> Vec<u8> {
		let mut wasm = include_bytes!("../tests/fixtures/fold.wasm").to_vec();
		let len = size - wasm.len() - 4;
		wasm.extend_from_slice(&[0, len as u8 | 128, (len >> 7) as u8 | 128, (len >> 14) as u8, 0]);
		wasm.resize(size, tag);
		wasm
	}

	#[test]
	fn a_contract_can_fill_exactly_one_mebibyte() {
		let engine = Engine::new().unwrap();
		engine.load(&padded_module(1 << 20, 0)).unwrap();
		assert_eq!(engine.load(&padded_module((1 << 20) + 1, 0)).unwrap_err(), Error::ProgramSize);
	}

	#[test]
	fn the_cache_evicts_enough_modules_to_stay_within_four_mebibytes() {
		let engine = Engine::new().unwrap();
		for n in 0..4 {
			engine.load(&padded_module(256 << 10, n)).unwrap();
		}
		for n in 0..3 {
			engine.load(&padded_module(1 << 20, n)).unwrap();
		}
		assert_eq!(engine.cache.lock().unwrap().len(), 7);
		engine.load(&padded_module(1 << 20, 3)).unwrap();
		let cache = engine.cache.lock().unwrap();
		assert_eq!(cache.len(), 4);
		assert!(cache.iter().all(|module| module.bytes.len() == 1 << 20));
	}

	#[test]
	fn translation_memory_failure_is_a_host_error() {
		let message = "ran out of system memory during translation";
		assert_eq!(translation_reason(message), Error::HostMemory);
		assert_eq!(translation_reason("too many function results"), Error::InvalidModule);
		// Only a translation error can supply this diagnostic.
		assert_eq!(translation_error(wasmi::Error::new(message)), Error::InvalidModule);
	}

	#[test]
	fn host_exhaustion_is_distinct_from_a_guest_limit() {
		use wasmi::ResourceLimiter;
		for error in [
			TrapCode::OutOfSystemMemory.into(),
			MemoryError::OutOfSystemMemory.into(),
			TableError::OutOfSystemMemory.into(),
			InstantiationError::FailedToInstantiateMemory(MemoryError::OutOfSystemMemory).into(),
			InstantiationError::FailedToInstantiateTable(TableError::OutOfSystemMemory).into(),
		] {
			assert_eq!(trap(error), Error::HostMemory);
		}
		let mut store = Store::new(&wasmi::Engine::default(), Limits::CONTRACT.store());
		assert_eq!(store_error(&store, TrapCode::GrowthOperationLimited.into()), Error::Memory);
		assert!(store.data_mut().memory_grow_failed(&MemoryError::OutOfSystemMemory).is_err());
		assert_eq!(store_error(&store, TrapCode::GrowthOperationLimited.into()), Error::HostMemory);
		let mut store = Store::new(&wasmi::Engine::default(), Limits::CONTRACT.store());
		assert!(store.data_mut().table_grow_failed(&TableError::OutOfSystemMemory).is_err());
		assert_eq!(store_error(&store, TrapCode::GrowthOperationLimited.into()), Error::HostMemory);
	}
}
