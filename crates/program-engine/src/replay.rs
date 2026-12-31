use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{
	Engine, EngineId, Error, Json, Limits,
	code::{self, ARGUMENTS, Interpreter, Poll},
	json::{encode, parse_json},
};

const HISTORY_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 1024;
const PRELUDE_BYTES: usize = 64 * 1024;
const BINDINGS_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Language {
	Js,
	Ts,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Program {
	pub language: Language,
	/// The body of a strict async function. Falling through returns null.
	pub source: String,
	/// Frozen host data visible only during prelude initialization.
	#[serde(deserialize_with = "crate::json::data")]
	pub bindings: Json,
	/// Fixed host JavaScript.
	pub prelude: String,
}

impl Program {
	/// Bind the exact names selected by the host as tools[name](args).
	/// The host still authorizes each request.
	pub fn with_tools(language: Language, source: &str, names: &[&str]) -> Result<Self, Error> {
		if source.len() as u64 > Limits::CODE.program {
			return Err(Error::ProgramSize);
		}
		let mut left = BINDINGS_BYTES;
		for name in names {
			left = left.checked_sub(name.len() + 2).ok_or(Error::InputSize)?;
		}
		let bindings = serde_json::json!({ "names": names });
		encode(&bindings, BINDINGS_BYTES, Error::InputSize, false)?;
		let prelude = include_str!("../guests/quickjs/tools.js").into();
		Ok(Self { language, source: source.into(), prelude, bindings })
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
pub enum Fault {
	Syntax { message: String, line: u32, column: u32 },
	Uncaught { message: String, line: u32, column: u32, answer: Option<u32> },
	Unsettled,
	RequestLimit,
	InvalidResult,
	InvalidRequest,
	Steps,
	Memory,
	Depth,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
	/// A successful result. The prefix can end inside a JSON token.
	Cut {
		prefix: String,
		full_bytes: u64,
	},
	Failed(Fault),
	Done(#[serde(deserialize_with = "crate::json::data")] Json),
	/// Only newly issued requests. An empty list means the host has
	/// already recorded all the requests that are still outstanding.
	Waiting(Vec<Request>),
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Replay {
	pub outcome: Outcome,
	/// Fuel spent on this replay, including stripping, jobs and encoding.
	pub steps: u64,
	pub issued: u32,
	/// All unanswered positions in request order, including recorded asks.
	pub open: Vec<u32>,
	/// One string per call, without the newline charged to the byte limit.
	pub log: Vec<String>,
}

impl Replay {
	/// Code histories compare fuel only when the complete engine identities match.
	pub fn agrees_with(&self, current: &EngineId, recorded: &Self, original: &EngineId) -> bool {
		self.outcome == recorded.outcome
			&& self.issued == recorded.issued
			&& self.open == recorded.open
			&& self.log == recorded.log
			&& (current != original || self.steps == recorded.steps)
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
redact!(Program, Request, Entry, Outcome, Fault, Replay);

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
	/// The host chooses and records one answer, replays until idle, then records
	/// all new requests in order before appending the next answer.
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
	/// let program = Program::with_tools(Language::Js, source, &["read"])?;
	/// let mut history = Vec::new();
	/// loop {
	///     match engine.replay(&program, &Json::Null, &history, Limits::CODE)?.outcome {
	///         Outcome::Waiting(asks) => {
	///             let [ask] = asks.as_slice() else { panic!("expected one request") };
	///             assert_eq!(ask.name, "read");
	///             history.push(Entry::Ask(ask.clone()));
	///             let answer = if ask.n == 2 { Err(Json::from("missing")) } else { Ok(ask.args.clone()) };
	///             history.push(Entry::Answer(ask.n, answer));
	///         }
	///         Outcome::Failed(_) | Outcome::Cut { .. } => panic!("expected a small result"),
	///         Outcome::Done(value) => {
	///             assert_eq!(history.len(), 6);
	///             assert_eq!(value, Json::from(4));
	///             break;
	///         }
	///     }
	/// }
	/// # Ok::<(), program_engine::Error>(())
	/// ```
	pub fn replay(&self, program: &Program, input: &Json, history: &[Entry], limits: Limits) -> Result<Replay, Error> {
		let limits = limits.code();
		if program.source.len() as u64 > limits.program || program.prelude.len() > PRELUDE_BYTES {
			return Err(Error::ProgramSize);
		}
		if limits.depth == 0 {
			return Err(Error::Depth);
		}
		let input = encode(input, limits.input as usize, Error::InputSize, false)?;
		let bindings = encode(&program.bindings, BINDINGS_BYTES, Error::InputSize, false)?;
		let data = prepare(history, limits)?;
		let mut consumed = 0;
		let replay = code::execute(&self.guests, program, &input, &bindings, limits, |guest| {
			match_history(guest, history, &data, &mut consumed)
		})?;
		// A fault can end execution before poll reaches a recorded suffix.
		if consumed != history.len() {
			return Err(mismatch(history, consumed, None));
		}
		Ok(replay)
	}
}

fn mismatch(history: &[Entry], pos: usize, actual: Option<Entry>) -> Error {
	Error::Mismatch { entry: pos + 1, recorded: history.get(pos).cloned().map(Box::new), actual: actual.map(Box::new) }
}

fn match_history(
	guest: &mut Interpreter,
	history: &[Entry],
	data: &[Vec<u8>],
	consumed: &mut usize,
) -> Result<Outcome, Error> {
	let mut request_bytes = HISTORY_BYTES;
	let mut new = Vec::new();
	loop {
		let pos = *consumed;
		let recorded = history.get(pos);
		match guest.poll()? {
			Poll::Ask(n, name, args) => {
				let Some(left) = request_bytes.checked_sub(name.len() + args.len()) else {
					return Ok(Outcome::Failed(Fault::InvalidRequest));
				};
				request_bytes = left;
				let Ok(args) = parse_json(args) else {
					return Ok(Outcome::Failed(Fault::InvalidRequest));
				};
				let ask = Request { n, name: name.into(), args };
				match recorded {
					None => {
						new.push(ask);
						continue;
					}
					Some(Entry::Ask(r))
						if r.n == ask.n
							&& r.name == ask.name
							&& data[pos] == encode(&ask.args, ARGUMENTS, Error::OutputSize, true)? =>
					{
						*consumed += 1
					}
					_ => return Err(mismatch(history, pos, Some(Entry::Ask(ask)))),
				}
			}
			Poll::Idle => {
				if let Some(Entry::Answer(n, result)) = recorded
					&& let Some(index) = guest.open.iter().position(|i| i == n)
				{
					*consumed += 1;
					guest.open.remove(index);
					guest.answer(*n, result.is_err(), &data[pos])?;
				} else if recorded.is_some() {
					return Err(mismatch(history, pos, None));
				} else if !guest.open.is_empty() {
					return Ok(Outcome::Waiting(new));
				} else {
					return Ok(Outcome::Failed(Fault::Unsettled));
				}
			}
			Poll::End(outcome) => return Ok(outcome),
		}
	}
}
