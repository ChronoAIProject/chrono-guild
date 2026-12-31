use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{
	CodeId, Data, Engine, Error, Limits,
	code::{self, ARGUMENTS, Interpreter, Poll},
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
	pub bindings: Data,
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
		let bindings = Data::new(&serde_json::json!({ "names": names }))?;
		if bindings.len() > BINDINGS_BYTES {
			return Err(Error::InputSize);
		}
		let prelude = include_str!("../guests/quickjs/tools.js").into();
		Ok(Self { language, source: source.into(), prelude, bindings })
	}
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Request {
	pub n: u32,
	pub name: String,
	pub args: Data,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub enum Entry {
	Ask(Request),
	Answer(u32, Result<Data, Data>),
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
	Done(Data),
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
	/// Compare replays of the same program and ordered input. The host checks
	/// the input separately. Compare fuel exactly only on the same engine.
	pub fn agrees_with(&self, current: &CodeId, recorded: &Self, original: &CodeId) -> bool {
		current.engine.abi == original.engine.abi
			&& current.engine.profile == original.engine.profile
			&& current.language == original.language
			&& current.source_sha256 == original.source_sha256
			&& current.prelude_sha256 == original.prelude_sha256
			&& current.bindings_sha256 == original.bindings_sha256
			&& self.steps <= current.limits.fuel
			&& recorded.steps <= original.limits.fuel
			&& self.outcome == recorded.outcome
			&& self.issued == recorded.issued
			&& self.open == recorded.open
			&& self.log == recorded.log
			&& (current.engine != original.engine || self.steps == recorded.steps)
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
fn check_history(history: &[Entry], limits: Limits) -> Result<(), Error> {
	if history.len() > MAX_ENTRIES {
		return Err(Error::InputSize);
	}
	let mut requests = HISTORY_BYTES;
	let mut answers = HISTORY_BYTES;
	for entry in history {
		match entry {
			Entry::Ask(r) => {
				if r.name.len() > ARGUMENTS || r.args.len() > ARGUMENTS {
					return Err(Error::InputSize);
				}
				requests = requests.checked_sub(r.name.len() + r.args.len()).ok_or(Error::InputSize)?;
			}
			Entry::Answer(_, Ok(v) | Err(v)) => {
				if v.len() > limits.answer as usize {
					return Err(Error::AnswerSize);
				}
				answers = answers.checked_sub(v.len()).ok_or(Error::TotalAnswerSize)?;
			}
		}
	}
	Ok(())
}

impl Engine {
	/// Replay from the beginning, giving each answer to an idle interpreter.
	/// The host chooses and records one answer, replays until idle, then records
	/// all new requests in order before appending the next answer.
	/// Save the history length before appending requests. Check authority for
	/// each name. Dispatch a recorded request only if the host journal proves
	/// it was never sent.
	///
	/// Program failures are outcomes. Charge the full replay fuel limit on
	/// any error, including a history mismatch, invalid host data, failure
	/// while loading the prelude, or a broken module.
	///
	/// This program asks for three values in sequence. The host rejects the
	/// second request and the program counts that value as zero.
	///
	/// ```
	/// use program_engine::{Engine, Entry, Data, Language, Limits, Outcome, Program};
	///
	/// let engine = Engine::new()?;
	/// let source = "let sum = 0; for (const n of [1, 2, 3]) sum += await tools.read(n).catch(() => 0); return sum";
	/// let program = Program::with_tools(Language::Js, source, &["read"])?;
	/// let input = Data::parse(b"null")?;
	/// let mut history = Vec::new();
	/// loop {
	///     match engine.replay(&program, &input, &history, Limits::CODE)?.outcome {
	///         Outcome::Waiting(asks) => {
	///             let [ask] = asks.as_slice() else { panic!("expected one request") };
	///             assert_eq!(ask.name, "read");
	///             history.push(Entry::Ask(ask.clone()));
	///             let answer = if ask.n == 2 { Err(Data::parse(br#""missing""#)?) } else { Ok(ask.args.clone()) };
	///             history.push(Entry::Answer(ask.n, answer));
	///         }
	///         Outcome::Failed(_) | Outcome::Cut { .. } => panic!("expected a small result"),
	///         Outcome::Done(value) => {
	///             assert_eq!(history.len(), 6);
	///             assert_eq!(value, Data::parse(b"4")?);
	///             break;
	///         }
	///     }
	/// }
	/// # Ok::<(), program_engine::Error>(())
	/// ```
	pub fn replay(&self, program: &Program, input: &Data, history: &[Entry], limits: Limits) -> Result<Replay, Error> {
		let limits = limits.code();
		if program.source.len() as u64 > limits.program || program.prelude.len() > PRELUDE_BYTES {
			return Err(Error::ProgramSize);
		}
		if limits.depth == 0 {
			return Err(Error::Depth);
		}
		if input.len() > limits.input as usize || program.bindings.len() > BINDINGS_BYTES {
			return Err(Error::InputSize);
		}
		check_history(history, limits)?;
		let mut consumed = 0;
		let replay =
			code::execute(&self.guests, program, input, limits, |guest| match_history(guest, history, &mut consumed))?;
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

fn match_history(guest: &mut Interpreter, history: &[Entry], consumed: &mut usize) -> Result<Outcome, Error> {
	let mut request_bytes = HISTORY_BYTES;
	let mut turn = Vec::new();
	loop {
		match guest.poll()? {
			Poll::Ask(n, name, args) => {
				let Some(left) = request_bytes.checked_sub(name.len() + args.len()) else {
					return Ok(Outcome::Failed(Fault::InvalidRequest));
				};
				request_bytes = left;
				let Ok(args) = Data::parse(args) else {
					return Ok(Outcome::Failed(Fault::InvalidRequest));
				};
				turn.push(Request { n, name: name.into(), args });
			}
			Poll::End(outcome) => return Ok(outcome),
			Poll::Idle => {
				// Only a complete turn can have handed requests to the host.
				let recorded = turn.len().min(history.len() - *consumed);
				for ask in turn.drain(..recorded) {
					match &history[*consumed] {
						Entry::Ask(r) if r.n == ask.n && r.name == ask.name && r.args.matches_args(&ask.args) => {
							*consumed += 1;
						}
						_ => return Err(mismatch(history, *consumed, Some(Entry::Ask(ask)))),
					}
				}
				match history.get(*consumed) {
					Some(Entry::Answer(n, result)) if let Some(index) = guest.open.iter().position(|i| i == n) => {
						*consumed += 1;
						guest.open.remove(index);
						let data = match result {
							Ok(v) | Err(v) => v,
						};
						guest.answer(*n, result.is_err(), data.as_str().as_bytes())?;
					}
					Some(_) => return Err(mismatch(history, *consumed, None)),
					None if guest.open.is_empty() => return Ok(Outcome::Failed(Fault::Unsettled)),
					None => return Ok(Outcome::Waiting(turn)),
				}
			}
		}
	}
}
