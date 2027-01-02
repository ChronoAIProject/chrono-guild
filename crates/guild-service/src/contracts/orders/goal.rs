//! Text for the worker. Only the display copy is shortened. The original
//! values stay in the sealed work item and the briefing.
use guild_contract::{
	contracts::{NodeSubject, Outline, StepOutline},
	lifecycle::Status,
};
use guild_contract_kit::kit::Order;
use serde_json::Value;

use super::step_of;

const MAX: usize = 16_000;

/// How a stored goal ends if even its shortened parts did not fit.
const CUT: &str = "… (see input.needs and the briefing)";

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
pub(crate) fn quote(text: &str) -> String {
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
	priority: &str,
	details: &str,
) -> String {
	let mut goal = super::super::runs::instructions(&step.name, step.role.as_deref(), outline);
	let same = |order: &&Order| step_of(outline, order).is_ok_and(|s| s.number == step.number);
	let count = turn.iter().filter(same).count();
	if count > 1 {
		let position = POSITION[turn[..index].iter().filter(same).count()];
		goal.push_str(&format!("\n\nThis turn has {count} orders of this step. Yours is the {position}."));
	}

	goal.push_str(priority);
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
		goal = goal.chars().take(MAX - CUT.chars().count()).collect();
		goal.push_str(CUT);
	}
	goal
}

/// Where a worker finds the full text. People know an item by its key. A
/// worker's tools can ask for the id.
pub(super) fn source(item: &crate::docs::StoredItem) -> String {
	format!("{}, {}", item.key, item.id)
}

pub(super) fn shorten(text: &str, limit: usize, source: &str) -> String {
	if text.chars().nth(limit).is_none() {
		return text.to_owned();
	}
	let more = format!("… (see {source})");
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

pub(super) struct Field {
	label: String,
	text: String,
	source: String,
	negative: bool,
}

impl Field {
	fn new(label: String, text: String, source: impl Into<String>) -> Self {
		Self { label, text, source: source.into(), negative: false }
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

pub(super) fn finding_field(f: super::evidence::Finding, source: String) -> Field {
	let mut label = format!("\n{}", f.line);
	if !f.text.is_empty() {
		label.push_str(if f.reported { "\nReport:" } else { "\nFindings:" });
	}
	Field { label, text: f.text, source, negative: f.problem.is_some() }
}

pub(super) fn negative_first(findings: &mut [Field]) {
	findings.sort_by_key(|field| !field.negative);
}

pub(super) fn result_fields(item: &crate::docs::StoredItem, heading: &str, fields: &mut Vec<Field>) {
	let Some(result) = super::completed(item) else { return };
	let source = source(item);
	fields.push(Field::new(format!("\n\n{heading} ({}):", item.key), quote(&result.summary), &source));
	if let Some(values) = result.output.as_ref().and_then(|o| o.get("values")) {
		for expected in &item.expected_values {
			let name = &expected.name;
			if let Some(v) = values.get(name) {
				fields.push(Field::new(format!("\n{name}:"), value(v), &source));
			}
		}
	}
}

/// The key in a line with which Guild names a result: `- Review (TS-9), by "…": approved.` or `Accepted plan (TS-1):`.
/// The names of people and agents come after it and can hold any text.
fn heading_key(line: &str) -> Option<&str> {
	let before = match line.strip_prefix("- ") {
		Some(finding) => {
			let end = finding.find("), by \"").or_else(|| finding.find("), no worker reported:"))?;
			&finding[..end]
		}
		None => line.strip_prefix("Accepted plan (")?.split_once("):")?.0,
	};
	Some(before.rsplit_once('(').map_or(before, |(_, key)| key))
}

/// `own` names the order itself. `in_goal` holds the key and the source of
/// each result that the stored goal already names.
pub(super) fn supplement(goal: &mut String, own: &str, mut fields: Vec<Field>, in_goal: Vec<(String, String)>) {
	let size = fields.iter().map(Field::size).sum::<usize>();
	let mut excess = (size + goal.chars().count()).saturating_sub(MAX);
	trim(&mut fields, &mut excess, true);
	// Only the last resort of `compose` leaves a goal of exactly this length with this end.
	let mut cut = goal.ends_with(CUT) && goal.chars().count() == MAX;
	if excess > 0 {
		let limit = goal.chars().count().saturating_sub(excess).max(1024);
		cut |= goal.chars().nth(limit).is_some();
		*goal = shorten(goal, limit, own);
	}
	// Shortening the stored goal can also remove links to checks and reviews.
	let mut sources = std::collections::BTreeSet::new();
	let mut omitted = 0;
	let mut length = goal.chars().count() + fields.iter().map(Field::size).sum::<usize>();
	let note = 'fit: loop {
		// A text of a worker never starts a line like this. It is quoted or follows a label.
		let named: Vec<_> = goal.lines().filter_map(heading_key).collect();
		for (key, source) in &in_goal {
			// The cut can also take the end of the last result that is still named, and with it where to read it.
			let clipped = cut && named.last() == Some(&key.as_str()) && !goal.contains(source);
			if (clipped || !named.contains(&key.as_str())) && sources.insert(source.clone()) {
				length += source.len() + 2;
				omitted += 1;
			}
		}
		loop {
			let noun = if omitted == 1 { "field" } else { "fields" };
			let note = if omitted == 0 { String::new() } else { format!("\n{omitted} {noun} omitted. See ") };
			if length + note.len() <= MAX {
				break 'fit note;
			}
			let Some(field) = fields.pop() else {
				// At most 200 orders can contribute keys, even if no field fits.
				let excess = length + note.len() - MAX;
				*goal = shorten(goal, goal.chars().count() - excess, own);
				length -= excess;
				cut = true;
				break;
			};
			length -= field.size();
			let size = field.source.len();
			if sources.insert(field.source) {
				length += size + 2;
			}
			omitted += 1;
		}
	};
	for field in fields {
		goal.push_str(&field.label);
		goal.push_str(&field.text);
	}
	if !sources.is_empty() {
		goal.push_str(&note);
		goal.push_str(&sources.into_iter().collect::<Vec<_>>().join("; "));
		goal.push('.');
	}
}

pub(super) fn question(
	outline: &Outline,
	step: &StepOutline,
	item: &crate::docs::StoredItem,
	subject: &NodeSubject,
	notes: super::evidence::Notes,
	rounds: guild_contract_kit::kit::Rounds,
	(root, input): (&str, &Value),
) -> Result<String, super::Fault> {
	let key = &item.key;
	let link = item.step.as_ref().ok_or_else(super::invalid)?;
	let mut title = format!("{}\n\nWhy you are asked:", step.name);
	if item.status == Status::Failed {
		title.push_str(&format!("\n- {} ({key}) failed.", link.name));
	} else if item.status != Status::Completed {
		title.push_str(&format!("\n- {} ({key}) was {}.", link.name, crate::docs::word(item.status)));
	}
	for reason in notes.findings.iter().filter_map(|f| f.problem.as_deref()) {
		title.push('\n');
		title.push_str(reason);
	}
	if item.status == Status::Completed && notes.findings.iter().all(super::evidence::Finding::green) {
		title.push('\n');
		title.push_str(notes.when_clear.unwrap_or("The workflow is waiting for your answer."));
	}
	let mut text = super::super::runs::instructions(&title, step.role.as_deref(), outline);
	if let Some(choice) = super::last_plan(outline, step, rounds) {
		text.push_str(&format!("\n\nNo new plan is left. Choosing {choice:?} would end the run."));
	}
	let by = notes.author.as_ref().map_or_else(String::new, |by| format!(", by {by}"));
	text.push_str(&format!("\n\nWhat it is about:\nOrder {}, {} ({key}){by}", link.number, link.name));
	let needs = &input["needs"];
	let mut result = vec![];
	let mut more = String::new();
	if let Some(answer) = super::completed(item) {
		text.push_str(": completed.");
		if let Some(commit) = &subject.commit {
			text.push_str(&format!("\nCommit {commit}"));
		}
		result.push(Field::new("\nSummary:".into(), quote(&answer.summary), key));
		let values = answer.output.as_ref().and_then(|o| o.get("values")).and_then(Value::as_object);
		let mut extra = 0;
		let mut branch =
			input["branch"].as_str().map(|v| (v, if input["branch"] == needs["branch"] { root } else { key }));
		for (name, v) in values.into_iter().flatten() {
			let declared = item.expected_values.iter().find(|field| &field.name == name);
			if (name == "commit" || declared.is_some_and(|f| f.kind == super::ValueType::Commit))
				&& subject.commit.is_some()
				&& v.as_str() == subject.commit.as_deref()
			{
				continue;
			}
			if name == "branch"
				&& let Some(value) = v.as_str()
			{
				branch = Some((value, key));
				continue;
			}
			if declared.is_some() || (name == "link" && v.is_string()) {
				result.push(Field::new(format!("\n{name}:"), value(v), key));
			} else {
				extra += 1;
			}
		}
		if let Some((branch, source)) = branch {
			let (separator, label) = branch_label(branch);
			result.push(Field::new(format!("\n\nBranch{separator}"), label, source));
		}
		more = match extra {
			0 => String::new(),
			1 => format!("\n1 more value is in {key}."),
			_ => format!("\n{extra} more values are in {key}."),
		};
	} else if item.status == Status::Failed
		&& let Some(failure) = &item.failure
	{
		text.push('.');
		if let Some(id) = notes.run_id {
			text.push_str(&format!(" See the log for run {id}."));
		}
		result.push(Field::new(format!("\n{} failed:", link.name), quote(&failure.message), key));
	} else {
		text.push_str(&format!(".\n{} was {}.", link.name, crate::docs::word(item.status)));
	}
	if let Some((plan, key, _)) = notes.plan {
		result.push(Field::new(format!("\n\nAccepted plan ({key}):"), plan, key));
	}
	let mut found = String::from("\n\nWhat was found about it:");
	if step.release.is_none() && rounds.used == rounds.limit {
		let planning = outline.reviewed.is_some()
			&& outline.states.iter().any(|state| {
				matches!(outline.library_phase(state), Some("Planning" | "Challenging"))
					&& link.step.is_some_and(|n| state.steps.contains(&n))
			});
		match (planning, rounds.limit) {
			(true, 0) => found.push_str("\nNo new plans were allowed."),
			(false, 0) => {}
			(_, limit) => {
				let budget = if planning { "new plans" } else { "repairs" };
				found.push_str(&format!("\nAll {limit} {budget} have been used."));
			}
		}
	}
	if notes.findings.is_empty() {
		found.push_str("\nNo checks or reviews have been reported for this result.");
	}
	let mut findings = vec![];
	for mut finding in notes.findings {
		let key = std::mem::take(&mut finding.key);
		findings.push(finding_field(finding, key));
	}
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
	// Keep the verdicts and the commit in a long question. Only the field texts can shrink.
	let fixed = [&text, &more, &found, &earlier, purpose].iter().map(|s| s.chars().count()).sum::<usize>();
	let size = inputs.iter().chain(&result).chain(&findings).map(Field::size).sum::<usize>();
	let mut excess = (size + fixed).saturating_sub(MAX);
	trim(&mut inputs, &mut excess, true);
	trim(&mut findings, &mut excess, false);
	negative_first(&mut findings);
	result.reverse();
	trim(&mut result, &mut excess, false);
	result.reverse();

	let join = |fields: Vec<Field>| fields.into_iter().map(|f| f.label + &f.text).collect::<String>();
	// Many short input names alone can fill a page. Point to the root for
	// the remaining inputs without cutting the result or any verdict line.
	let mut omitted = String::new();
	if excess > 0 && !inputs.is_empty() {
		omitted = format!("\n… (see {root}, input.needs)");
		excess += omitted.chars().count();
		while excess > 0
			&& let Some(field) = inputs.pop()
		{
			excess = excess.saturating_sub(field.size());
		}
	}
	Ok(text + &join(result) + &more + &found + &join(findings) + &earlier + purpose + &join(inputs) + &omitted)
}

#[cfg(test)]
mod tests {
	use super::super::evidence::{Finding, Notes};
	use super::*;
	use guild_contract_kit::kit::Rounds;
	use serde_json::json;

	#[test]
	fn a_repair_with_many_results_names_every_source_within_the_limit() {
		let source = |n| format!("TS-{n}, wrk_{n:026}");
		let mut goal = format!("Repair the findings. {}\n- Check (TS-181), by \"checker\": passed.", "一".repeat(3000));
		let fields = (1..=180)
			.map(|n| {
				let finding = Finding {
					line: format!("- Review (TS-{n}), by \"reviewer\": not approved."),
					key: format!("TS-{n}"),
					source: source(n),
					text: "一".repeat(500),
					problem: Some(format!("- Review (TS-{n}) requested changes.")),
					reported: false,
				};
				finding_field(finding, source(n))
			})
			.collect();
		supplement(&mut goal, &source(190), fields, vec![("TS-181".into(), source(181))]);
		let length = goal.chars().count();
		assert!(length <= MAX, "repair goal has {length} characters");
		let shown = goal.matches("not approved.").count();
		assert!(shown > 0 && shown < 180);
		let last = goal.lines().last().unwrap();
		assert!(last.contains(&format!("{} fields omitted", 181 - shown)), "{last}");
		for n in shown + 1..=181 {
			assert!(last.contains(&source(n)), "{last}");
		}
	}

	#[test]
	fn a_cut_goal_still_says_where_to_read_the_result_that_it_cut() {
		let source = |n| format!("TS-{n}, wrk_{n:026}");
		let line = |n: u32| format!("\n- Review (TS-{n}), by \"reviewer\": approved.\nFindings:");
		let own = source(9);
		for lost in 1..90 {
			// The cut moves through the last reference, from its end to the text before it.
			let first = format!("{} Also (TS-3).{}", line(1), shorten(&"a".repeat(600), 500, &source(1)));
			let second = format!("{}{}", line(2), shorten(&"b".repeat(600), 500, &source(2)));
			let size = first.chars().count() + second.chars().count();
			let mut goal = format!("{}{first}{second}", "g".repeat(MAX - size + lost));
			goal = goal.chars().take(MAX - CUT.chars().count()).collect();
			goal.push_str(CUT);
			let fields = vec![Field::new("\n\nChecks:".into(), format!(" {}", "c".repeat(900)), source(4))];
			let results = (1..=3).map(|n| (format!("TS-{n}"), source(n))).collect();
			supplement(&mut goal, &own, fields, results);
			let length = goal.chars().count();
			assert!(length <= MAX, "{length} characters with {lost} lost");
			for n in 1..=3 {
				assert!(goal.contains(&source(n)), "{n} with {lost} lost: {}", goal.lines().last().unwrap());
			}
		}
		// A name that looks like a key hides nothing, and neither does a text that looks like the cut.
		let odd = format!("\n- Check (TS-3), by \"CI (TS-2)\": passed.\nReport: {}", "r".repeat(MAX));
		let mut goal = format!("Judge it.{}{odd}", line(1)).chars().take(MAX - CUT.chars().count()).collect::<String>();
		goal.push_str(CUT);
		supplement(&mut goal, &own, vec![], (1..=3).map(|n| (format!("TS-{n}"), source(n))).collect());
		let last = goal.lines().last().unwrap();
		assert!(last.contains(&source(2)) && last.contains(&source(3)) && !last.contains(&source(1)), "{last}");
		let whole = format!("Merge it.{} Fine.\n\nBranch:\n> a\n> b{CUT}", line(1));
		let mut goal = whole.clone();
		supplement(&mut goal, &own, vec![], vec![("TS-1".into(), source(1))]);
		assert_eq!(goal, whole);
		// A goal that was not cut stays as it is.
		let whole = format!("Judge it.{} Fine.{} Also fine.", line(1), line(2));
		let mut goal = whole.clone();
		supplement(&mut goal, &own, vec![], (1..=2).map(|n| (format!("TS-{n}"), source(n))).collect());
		assert_eq!(goal, whole);
	}

	#[test]
	fn a_full_page_keeps_each_verdict_and_the_commit() {
		let id = "wrk_01kd2yq6v8w3x5z7a9b1c2d3e4";
		let member = "mem_01kd2yq6v8w3x5z7a9b1c2d3e4";
		let at = "2026-12-22T10:00:00Z";
		let mut inputs = json!({"needs":{}});
		let mut needs = vec![];
		for i in 0..256 {
			let name = format!("{i:064}");
			needs.push(json!({"name":name,"type":"text","required":true}));
			inputs["needs"][name] = json!("i".repeat(56));
		}
		let rest = 32 * 1024 - inputs.to_string().len();
		inputs["needs"][format!("{:064}", 0)] = json!("i".repeat(56 + rest));
		assert_eq!(inputs.to_string().len(), 32 * 1024);
		let mut fields = vec![];
		let mut values = json!({});
		for i in 0..30 {
			let name = format!("{i:064}");
			fields.push(json!({"name":name,"type":"text"}));
			values[name] = json!("v".repeat(2000));
		}
		let commit = "a".repeat(64);
		values["commit"] = json!(commit);
		let mut outline: Outline = serde_json::from_value(json!({
			"name":"Edit","roles":[],"needs":needs,"commands":[],"states":[],
			"limits":{"steps":40,"at_once":4,"days":7},
			"steps":[{"name":"Write","kind":"work","number":1,"gives":fields},
				{"name":"Take over?","kind":"decide","number":2,"options":["Yes","No"]}]
		}))
		.unwrap();
		let item = serde_json::from_value(json!({
			"id":id,"key":"TS-3","workspace_id":"wsp_01kd2yq6v8w3x5z7a9b1c2d3e4","revision":1,"title":"Write",
			"step":{"name":"Write","kind":"work","number":1,"step":1,"run_item_id":id},
			"goal":"Write","acceptance_criteria":[],"status":"completed","holds":[],"priority":"normal","labels":[],
			"root_id":id,"depth":1,"blocked_by":[],"originator":member,"created_by":{"type":"member","id":member},
			"review":{"type":"none"},"resources":[],"limits":{},"attempts":1,"revisions_requested":0,
			"returns":0,"handoffs":0,"usage":{"input_tokens":0,"output_tokens":0},"created_at":at,"updated_at":at,
			"expected_values":fields,"result":{"summary":"Done","output":{"values":values}}
		}))
		.unwrap();
		let subject = NodeSubject { of: "1".into(), digest: None, commit: Some(commit.clone()) };
		let mut notes = Notes::default();
		notes.earlier = vec!["TS-12, TS-13".into(), "TS-8, TS-9".into(), "TS-4, TS-5".into()];
		let verdict = |n| format!("- Check (TS-{n}), by \"checker\": did not pass. Exit code 1.");
		for n in 20..24 {
			notes.findings.push(Finding {
				line: verdict(n),
				key: format!("TS-{n}"),
				source: String::new(),
				text: "f".repeat(20_000),
				problem: Some(format!("- Check (TS-{n}) did not pass. Exit code 1.")),
				reported: false,
			});
		}
		let rounds = Rounds { used: 3, limit: 3 };
		let page = question(&outline, &outline.steps[1], &item, &subject, notes, rounds, ("TS-1", &inputs)).unwrap();
		assert!(page.chars().count() <= MAX);
		assert!(page.contains(&format!(": completed.\nCommit {commit}")));
		assert_eq!(page.matches("… (see TS-3)").count(), 30);
		for n in 20..24 {
			assert!(page.contains(&verdict(n)) && page.contains(&format!("… (see TS-{n})")));
		}
		assert_eq!(page.matches("Earlier round:").count(), 3);
		assert!(page.contains("What this run is for:") && page.contains("… (see TS-1, input.needs)"));

		// Even without inputs a large number of verdicts can exceed the target.
		outline.needs.clear();
		outline.limits.steps = 200;
		let mut notes = Notes::default();
		for n in 4..124 {
			notes.findings.push(Finding {
				line: verdict(n),
				key: format!("TS-{n}"),
				source: String::new(),
				text: "f".repeat(80),
				problem: Some(format!("- Check (TS-{n}) did not pass. Exit code 1.")),
				reported: false,
			});
		}
		let empty = json!({"needs":{}});
		let page = question(&outline, &outline.steps[1], &item, &subject, notes, rounds, ("TS-1", &empty)).unwrap();
		assert!(page.chars().count() > MAX);
		let (opening, details) = page.split_once("\n\nWhat it is about:").unwrap();
		assert_eq!(opening.matches("did not pass. Exit code 1.").count(), 120);
		assert_eq!(details.matches("did not pass. Exit code 1.").count(), 120);
		assert!(page.contains(&format!(": completed.\nCommit {commit}")));
		assert!(!page.contains("input.needs"));
		assert!(page.contains("All 3 repairs have been used."));

		outline.reviewed = Some(guild_contract::contracts::Reviewed {
			replans: 2,
			repairs: 2,
			vote_input: "vote".into(),
			plan_input: None,
			delegate_input: None,
			replan_choice: None,
		});
		let rounds = Rounds { used: 2, limit: 2 };
		for (phase, budget) in [("Planning", "new plans"), ("Challenging", "new plans"), ("Building", "repairs")] {
			outline.states = serde_json::from_value(json!([
				{"number":1,"name":"Write","phase":phase,"steps":[1],"next":[]}
			]))
			.unwrap();
			let page =
				question(&outline, &outline.steps[1], &item, &subject, Notes::default(), rounds, ("TS-1", &empty))
					.unwrap();
			assert!(page.contains(&format!("All 2 {budget} have been used.")), "{phase}: expected {budget}");

			let none = Rounds { used: 0, limit: 0 };
			let page = question(&outline, &outline.steps[1], &item, &subject, Notes::default(), none, ("TS-1", &empty))
				.unwrap();
			assert!(!page.contains("have been used"), "{phase}");
			assert_eq!(page.contains("No new plans were allowed."), budget == "new plans", "{phase}");
		}
	}
}
