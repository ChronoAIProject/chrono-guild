use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{
	Engine, EngineId, Error, Json, Limits, Run,
	code::{ARGUMENTS, Interpreter, Poll},
	json::{encode, parse_json},
};

const MAX_REQUESTS: usize = 50;
const HISTORY_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 1024;
const PRELUDE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Language {
	Js,
	Ts,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Program {
	pub language: Language,
	/// A strict script. Its completion value can be a promise.
	pub source: String,
	/// Fixed host JavaScript. Supply selected tool names as data in input.
	pub prelude: String,
}

impl Program {
	/// A fixed prelude for hosts exposing tools[name](args). Only names
	/// appearing literally in the source enter the frozen input. This is
	/// a size optimization. The host still authorizes each request.
	pub fn with_tools(language: Language, source: &str, names: &[&str]) -> Result<(Self, Json), Error> {
		if source.len() as u64 > Limits::CODE.program {
			return Err(Error::ProgramSize);
		}
		let mut left = Limits::CODE.input as usize;
		let mut selected = Vec::new();
		for &name in names {
			if !name.is_empty() && source.contains(name) {
				left = left.checked_sub(name.len() + 2).ok_or(Error::InputSize)?;
				selected.push(name);
			}
		}
		let input = serde_json::json!({ "names": selected });
		encode(&input, Limits::CODE.input as usize, Error::InputSize, false)?;
		let prelude = include_str!("../guests/quickjs/tools.js").into();
		Ok((Self { language, source: source.into(), prelude }, input))
	}
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Request {
	pub n: u32,
	pub name: String,
	#[serde(deserialize_with = "crate::json::data")]
	pub args: Json,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum Entry {
	Ask(Request),
	Answer(u32, #[serde(deserialize_with = "crate::json::answer")] Result<Json, Json>),
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
	Done(#[serde(deserialize_with = "crate::json::data")] Json),
	/// Only newly issued requests. An empty list means the host has
	/// already recorded all the requests that are still outstanding.
	Waiting(Vec<Request>),
}

impl Run<Outcome> {
	/// Code histories compare fuel only when the complete engine identities match.
	pub fn agrees_with(&self, current: &EngineId, recorded: &Self, original: &EngineId) -> bool {
		self.value == recorded.value && (current != original || self.steps == recorded.steps)
	}
}

macro_rules! redact {
	($($name:ident),*) => {$(
		impl fmt::Debug for $name {
			fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
				f.debug_struct(stringify!($name)).finish_non_exhaustive()
			}
		}
	)*};
}
redact!(Program, Request, Entry, Outcome);

/// Validate even an unused suffix before copying any entry into a diagnostic.
/// Budget request names and arguments separately from compact answer data
/// so a full 4 MiB of answers still fits with its corresponding asks.
fn prepare(history: &[Entry], limits: Limits) -> Result<Vec<Vec<u8>>, Error> {
	if history.len() > MAX_ENTRIES {
		return Err(Error::InputSize);
	}
	let mut requests = HISTORY_BYTES;
	let mut answers = HISTORY_BYTES;
	let mut data = Vec::with_capacity(history.len());
	for entry in history {
		let bytes = match entry {
			Entry::Ask(r) => {
				if r.name.len() > ARGUMENTS {
					return Err(Error::InputSize);
				}
				requests = requests.checked_sub(r.name.len()).ok_or(Error::InputSize)?;
				let bytes = encode(&r.args, ARGUMENTS.min(requests), Error::InputSize, true)?;
				requests -= bytes.len();
				bytes
			}
			Entry::Answer(_, Ok(v) | Err(v)) => {
				let bytes = encode(v, (limits.answer as usize).min(answers), Error::AnswerSize, false)?;
				answers -= bytes.len();
				bytes
			}
		};
		data.push(bytes);
	}
	Ok(data)
}

impl Engine {
	/// Replay from the beginning, giving each answer to an idle interpreter.
	/// The host appends the new asks, then one answer, and calls replay again.
	/// It must check authority for each name and never dispatch recorded asks.
	///
	/// This program asks for three values in sequence. The host rejects the
	/// second request and the program counts that value as zero.
	///
	/// ```
	/// use program_engine::{Engine, Entry, Json, Language, Limits, Outcome, Program};
	///
	/// let engine = Engine::new()?;
	/// let source = "let sum = 0; for (const n of [1, 2, 3]) sum += await tools.read(n).catch(() => 0); return sum";
	/// let (program, input) = Program::with_tools(Language::Js, source, &["read"])?;
	/// let mut history = Vec::new();
	/// loop {
	///     match engine.replay(&program, &input, &history, Limits::CODE)?.value {
	///         Outcome::Waiting(asks) => {
	///             let [ask] = asks.as_slice() else { panic!("expected one request") };
	///             assert_eq!(ask.name, "read");
	///             history.push(Entry::Ask(ask.clone()));
	///             let answer = if ask.n == 2 { Err(Json::from("missing")) } else { Ok(ask.args.clone()) };
	///             history.push(Entry::Answer(ask.n, answer));
	///         }
	///         Outcome::Done(value) => {
	///             assert_eq!(history.len(), 6);
	///             assert_eq!(value, Json::from(4));
	///             break;
	///         }
	///     }
	/// }
	/// # Ok::<(), program_engine::Error>(())
	/// ```
	pub fn replay(
		&self,
		program: &Program,
		input: &Json,
		history: &[Entry],
		limits: Limits,
	) -> Result<Run<Outcome>, Error> {
		let limits = limits.code();
		if program.source.len() as u64 > limits.program || program.prelude.len() > PRELUDE_BYTES {
			return Err(Error::ProgramSize);
		}
		if limits.depth == 0 {
			return Err(Error::Depth);
		}
		let input = encode(input, limits.input as usize, Error::InputSize, false)?;
		let data = prepare(history, limits)?;
		let mut guest = Interpreter::start(&self.guests, program, &input, limits)?;
		let mut pending = [false; MAX_REQUESTS + 1];
		let mut issued = 0;
		let mut request_bytes = HISTORY_BYTES;
		let mut pos = 0;
		let mut new = Vec::new();

		let value = loop {
			let recorded = history.get(pos);
			let mismatch = |actual| Error::Mismatch { entry: pos + 1, recorded: recorded.cloned(), actual };
			match guest.poll()? {
				Poll::Ask(name, args) => {
					issued += 1;
					if issued > MAX_REQUESTS {
						return Err(Error::RequestLimit);
					}
					// Never return a batch the host cannot record and replay.
					request_bytes = request_bytes.checked_sub(name.len() + args.len()).ok_or(Error::InputSize)?;
					pending[issued] = true;
					let ask = Request { n: issued as u32, name: name.into(), args: parse_json(args)? };
					match recorded {
						None => {
							new.push(ask);
							continue;
						}
						Some(Entry::Ask(r))
							if r.n == ask.n
								&& r.name == ask.name
								&& data[pos] == encode(&ask.args, ARGUMENTS, Error::OutputSize, true)? => {}
						_ => return Err(mismatch(Some(Entry::Ask(ask)))),
					}
				}
				Poll::Idle => {
					if let Some(Entry::Answer(n, result)) = recorded
						&& let Some(outstanding) = pending.get_mut(*n as usize)
						&& *outstanding
					{
						*outstanding = false;
						guest.answer(*n, result.is_err(), &data[pos])?;
					} else if recorded.is_some() {
						return Err(mismatch(None));
					} else if pending.contains(&true) {
						break Outcome::Waiting(new);
					} else {
						return Err(Error::Stalled);
					}
				}
				Poll::Done(bytes) => {
					if recorded.is_some() {
						return Err(mismatch(None));
					}
					if pending.contains(&true) {
						return Err(Error::Stalled);
					}
					if bytes.len() as u64 > limits.output {
						return Err(Error::OutputSize);
					}
					break Outcome::Done(parse_json(bytes)?);
				}
			}
			pos += 1;
		};
		Ok(Run { value, steps: limits.fuel - guest.remaining()? })
	}
}
