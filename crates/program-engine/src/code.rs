//! Only compiled modules are cached. A replay drops the stripper before
//! starting QuickJS and gives it exactly the remaining fuel.
use std::{borrow::Cow, fmt::Write, sync::Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wasmi::{Instance, Memory, Store, WasmParams, WasmResults};

use crate::{
	Engine, EngineId, Error, Language, Limits, Program, limits,
	module::{check_sections, store_error, translation_error, trap},
};

const INTERPRETER: &[u8] = include_bytes!("../guests/quickjs.wasm");
const STRIPPER: &[u8] = include_bytes!("../guests/strip.wasm");
const REALM: &str = include_str!("../guests/quickjs/realm.js");
const HEADER: usize = 16;
const HEAP: u32 = 48 * 1024 * 1024;
pub(crate) const ARGUMENTS: usize = 64 * 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CodeId {
	pub engine: EngineId,
	pub limits: Limits,
	pub language: Language,
	pub interpreter_sha256: [u8; 32],
	pub stripper_sha256: Option<[u8; 32]>,
	pub realm_sha256: [u8; 32],
	pub prelude_sha256: [u8; 32],
	pub source_sha256: [u8; 32],
}

impl Engine {
	/// Store this with the first entry. Pass its engine to Run::agrees_with.
	pub fn code_id(&self, p: &Program, limits: Limits) -> CodeId {
		let mut engine = self.identity();
		engine.profile = "code-v1".into();
		engine.abi = "quickjs-replay-v1".into();
		engine.runtime.push_str(include_str!("code-runtime.txt"));
		let interpreter = Sha256::digest(INTERPRETER);
		let realm = Sha256::digest(REALM);
		let stripper = (p.language == Language::Ts).then(|| Sha256::digest(STRIPPER));
		for (name, hash) in [("quickjs", Some(interpreter)), ("realm", Some(realm)), ("strip", stripper)] {
			if let Some(hash) = hash {
				engine.runtime.push_str(name);
				engine.runtime.push(' ');
				for byte in hash {
					write!(engine.runtime, "{byte:02x}").unwrap();
				}
				engine.runtime.push('\n');
			}
		}
		CodeId {
			engine,
			limits: limits.code(),
			language: p.language,
			interpreter_sha256: interpreter.into(),
			stripper_sha256: stripper.map(Into::into),
			realm_sha256: realm.into(),
			prelude_sha256: Sha256::digest(&p.prelude).into(),
			source_sha256: Sha256::digest(&p.source).into(),
		}
	}
}

#[derive(Default)]
pub(crate) struct Guests {
	js: Mutex<Option<wasmi::Module>>,
	ts: Mutex<Option<wasmi::Module>>,
}

struct Guest {
	store: Store<limits::Budget>,
	instance: Instance,
	memory: Memory,
	base: usize,
}

impl Guest {
	fn new(cache: &Mutex<Option<wasmi::Module>>, wasm: &[u8], limits: Limits) -> Result<Self, Error> {
		let compile = || {
			check_sections(wasm)?;
			let engine = wasmi::Engine::new(&limits::config(limits.depth));
			wasmi::Module::new(&engine, wasm).map_err(translation_error)
		};
		// Cache successful translations only. A host allocation failure is retryable.
		let module = if limits.depth == Limits::CODE.depth {
			let mut slot = cache.lock().unwrap();
			match &*slot {
				Some(module) => module.clone(),
				None => slot.insert(compile()?).clone(),
			}
		} else {
			compile()?
		};
		let mut store = Store::new(module.engine(), limits.store());
		store.limiter(|limit| limit);
		store.set_fuel(limits.fuel).map_err(trap)?;
		let instance = Instance::new(&mut store, &module, &[]).map_err(|e| store_error(&store, e))?;
		let memory = instance.get_memory(&store, "memory").ok_or(Error::BadAbi)?;
		let mut guest = Self { store, instance, memory, base: 0 };
		guest.base = guest.call::<_, u32>("buffer", ())? as usize;
		Ok(guest)
	}

	fn call<P: WasmParams, R: WasmResults>(&mut self, name: &str, params: P) -> Result<R, Error> {
		let function = self.instance.get_typed_func::<P, R>(&self.store, name).map_err(|_| Error::BadAbi)?;
		function.call(&mut self.store, params).map_err(|e| store_error(&self.store, e))
	}

	fn remaining(&self) -> Result<u64, Error> {
		self.store.get_fuel().map_err(trap)
	}

	fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<u32, Error> {
		let start = self.base.checked_add(offset).ok_or(Error::BadAbi)?;
		self.memory.write(&mut self.store, start, bytes).map_err(|_| Error::BadAbi)?;
		Ok(bytes.len() as u32)
	}

	fn read(&self, offset: usize, len: usize) -> Result<&[u8], Error> {
		let start = self.base.checked_add(offset).ok_or(Error::BadAbi)?;
		self.memory.data(&self.store).get(start..start.checked_add(len).ok_or(Error::BadAbi)?).ok_or(Error::BadAbi)
	}

	fn word(&self, offset: usize) -> Result<u32, Error> {
		Ok(u32::from_le_bytes(self.read(offset, 4)?.try_into().unwrap()))
	}
}

fn strip(guests: &Guests, source: &str, limits: &mut Limits) -> Result<String, Error> {
	let mut guest = Guest::new(&guests.ts, STRIPPER, *limits)?;
	let len = guest.write(0, source.as_bytes())?;
	let size: i32 = guest.call("strip", len)?;
	limits.fuel = guest.remaining()?;
	match size {
		-1 => Err(Error::UnsupportedSyntax),
		-502..=-2 => {
			let offset = guest.word(0)? as usize;
			let before = source.get(..offset).ok_or(Error::BadAbi)?;
			let (line, tail) = lines(before).enumerate().last().unwrap();
			let message = message(guest.read(4, (-size - 2) as usize)?);
			Err(Error::Program { message, line: line as u32 + 1, column: tail.encode_utf16().count() as u32 + 1 })
		}
		0..=32768 => String::from_utf8(guest.read(0, size as usize)?.to_vec()).map_err(|_| Error::BadAbi),
		_ => Err(Error::BadAbi),
	}
}

fn lines(source: &str) -> impl Iterator<Item = &str> {
	source.split(['\n', '\u{2028}', '\u{2029}']).flat_map(|s| s.strip_suffix('\r').unwrap_or(s).split('\r'))
}

fn message(bytes: &[u8]) -> String {
	let bytes = &bytes[..bytes.len().min(500)];
	let text = std::str::from_utf8(bytes).unwrap_or_else(|e| std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap());
	text.into()
}

pub(crate) enum Poll<'a> {
	Ask(&'a str, &'a [u8]),
	Idle,
	Done(&'a [u8]),
}

pub(crate) struct Interpreter<'a> {
	guest: Guest,
	prelude: &'a str,
	source: Cow<'a, str>,
}

impl<'a> Interpreter<'a> {
	pub(crate) fn start(
		guests: &Guests,
		program: &'a Program,
		input: &[u8],
		mut limits: Limits,
	) -> Result<Self, Error> {
		let source = match program.language {
			Language::Js => Cow::Borrowed(program.source.as_str()),
			Language::Ts => Cow::Owned(strip(guests, &program.source, &mut limits)?),
		};
		let mut guest = Guest::new(&guests.js, INTERPRETER, limits)?;
		guest.call::<_, ()>("_initialize", ())?;
		let mut js = Self { guest, source, prelude: &program.prelude };
		let len = js.guest.write(HEADER, input)?;
		js.call::<_, ()>("init", (len, HEAP, limits.output as u32, ARGUMENTS as u32))?;
		for part in 0..=2 {
			let text = match part {
				0 => REALM,
				1 if js.prelude.is_empty() => continue,
				1 => js.prelude,
				_ => &js.source,
			};
			let len = js.guest.write(HEADER, text.as_bytes())?;
			js.call::<_, ()>("evaluate", (part, len))?;
		}
		Ok(js)
	}

	fn call<P: WasmParams, R: WasmResults>(&mut self, name: &str, params: P) -> Result<R, Error> {
		match self.guest.call(name, params) {
			Err(Error::Trap) => Err(self.diagnostic()?),
			result => result,
		}
	}

	fn diagnostic(&self) -> Result<Error, Error> {
		Ok(match self.guest.word(0)? {
			1 => Error::Memory,
			2 => Error::Depth,
			3 => Error::InvalidJson,
			4 => Error::OutputSize,
			status @ (5 | 6) => {
				let line = self.guest.word(4)?.max(1);
				let raw = self.guest.word(8)?.max(1);
				let message = message(self.guest.read(HEADER, self.guest.word(12)?.min(500) as usize)?);
				// The stripper pads erased types to the original UTF-16 width.
				let text = if status == 6 { self.prelude } else { &self.source };
				let row = lines(text).nth(line as usize - 1).unwrap_or_default();
				let column = raw
					.saturating_add(row.chars().take(raw as usize - 1).filter(|c| c.len_utf16() == 2).count() as u32);
				if status == 6 {
					Error::Prelude { message, line, column }
				} else {
					Error::Program { message, line, column }
				}
			}
			7 => Error::RequestLimit,
			_ => Error::Trap,
		})
	}

	pub(crate) fn remaining(&self) -> Result<u64, Error> {
		self.guest.remaining()
	}

	pub(crate) fn answer(&mut self, n: u32, rejected: bool, bytes: &[u8]) -> Result<(), Error> {
		let len = self.guest.write(HEADER, bytes)?;
		self.call("answer", (n, i32::from(rejected), len))
	}

	pub(crate) fn poll(&mut self) -> Result<Poll<'_>, Error> {
		let len: i32 = self.call("poll", ())?;
		if len == -1 {
			return Ok(Poll::Idle);
		}
		let name = self.guest.word(12)? as usize;
		let bytes = self.guest.read(HEADER, len as usize)?;
		if name == 0 {
			return Ok(Poll::Done(bytes));
		}
		let (name, args) = bytes.split_at_checked(name).ok_or(Error::BadAbi)?;
		Ok(Poll::Ask(std::str::from_utf8(name).map_err(|_| Error::InvalidJson)?, args))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn thrown_error_is_metered_through_diagnostic_capture() {
		let limits = Limits::CODE;
		let program = Program {
			language: Language::Js,
			source: "(async()=>{throw Error('bad')})()".into(),
			prelude: String::new(),
		};
		let mut js = Interpreter::start(&Guests::default(), &program, b"null", limits).unwrap();
		assert_eq!(js.poll().err(), Some(Error::Program { message: "Error: bad".into(), line: 1, column: 12 }));
		assert_eq!(limits.fuel - js.remaining().unwrap(), 14_102_540);
	}
}
