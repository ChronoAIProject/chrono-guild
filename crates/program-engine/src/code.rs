//! Only compiled modules are cached. A replay drops the stripper before
//! starting QuickJS and gives it exactly the remaining fuel.
use std::{borrow::Cow, fmt::Write, sync::Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wasmi::{Instance, Memory, Store, WasmParams, WasmResults};

use crate::{
	Data, Engine, EngineId, Error, Fault, Language, Limits, Outcome, Program, Replay, limits,
	module::{check_sections, store_error, translation_error, trap},
};

const INTERPRETER: &[u8] = include_bytes!("../guests/quickjs.wasm");
const STRIPPER: &[u8] = include_bytes!("../guests/strip.wasm");
const REALM: &str = include_str!("../guests/quickjs/realm.js");
// The guest keeps the summary separate from the reusable payload buffer
// so we can still read it after a trap without spending more guest fuel.
const LOG: usize = 36;
const HEADER: usize = LOG + 1024;
const HEAP: u32 = 48 * 1024 * 1024;
const MAX_REQUESTS: u32 = 50;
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
	#[serde(default)]
	pub bindings_sha256: [u8; 32],
}

impl Engine {
	/// Store this with the first entry. The host must separately save and
	/// compare the original input, including JSON property order. Pass the
	/// complete identity to [Replay::agrees_with].
	pub fn code_id(&self, p: &Program, limits: Limits) -> CodeId {
		let mut engine = self.identity();
		engine.profile = "code-v1".into();
		engine.abi = "quickjs-replay-v2".into();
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
			bindings_sha256: Sha256::digest(p.bindings.as_str()).into(),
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
		Ok(Self { store, instance, memory, base: 0 })
	}

	fn locate_buffer(&mut self) -> Result<(), Error> {
		self.base = self.call::<_, u32>("buffer", ())? as usize;
		Ok(())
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

fn strip(guest: &mut Guest, source: &str) -> Result<Result<String, Fault>, Error> {
	guest.locate_buffer()?;
	let len = guest.write(0, source.as_bytes())?;
	let size: i32 = guest.call("strip", len)?;
	match size {
		-502..=-2 => {
			let offset = guest.word(0)? as usize;
			let before = source.get(..offset).ok_or(Error::BadAbi)?;
			let (line, tail) = lines(before).enumerate().last().unwrap();
			let message = message(guest.read(4, (-size - 2) as usize)?);
			Ok(Err(Fault::Syntax { message, line: line as u32 + 1, column: tail.encode_utf16().count() as u32 + 1 }))
		}
		0..=32768 => Ok(Ok(String::from_utf8(guest.read(0, size as usize)?.to_vec()).map_err(|_| Error::BadAbi)?)),
		_ => Err(Error::BadAbi),
	}
}

fn lines(source: &str) -> impl Iterator<Item = &str> {
	source.split("\r\n").flat_map(|s| s.split(['\r', '\n', '\u{2028}', '\u{2029}']))
}

fn message(bytes: &[u8]) -> String {
	let bytes = &bytes[..bytes.len().min(500)];
	let text = std::str::from_utf8(bytes).unwrap_or_else(|e| std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap());
	text.into()
}

pub(crate) enum Poll<'a> {
	Ask(u32, &'a str, &'a [u8]),
	Idle,
	End(Outcome),
}

pub(crate) struct Interpreter<'a> {
	guest: Guest,
	prelude: &'a str,
	source: Cow<'a, str>,
	pub(crate) open: Vec<u32>,
	polled: u32,
}

fn resource_fault(error: Error) -> Result<Fault, Error> {
	match error {
		Error::Steps => Ok(Fault::Steps),
		Error::Memory => Ok(Fault::Memory),
		Error::Depth => Ok(Fault::Depth),
		other => Err(other),
	}
}

fn early(fault: Fault, steps: u64) -> Replay {
	Replay { outcome: Outcome::Failed(fault), steps, issued: 0, open: Vec::new(), log: Vec::new() }
}

pub(crate) fn execute(
	guests: &Guests,
	program: &Program,
	input: &Data,
	mut limits: Limits,
	run: impl FnOnce(&mut Interpreter) -> Result<Outcome, Error>,
) -> Result<Replay, Error> {
	let fuel = limits.fuel;
	let source = match program.language {
		Language::Js => Cow::Borrowed(program.source.as_str()),
		Language::Ts => {
			let mut stripper = match Guest::new(&guests.ts, STRIPPER, limits) {
				Ok(guest) => guest,
				Err(e) => return Ok(early(resource_fault(e)?, 0)),
			};
			let result = strip(&mut stripper, &program.source);
			limits.fuel = stripper.remaining()?;
			match result {
				Ok(Ok(source)) => Cow::Owned(source),
				Ok(Err(fault)) => return Ok(early(fault, fuel - limits.fuel)),
				Err(e) => return Ok(early(resource_fault(e)?, fuel - limits.fuel)),
			}
		}
	};
	let mut guest = match Guest::new(&guests.js, INTERPRETER, limits) {
		Ok(guest) => guest,
		Err(e) => return Ok(early(resource_fault(e)?, fuel - limits.fuel)),
	};
	if let Err(e) = guest.locate_buffer() {
		return Ok(early(resource_fault(e)?, fuel - guest.remaining()?));
	}
	let mut js = Interpreter { guest, source, prelude: &program.prelude, open: Vec::new(), polled: 0 };
	let result =
		js.start(input.as_str().as_bytes(), program.bindings.as_str().as_bytes(), limits).and_then(|()| run(&mut js));
	let outcome = match result {
		Ok(outcome) => outcome,
		Err(Error::Trap) => Outcome::Failed(js.diagnostic()?),
		Err(e) => Outcome::Failed(resource_fault(e)?),
	};
	let steps = fuel - js.guest.remaining()?;
	let issued = js.guest.word(20)?;
	if issued < js.polled || issued > MAX_REQUESTS {
		return Err(Error::BadAbi);
	}
	// A trap can interrupt a job after it issued requests but before polling.
	js.open.extend(js.polled + 1..=issued);
	let size = js.guest.word(32)?;
	if size as u64 > limits.log_bytes {
		return Err(Error::BadAbi);
	}
	let log = std::str::from_utf8(js.guest.read(LOG, size as usize)?)
		.map_err(|_| Error::BadAbi)?
		.split_terminator('\n')
		.map(str::to_owned)
		.collect();
	Ok(Replay { outcome, steps, issued, open: js.open, log })
}

impl Interpreter<'_> {
	fn start(&mut self, input: &[u8], bindings: &[u8], limits: Limits) -> Result<(), Error> {
		self.guest.call::<_, ()>("_initialize", ())?;
		let len = self.guest.write(HEADER, input)?;
		self.guest.call::<_, ()>(
			"init",
			(len, HEAP, limits.output as u32, ARGUMENTS as u32, limits.log_lines, limits.log_bytes as u32),
		)?;
		for (part, data) in
			[(3, bindings), (0, REALM.as_bytes()), (1, self.prelude.as_bytes()), (2, self.source.as_bytes())]
		{
			if part == 1 && data.is_empty() {
				continue;
			}
			let len = self.guest.write(HEADER, data)?;
			if let Err(e) = self.guest.call::<_, ()>("evaluate", (part, len)) {
				if part == 1 {
					let cause = match e {
						Error::Trap => self.diagnostic()?,
						other => resource_fault(other)?,
					};
					let message = match cause {
						Fault::Steps => "prelude exhausted fuel",
						Fault::Depth => "prelude exceeded depth",
						Fault::Memory => "prelude exceeded memory",
						_ => "invalid prelude operation",
					};
					return Err(Error::Prelude { message: message.into(), line: 1, column: 1 });
				}
				return Err(e);
			}
		}
		Ok(())
	}

	fn diagnostic(&self) -> Result<Fault, Error> {
		Ok(match self.guest.word(0)? {
			1 => Fault::Memory,
			2 => Fault::Depth,
			3 => Fault::InvalidResult,
			4 => Fault::InvalidRequest,
			status @ (5 | 6 | 8) => {
				let line = self.guest.word(4)?.max(1);
				let raw = self.guest.word(8)?.max(1);
				let message = message(self.guest.read(HEADER, self.guest.word(12)?.min(500) as usize)?);
				// The stripper pads erased types to the original UTF-16 width.
				let text = if status == 6 { self.prelude } else { &self.source };
				let row = lines(text).nth(line as usize - 1).unwrap_or_default();
				let column = raw
					.saturating_add(row.chars().take(raw as usize - 1).filter(|c| c.len_utf16() == 2).count() as u32);
				match status {
					6 => return Err(Error::Prelude { message, line, column }),
					8 => Fault::Syntax { message, line, column },
					_ => {
						let n = self.guest.word(16)?;
						Fault::Uncaught { message, line, column, answer: (n != 0).then_some(n) }
					}
				}
			}
			7 => Fault::RequestLimit,
			_ => return Err(Error::Trap),
		})
	}

	pub(crate) fn answer(&mut self, n: u32, rejected: bool, bytes: &[u8]) -> Result<(), Error> {
		let len = self.guest.write(HEADER, bytes)?;
		self.guest.call("answer", (n, i32::from(rejected), len))
	}

	pub(crate) fn poll(&mut self) -> Result<Poll<'_>, Error> {
		let len: i32 = self.guest.call("poll", ())?;
		if len == -2 {
			return Ok(Poll::End(Outcome::Failed(Fault::Unsettled)));
		}
		if len == -1 {
			return Ok(Poll::Idle);
		}
		let name = self.guest.word(12)? as usize;
		let bytes = self.guest.read(HEADER, len as usize)?;
		if name != 0 {
			if self.polled == MAX_REQUESTS {
				return Err(Error::BadAbi);
			}
			self.polled += 1;
			self.open.push(self.polled);
			let (name, args) = bytes.split_at_checked(name).ok_or(Error::BadAbi)?;
			return Ok(match std::str::from_utf8(name) {
				Ok(name) => Poll::Ask(self.polled, name, args),
				Err(_) => Poll::End(Outcome::Failed(Fault::InvalidRequest)),
			});
		}
		let full_bytes = u64::from_le_bytes(self.guest.read(24, 8)?.try_into().unwrap());
		Ok(Poll::End(if full_bytes > bytes.len() as u64 {
			let prefix = match std::str::from_utf8(bytes) {
				Ok(text) => text,
				Err(e) if e.error_len().is_none() => std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap(),
				Err(_) => return Err(Error::BadAbi),
			};
			Outcome::Cut { prefix: prefix.into(), full_bytes }
		} else {
			match Data::parse(bytes) {
				Ok(json) => Outcome::Done(json),
				Err(_) => Outcome::Failed(Fault::InvalidResult),
			}
		}))
	}
}
