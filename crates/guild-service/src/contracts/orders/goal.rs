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

fn multiline(text: &str) -> bool {
	text.contains(BREAKS)
}

pub(super) fn branch_label(branch: &str) -> (&'static str, String) {
	if multiline(branch) { (":", quote(branch)) } else { (" ", serde_json::json!(branch).to_string()) }
}

/// Text that somebody wrote, to go after a colon. With more than one line it
/// becomes a quotation, so that no line of it reads like one from Guild.
pub(in crate::contracts) fn quote(text: &str) -> String {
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
		if !needs[&need.name].is_null() {
			values.push((&need.name, value(&needs[&need.name])));
		}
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

pub(super) fn shorten(text: &str, limit: usize, key: &str) -> String {
	if text.chars().nth(limit).is_none() {
		return text.to_owned();
	}
	let more = format!("… (see {key})");
	let mut result: String = text.chars().take(limit.saturating_sub(more.chars().count())).collect();
	result.push_str(&more);
	result
}

fn value(v: &Value) -> String {
	match v {
		Value::Bool(true) => " yes".to_owned(),
		Value::Bool(false) => " no".to_owned(),
		Value::String(s) => quote(s),
		_ => quote(&v.to_string()),
	}
}

// Keep the label and the beginning of each field, even if it is the
// longest one. The key always points to the item holding the full text.
struct Field {
	label: String,
	text: String,
	source: String,
}

impl Field {
	fn new(label: String, text: String, source: impl Into<String>) -> Self {
		Self { label, text, source: source.into() }
	}

	fn size(&self) -> usize {
		self.label.chars().count() + self.text.chars().count()
	}
}

fn trim(fields: &mut [Field], excess: &mut usize, longest: bool) {
	let mut sizes: Vec<_> = fields.iter_mut().map(|f| (f.text.chars().count(), f)).collect();
	if longest {
		sizes.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
	}
	for (size, field) in sizes {
		if *excess == 0 {
			break;
		}
		let limit = size.saturating_sub(*excess).max(64).max(field.source.chars().count() + 32);
		if size > limit {
			field.text = shorten(&field.text, limit, &field.source);
			*excess -= size - limit;
		}
	}
}

pub(super) fn question(
	outline: &Outline,
	step: &StepOutline,
	item: &crate::docs::StoredItem,
	details: &str,
	notes: super::evidence::Notes,
	rounds: guild_contract_kit::kit::Rounds,
	(root, needs): (&str, &Value),
) -> Result<String, super::Fault> {
	let mut text = super::super::runs::instructions(&step.name, step.role.as_deref(), outline);
	let key = &item.key;
	let link = item.step.as_ref().ok_or_else(super::invalid)?;
	let by = notes.author.as_ref().map_or_else(String::new, |by| format!(", by {by}"));
	text.push_str(&format!("\n\nWhat it is about:\nOrder {}, {} ({key}){by}.", link.number, link.name));
	let mut result = vec![];
	if let Some(failure) = &item.failure {
		result.push(Field::new(format!("\n{} failed:", link.name), quote(&failure.message), key));
	} else if let Some(answer) = &item.result {
		result.push(Field::new("\nSummary:".into(), quote(&answer.summary), key));
		if let Some(values) = answer.output.as_ref().and_then(|o| o["values"].as_object()) {
			let (commit, _) = super::revision(answer, &item.expected_values);
			let mut branch = None;
			for (name, v) in values {
				if commit.is_some()
					&& name == "branch"
					&& let Some(value) = v.as_str()
				{
					let (separator, label) = branch_label(value);
					branch = Some(Field::new(format!("\n\nBranch{separator}"), label, key));
					continue;
				}
				if commit.is_some() && name == "commit" && v.as_str() == commit {
					continue;
				}
				let label = if name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
					format!("\n{name}:")
				} else {
					format!("\nValue {name:?}:")
				};
				result.push(Field::new(label, value(v), key));
			}
			result.extend(branch);
		}
	} else {
		text.push_str(&format!("\n{} was {}.", link.name, crate::docs::word(item.status)));
	}
	let mut found = String::from("\n\nWhat was found about it:");
	if step.release.is_none() && rounds.limit > 0 && rounds.used == rounds.limit {
		found.push_str(&format!("\nAll {} repairs have been used.", rounds.limit));
	}
	if notes.findings.is_empty() {
		found.push_str("\nNo checks or reviews have been reported for this result.");
	}
	let mut findings: Vec<_> =
		notes.findings.into_iter().map(|f| Field::new(format!("\n{}\nFindings:", f.line), f.text, f.key)).collect();
	let mut earlier = String::new();
	for keys in &notes.earlier {
		earlier.push_str(&format!("\nEarlier round: see {keys}."));
	}
	let mut inputs = vec![];
	for need in &outline.needs {
		let v = &needs[&need.name];
		if !v.is_null() {
			inputs.push(Field::new(
				format!("\n{}:", need.name),
				value(v),
				format!("{root}, input.needs.{}", need.name),
			));
		}
	}
	let purpose = if inputs.is_empty() { "" } else { "\n\nWhat this run is for:" };
	let fixed = [&text, details, &found, &earlier, purpose].iter().map(|s| s.chars().count()).sum::<usize>();
	let size = inputs.iter().chain(&result).chain(&findings).map(Field::size).sum::<usize>();
	let mut excess = (size + fixed).saturating_sub(MAX);
	trim(&mut inputs, &mut excess, true);
	trim(&mut findings, &mut excess, false);
	result.reverse();
	trim(&mut result, &mut excess, false);
	result.reverse();

	let join = |fields: Vec<Field>| fields.into_iter().map(|f| f.label + &f.text).collect::<String>();
	let mut parts = [join(result) + details, found + &join(findings) + &earlier, purpose.to_owned() + &join(inputs)];
	// Even just labels and verdicts can exceed the limit in a large outline.
	// Leave room for each section, including the last one.
	for (part, source) in parts.iter_mut().zip([key.as_str(), key, root]).rev() {
		let size = part.chars().count();
		let cut = excess.min(size.saturating_sub(512));
		if cut > 0 {
			*part = shorten(part, size - cut, source);
			excess -= cut;
		}
	}
	Ok(text + &parts.concat())
}
