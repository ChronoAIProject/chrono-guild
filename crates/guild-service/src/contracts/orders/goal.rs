//! Text for the worker. Only the display copy is shortened. The original
//! values stay in the sealed work item and the briefing.
use guild_contract::contracts::{Outline, StepOutline};
use guild_contract_kit::kit::Order;
use serde_json::Value;

use super::step_of;

const MAX: usize = 16_000;

// A turn can have at most twenty orders. Count only this step in this turn.
const POSITION: [&str; 20] = [
	"first",
	"second",
	"third",
	"fourth",
	"fifth",
	"sixth",
	"seventh",
	"eighth",
	"ninth",
	"tenth",
	"eleventh",
	"twelfth",
	"thirteenth",
	"fourteenth",
	"fifteenth",
	"sixteenth",
	"seventeenth",
	"eighteenth",
	"nineteenth",
	"twentieth",
];

const BREAKS: [char; 7] = ['\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}'];

pub(super) fn multiline(text: &str) -> bool {
	text.contains(BREAKS)
}

/// Text that somebody wrote, to go after a colon. With more than one line it
/// becomes a quotation, so that no line of it reads like one from Guild.
pub(super) fn quote(text: &str) -> String {
	if !multiline(text) {
		return format!(" {text}");
	}
	let mut quoted = String::with_capacity(text.len() + 64);
	for line in text.replace("\r\n", "\n").split(BREAKS) {
		quoted.push_str("\n> ");
		quoted.push_str(line);
	}
	quoted
}

pub(super) fn compose(
	outline: &Outline,
	step: &StepOutline,
	turn: &[Order],
	index: usize,
	needs: &Value,
	details: &str,
) -> String {
	let mut goal = super::super::runs::instructions(&step.name, step.role.as_deref(), outline);
	let same = |order: &&Order| step_of(outline, order).is_ok_and(|s| s.number == step.number);
	let count = turn.iter().filter(same).count();
	if count > 1 {
		let position = POSITION[turn[..index].iter().filter(same).count()];
		goal.push_str(&format!("\n\nThis turn has {count} orders of this step. Yours is the {position}."));
	}

	let mut values = vec![];
	for need in &outline.needs {
		let value = match &needs[&need.name] {
			Value::Null => continue,
			Value::Bool(true) => " yes".to_owned(),
			Value::Bool(false) => " no".to_owned(),
			Value::String(text) => quote(text),
			v => format!(" {v}"),
		};
		values.push((&need.name, value));
	}
	if !values.is_empty() {
		goal.push_str("\n\nWhat this run is for:");
		// Reserve the subject and the dependency lines before shortening
		// inputs, so a long description cannot hide what needs a decision.
		let mut length = goal.chars().count() + details.chars().count();
		let mut longest = vec![];
		for (i, (name, value)) in values.iter().enumerate() {
			let size = value.chars().count();
			length += 2 + name.chars().count() + size;
			longest.push((size, i));
		}
		longest.sort_unstable();
		for (size, i) in longest.into_iter().rev() {
			if length <= MAX {
				break;
			}
			let (name, value) = &mut values[i];
			let more = format!("… (see input.needs.{name})");
			let room = size.saturating_sub(more.chars().count());
			let cut = room.min(length - MAX);
			if cut > 0 {
				*value = value.chars().take(room - cut).collect();
				value.push_str(&more);
				length -= cut;
			}
		}
		for (name, value) in values {
			goal.push_str(&format!("\n{name}:{value}"));
		}
	}
	goal.push_str(details);
	// Even the names, dependency lines or result links alone can exceed
	// the display limit. Keep the order usable in that case too.
	if goal.chars().nth(MAX).is_some() {
		let more = "… (see input.needs and the briefing)";
		goal = goal.chars().take(MAX - more.chars().count()).collect();
		goal.push_str(more);
	}
	goal
}
