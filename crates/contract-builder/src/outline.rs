//! Only indices, lengths and closed enums enter the generated source.
use std::collections::{BTreeMap, BTreeSet};

use guild_contract::{common::name_problem, contracts::*, values::ValueType};

use crate::{
	Result, excerpt, limits, problem,
	source::{OUTLINE, PROGRAM},
};

// Wire readers tolerate future fields. For source files we also need the
// exact input keys, including empty lists that serialization would omit.
fn at(json: &str, offset: usize, message: &str) -> Problem {
	let mut lines = json[..offset].split('\n');
	let column = lines.next_back().unwrap().chars().count() + 1;
	problem(OUTLINE, lines.count() + 1, column, message)
}

type Fields = BTreeMap<String, usize>;

#[derive(Default)]
struct Locations {
	steps: Vec<Fields>,
	states: Vec<Fields>,
}

fn fields(json: &str, section: &str, rest: &mut &str, locations: &mut Locations) -> Result<Fields> {
	let names: &[&str] = match section {
		"outline" => &["name", "needs", "roles", "limits", "steps", "states", "commands", "reviewed"],
		"reviewed" => &["replans", "repairs", "vote_input", "plan_input", "delegate_input", "replan_choice"],
		"needs" => &["name", "type", "required", "about", "choices"],
		"roles" => &["name", "about", "never", "apart", "person"],
		"limits" => &["steps", "at_once", "days"],
		"steps" => &["number", "name", "kind", "role", "gives", "run", "report", "options", "release"],
		"gives" => &["name", "type", "choices", "required", "description"],
		"states" => &["number", "name", "phase", "steps", "next"],
		"next" => &["to", "when"],
		_ => unreachable!(),
	};
	let mut found = Fields::new();
	take(json, rest, '{')?;
	while !rest.starts_with('}') {
		let offset = json.len() - rest.len();
		let key = token::<String>(json, rest)?;
		if !names.contains(&key.as_str()) {
			return Err(at(json, offset, &format!("unknown field {}", excerpt(&key))));
		}
		take(json, rest, ':')?;
		match (section, key.as_str()) {
			("steps", "options") => options(json, rest)?,
			("outline", "reviewed") if rest.starts_with("null") => token::<()>(json, rest)?,
			("outline", "limits" | "reviewed") => {
				fields(json, &key, rest, locations)?;
			}
			("outline", "needs" | "roles" | "steps" | "states") | ("steps", "gives") | ("states", "next") => {
				take(json, rest, '[')?;
				while !rest.starts_with(']') {
					let item = fields(json, &key, rest, locations)?;
					match key.as_str() {
						"steps" => locations.steps.push(item),
						"states" => locations.states.push(item),
						_ => (),
					}
					if !rest.starts_with(',') {
						break;
					}
					take(json, rest, ',')?;
				}
				take(json, rest, ']')?;
			}
			_ => {
				token::<serde::de::IgnoredAny>(json, rest)?;
			}
		}
		found.insert(key, offset);
		if !rest.starts_with(',') {
			break;
		}
		take(json, rest, ',')?;
	}
	take(json, rest, '}')?;
	Ok(found)
}

fn options(json: &str, rest: &mut &str) -> Result<()> {
	take(json, rest, '[')?;
	while !rest.starts_with(']') {
		let offset = json.len() - rest.len();
		if !limits::label(&token::<String>(json, rest)?) {
			return Err(at(json, offset, "use a visible option without quotes, controls or surrounding spaces"));
		}
		if !rest.starts_with(',') {
			break;
		}
		take(json, rest, ',')?;
	}
	take(json, rest, ']')
}

fn take(json: &str, rest: &mut &str, ch: char) -> Result<()> {
	*rest =
		rest.strip_prefix(ch).ok_or_else(|| at(json, json.len() - rest.len(), &format!("expected {ch}")))?.trim_start();
	Ok(())
}

fn token<T: serde::de::DeserializeOwned>(json: &str, rest: &mut &str) -> Result<T> {
	let mut tokens = serde_json::Deserializer::from_str(rest).into_iter::<T>();
	let value = tokens
		.next()
		.transpose()
		.map_err(|e| at(json, json.len() - rest.len(), &excerpt(&e.to_string())))?
		.ok_or_else(|| at(json, json.len(), "incomplete outline"))?;
	*rest = rest[tokens.byte_offset()..].trim_start();
	Ok(value)
}

pub fn parse(json: &str) -> Result<Outline> {
	limits::json(json)?;
	let mut locations = Locations::default();
	let top = fields(json, "outline", &mut json.trim_start(), &mut locations)?;
	let o: Outline =
		serde_json::from_str(json).map_err(|e| problem(OUTLINE, e.line(), e.column(), excerpt(&e.to_string())))?;
	let invalid = |field: &str, message: &str| at(json, top[field], message);
	limits::tables(&o, invalid)?;
	if name_problem(&o.name).is_some() || o.name.chars().count() > 200 {
		return Err(invalid("name", "expected a visible name on one line of at most 200 characters"));
	}
	if !(1..=200).contains(&o.limits.steps)
		|| !(1..=20).contains(&o.limits.at_once)
		|| !(1..=30).contains(&o.limits.days)
	{
		return Err(invalid("limits", "expected 1–200 steps, 1–20 at once and 1–30 days"));
	}
	let mut names = BTreeSet::new();
	for n in &o.needs {
		if !key(&n.name, 64)
			|| !names.insert(&n.name)
			|| n.kind == NeedType::Unknown
			|| n.choices.len() > 50
			|| n.about.as_ref().is_some_and(|a| a.chars().count() > 500)
			|| !choices(&n.choices, n.kind == NeedType::Choice)
		{
			return Err(invalid(
				"needs",
				"expected unique input names, known types and distinct choices for choice inputs",
			));
		}
	}
	let roles: BTreeSet<_> = o.roles.iter().map(|r| &r.name).collect();
	if roles.len() != o.roles.len()
		|| o.roles.iter().any(|r| {
			!identifier(&r.name)
				|| r.apart == Some(Apart::Unknown)
				|| r.about.chars().count() > 500
				|| r.never.iter().any(|n| !roles.contains(n))
		}) {
		return Err(invalid("roles", "expected distinct role identifiers and known exclusions"));
	}
	if o.roles.iter().any(|r| r.never.contains(&r.name)) {
		return Err(invalid("roles", "a role cannot exclude itself in never. A reviewer needs a role of its own"));
	}
	let commands: BTreeSet<_> = o.commands.iter().collect();
	if commands.len() != o.commands.len() || o.commands.iter().any(|s| !key(s, 56)) {
		return Err(invalid("commands", "expected distinct command names"));
	}
	for (i, s) in o.steps.iter().enumerate() {
		let keys = &locations.steps[i];
		if let Some(problem) = name_problem(&s.name) {
			return Err(at(json, keys["name"], &format!("the step name {problem}")));
		}
		if let Some(&offset) = keys.get("report")
			&& s.kind != StepKind::Check
		{
			return Err(at(json, offset, "only a check can require a report"));
		}
		if let Some(&offset) = keys.get("gives")
			&& (s.kind != StepKind::Work || s.gives.len() > 30)
		{
			return Err(at(json, offset, "only work can have gives, with at most 30 outputs"));
		}
		if let Some((second, _)) = s.gives.iter().enumerate().filter(|(_, v)| v.kind == ValueType::Commit).nth(1) {
			return Err(at(json, item_offset(json, keys["gives"], second)?, "a work step can give at most one commit"));
		}
		if s.kind == StepKind::Decide {
			if keys.contains_key("release") && !s.release.as_ref().is_some_and(|label| s.options.contains(label)) {
				return Err(at(
					json,
					*keys.get("release").unwrap_or(&keys["kind"]),
					"release must name one of the decision options",
				));
			}
			if s.release.is_none() && !o.roles.iter().any(|r| r.person && Some(&r.name) == s.role.as_ref()) {
				return Err(at(
					json,
					*keys.get("role").unwrap_or(&keys["kind"]),
					"a decision without release needs a person",
				));
			}
		} else if let Some(&offset) = keys.get("release") {
			return Err(at(json, offset, "only decisions can have release"));
		}
		let mut outputs = BTreeSet::new();
		if o.reviewed.is_some() && s.kind == StepKind::Check && !s.run.as_ref().is_some_and(|c| commands.contains(c)) {
			return Err(at(
				json,
				*keys.get("run").unwrap_or(&keys["kind"]),
				&format!("check step {} needs a listed command in run", i + 1),
			));
		}
		if o.reviewed.is_some() && s.number as usize != i + 1 {
			return Err(at(json, keys["number"], &format!("expected step {}", i + 1)));
		}
		if o.reviewed.is_some() && s.kind == StepKind::Check && s.role.is_some() {
			return Err(at(json, keys["role"], &format!("check step {} cannot have a role", s.number)));
		}
		if s.number as usize != i + 1
			|| s.name.chars().count() > 200
			|| s.kind == StepKind::Unknown
			|| s.role.as_ref().is_some_and(|r| !roles.contains(r))
			|| (s.kind != StepKind::Check && s.role.is_none())
			|| s.run.as_ref().is_some_and(|r| !commands.contains(r))
			|| (s.kind == StepKind::Check) != s.run.is_some()
			|| s.options.len() > 10
			|| !choices(&s.options, s.kind == StepKind::Decide)
			|| s.gives.iter().any(|v| {
				!key(&v.name, 64)
					|| !outputs.insert(&v.name)
					|| matches!(v.kind, ValueType::Unknown(_))
					|| v.description.chars().count() > 500
					|| v.choices.len() > 50
					|| !choices(&v.choices, v.kind == ValueType::Choice)
			}) {
			return Err(invalid(
				"steps",
				&format!("check step {}, its number, kind, role, command, outputs and options", i + 1),
			));
		}
	}
	if o.states.is_empty() {
		return Err(invalid("states", "expected at least one state"));
	}
	let mut phases = BTreeMap::new();
	for (i, s) in o.states.iter().enumerate() {
		let keys = &locations.states[i];
		if let Some(problem) = name_problem(&s.name) {
			return Err(at(json, keys["name"], &format!("the state name {problem}")));
		}
		if let Some(&offset) = keys.get("phase") {
			if s.phase.as_deref().is_none_or(|p| p.trim().is_empty()) {
				return Err(at(json, offset, &format!("the phase of {} cannot be empty", excerpt(&s.name))));
			}
			if o.library_phase(s).is_none() {
				return Err(at(json, offset, &format!("use a library phase for {}", excerpt(&s.name))));
			}
		}
		if let Some(block) = o.library_phase(s)
			&& let Some(other) = phases.insert(block, &s.name)
		{
			return Err(at(
				json,
				*keys.get("phase").unwrap_or(&keys["name"]),
				&format!(
					"{} already uses phase {block}. Choose another phase for {}",
					excerpt(other),
					excerpt(&s.name)
				),
			));
		}
		if o.reviewed.is_some()
			&& let Some(n) = s.steps.iter().find(|&&n| n == 0 || n as usize > o.steps.len())
		{
			return Err(at(json, keys["steps"], &format!("missing step {n} in {}", excerpt(&s.name))));
		}
		if s.number as usize != i + 1
			|| s.name.chars().count() > 100
			|| s.steps.iter().any(|n| *n == 0 || *n as usize > o.steps.len())
			|| s.next.iter().any(|f| {
				f.to == 0 || f.to as usize > o.states.len() || f.when.as_ref().is_some_and(|v| v.chars().count() > 200)
			}) {
			return Err(invalid("states", &format!("check state {}, its number, steps and transitions", i + 1)));
		}
	}
	Ok(o)
}

fn key(name: &str, max: usize) -> bool {
	(1..=max).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

pub fn identifier(name: &str) -> bool {
	(1..=64).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn choices(values: &[String], required: bool) -> bool {
	values.is_empty() != required
		&& values.iter().all(|v| (1..=200).contains(&v.chars().count()))
		&& values.iter().collect::<BTreeSet<_>>().len() == values.len()
}

pub fn role(o: &Outline, name: &str) -> u32 {
	(o.roles.iter().position(|r| r.name == name).unwrap() + 1) as u32
}

fn value(v: &str, variant: &str, required: bool, choices: usize) -> String {
	let mut test = format!("{v} is {variant}");
	if variant == "Number" {
		let max = guild_contract_kit::wire::MAX_NUMBER;
		test = format!("({v} matches Val::Number(x) && -{max} <= x <= {max})");
	} else if choices > 0 {
		test = format!("({v} matches Val::Choice(c) && 1 <= c <= {choices})");
	}
	if !required {
		test = format!("({test} || {v} is Absent)");
	}
	test
}

fn any(cases: Vec<String>) -> String {
	if cases.is_empty() { "false".into() } else { format!("\n    ||| {}", cases.join("\n    ||| ")) }
}

// Only the kit's closed set of phase names can carry data. Give every
// other display name a numeric variant, keeping user text out of Rust.
pub fn phase(o: &Outline, s: &StateOutline) -> String {
	o.library_phase(s).map_or_else(|| format!("State{}", s.number), str::to_owned)
}

// The history model names steps by their purpose. Bind them by phase and
// kind, independently of display labels, author code and declaration order.
pub fn release(step: &StepOutline) -> u32 {
	step.options.iter().position(|v| Some(v) == step.release.as_ref()).map_or(0, |i| i as u32 + 1)
}

fn review_sentences(promises: &mut [Promise], planned: bool) {
	for p in promises {
		let description = match p.id.as_str() {
			"start_order" if planned => {
				"The run orders a plan exactly once, alone on the first turn. It orders the first result if \
				and only if the plan succeeds, alone on the next turn and based solely on that plan."
			}
			"start_order" => "The run asks for the first result exactly once, at the start.",
			"fresh_gate" => {
				"Every completed result or revision gets its own review. Earlier approvals do not carry over."
			}
			"repairs" => {
				"Each revision links the result and its unsuccessful review. The run allows at most two revisions."
			}
			"on_red" => {
				"A positive review requests a vote. A negative or failed review requests a revision \
				or, if none remain, asks a person what to do. A refused or failed vote or any answer to that last question ends the run \
				without a result."
			}
			"independent_reviews" => {
				"A successful run needs approval from a reviewer who did not produce or revise any result."
			}
			"person_said_yes" => {
				"The last answer before the run returns a result is a person choosing “{release}” for that result."
			}
			"right_result" => "A successful run returns the latest completed result.",
			"frontier" if planned => {
				"Each open turn leaves at least one order awaiting an answer. The run ends with a single end \
				order and no pending answers or later turns."
			}
			"frontier" => {
				"Until the run ends, a step awaits an answer. Afterward nothing is open and no new step starts."
			}
			"progress" if planned => {
				"Each answer lowers a nonnegative rank that reaches zero exactly when the run ends. The run \
				takes at most 19 answers and 20 orders, including the final order."
			}
			"progress" => {
				"Each answer brings the run closer to its end. There are at most seven answers and eight orders, \
				including the final order."
			}
			_ => continue,
		};
		p.text = description.into();
	}
}

// The vote policy is known only when binding promises. On a refusal,
// locate the selected option in the original JSON, including escapes.
fn option_offset(json: &str, step: &StepOutline) -> Result<usize> {
	let mut locations = Locations::default();
	fields(json, "outline", &mut json.trim_start(), &mut locations)?;
	item_offset(json, locations.steps[step.number as usize - 1]["options"], release(step) as usize - 1)
}

fn item_offset(json: &str, key: usize, index: usize) -> Result<usize> {
	let mut rest = &json[key..];
	token::<String>(json, &mut rest)?;
	take(json, &mut rest, ':')?;
	take(json, &mut rest, '[')?;
	for _ in 0..index {
		token::<serde::de::IgnoredAny>(json, &mut rest)?;
		take(json, &mut rest, ',')?;
	}
	Ok(json.len() - rest.len())
}

pub fn source_problem(pair: &Source, names: &crate::syntax::Functions, generated: &str, p: &Problem) -> Problem {
	let line = p.line as usize;
	let mut rule = "outline";
	let mut row = "";
	for text in generated.lines().take(line) {
		row = text.trim();
		if let Some((_, signature)) = row.split_once("fn ")
			&& let Some((name, _)) = signature.split_once('(')
		{
			rule = name;
		} else if row.starts_with("ensures (model().initial)") {
			rule = "start";
		} else if row.starts_with("ensures (model().reacts)") {
			rule = "next";
		}
	}
	let promise = match p.file.as_str() {
		"outline.rs" => rule.strip_prefix("check_"),
		"trace.rs" => rule.strip_prefix("claim_"),
		"reviewed.rs" => rule.strip_prefix("claim_reviewed_"),
		_ => None,
	};
	if let Some(id) = promise {
		let message = format!("Promise {id} failed. {}", p.text);
		let marker = crate::promise_lines(&pair.rust)
			.find(|(_, claim)| claim.split_ascii_whitespace().next() == Some(id))
			.map(|(line, _)| line);
		return match marker.or_else(|| names.proofs.get(id).copied()) {
			Some(line) => problem(PROGRAM, line, 1, message),
			None => problem(OUTLINE, 1, 1, message),
		};
	}
	if rule == "model"
		&& let Some((name @ ("initial" | "reacts"), _)) = row.split_once(':')
	{
		rule = name;
	}
	let message = format!("Rule {rule} failed. {}", p.text);
	if p.file != "outline.rs" {
		return problem(PROGRAM, 1, 1, message);
	}
	if let Some(line) = names.rules.get(rule).or_else(|| names.specs.get(rule)) {
		return problem(PROGRAM, *line, 1, message);
	}
	let json = &pair.outline;
	let offset = table_offset(json, rule, row).unwrap_or(0);
	at(json, offset, &message)
}

fn table_offset(json: &str, rule: &str, row: &str) -> Option<usize> {
	let mut loc = Locations::default();
	let top = fields(json, "outline", &mut json.trim_start(), &mut loc).ok()?;
	let number = |prefix: &str| {
		let (_, rest) = row.split_once(prefix)?;
		rest.split(|c: char| !c.is_ascii_digit()).next()?.parse::<usize>().ok()
	};
	let (section, index) = match rule {
		"declared" | "output" | "choice" => ("steps", number("s.0 == ")),
		"release_choice" | "command" => {
			let n = row.split_once(" => ")?.0.split_whitespace().next_back()?.parse().ok();
			("steps", n)
		}
		"in_state" | "follows" => {
			let state = loc.states.get(number("p == ")?.checked_sub(1)?)?;
			return state.get(if rule == "follows" { "next" } else { "steps" }).copied();
		}
		"phase_number" => ("states", number("=> ")),
		"valid" => ("needs", number("n.values@[").map(|i| i + 1)),
		"owners" | "human" | "excludes" => ("roles", number("r.0 == ")),
		"limits" => return top.get("limits").copied(),
		"ids" | "reviewed_ids" => ("steps", number("Step(")),
		_ => return None,
	};
	let key = *top.get(section)?;
	index.and_then(|n| n.checked_sub(1)).and_then(|i| item_offset(json, key, i).ok()).or(Some(key))
}

#[cfg(test)]
pub fn ids(o: &Outline, promises: &mut [Promise]) -> Result<String> {
	ids_at(&serde_json::to_string(o).unwrap(), o, promises)
}

fn bind_release(json: &str, step: &StepOutline, p: &mut Promise) -> Result<()> {
	let label = step.release.as_ref().unwrap();
	let available = 300 - p.text.replace("{release}", "").chars().count();
	if label.chars().count() > available {
		return Err(at(
			json,
			option_offset(json, step)?,
			&format!("the release option for {} can have at most {available} characters", p.id),
		));
	}
	p.text = p.text.replace("{release}", label);
	Ok(())
}

fn repair_budget(limit: u32) -> String {
	match limit {
		1 => "one repair".into(),
		3 => "three repairs".into(),
		_ => format!("{limit} repairs"),
	}
}

fn reviewed_ids(json: &str, o: &Outline, profile: &Reviewed, promises: &mut [Promise]) -> Result<String> {
	use StepKind::{Check, Decide, Review, Work};
	let mut loc = Locations::default();
	let top = fields(json, "outline", &mut json.trim_start(), &mut loc)?;
	let flag = |field: &str, name: &str| {
		o.needs
			.iter()
			.position(|n| n.name == name && n.kind == NeedType::YesNo && n.required)
			.map(|i| i + 1)
			.ok_or_else(|| at(json, top["reviewed"], &format!("{field} must name a required yes_no input")))
	};
	let input = flag("vote_input", &profile.vote_input)?;
	let decisions = match (&profile.plan_input, &profile.delegate_input, &profile.replan_choice) {
		(None, None, None) => None,
		(Some(plan), Some(delegate), Some(again)) => {
			let plan = flag("plan_input", plan)?;
			let delegate = flag("delegate_input", delegate)?;
			if plan == input || delegate == input || plan == delegate {
				return Err(at(json, top["reviewed"], "vote_input, plan_input and delegate_input must be distinct"));
			}
			Some((plan, delegate, again))
		}
		_ => return Err(at(json, top["reviewed"], "set plan_input, delegate_input and replan_choice together")),
	};
	let extra = u64::from(decisions.is_some());
	let orders = (2 + extra) * (1 + u64::from(profile.replans)) + (12 + extra) * (1 + u64::from(profile.repairs)) + 2;
	if u64::from(o.limits.steps) < orders || o.limits.at_once < 3 {
		return Err(at(json, top["limits"], &format!("reviewed needs at least {orders} steps and 3 orders at once")));
	}
	let mut bound = BTreeMap::new();
	let mut used = BTreeSet::new();
	let mut commands = BTreeSet::new();
	let mut phases = vec![
		("Planning", Work, &["plan"][..]),
		("Challenging", Review, &["challenge"]),
		("Building", Work, &["make"]),
		("Checking", Check, &["first", "second", "third"]),
		("Reviewing", Review, &["read", "break"]),
		("Repairing", Work, &["fix"]),
		("Deciding", Decide, &["vote"]),
		("Merging", Work, &["merge"]),
		("Confirming", Check, &["one", "two"]),
		("Trying", Review, &["tester"]),
		("Asking", Decide, &["ask"]),
		("Draining", StepKind::Unknown, &[]),
		("Done", StepKind::Unknown, &[]),
		("Stopped", StepKind::Unknown, &[]),
	];
	if decisions.is_some() {
		phases.push(("PlanDecision", Decide, &["plan_vote"]));
		phases.push(("RiskChecks", Check, &["safe", "data"]));
		phases.push(("Judging", Review, &["judge"]));
	} else {
		phases.push(("Weighing", Check, &["safe"]));
	}
	for (phase, kind, names) in phases {
		let state = o
			.states
			.iter()
			.find(|s| o.library_phase(s) == Some(phase))
			.ok_or_else(|| at(json, top["states"], &format!("reviewed needs a {phase} phase")))?;
		let offset = loc.states[state.number as usize - 1]["steps"];
		if state.steps.len() != names.len() {
			let message = if names.is_empty() {
				format!("{phase} must have no steps")
			} else {
				format!("{phase} needs {} distinct {kind:?} steps", names.len())
			};
			return Err(at(json, offset, &message));
		}
		for (&id, &name) in state.steps.iter().zip(names) {
			let step = &o.steps[id as usize - 1];
			if step.kind != kind || !used.insert(id) {
				return Err(at(json, offset, &format!("{phase} needs a distinct {kind:?} step at {id}")));
			}
			let keys = &loc.steps[id as usize - 1];
			if kind == Check && !commands.insert(&step.run) {
				return Err(at(json, keys["run"], &format!("{phase} step {id} needs a distinct command")));
			}
			if kind == Decide {
				let r = role(o, step.role.as_ref().unwrap());
				if !o.roles[r as usize - 1].person {
					return Err(at(json, keys["role"], &format!("{phase} needs a person")));
				}
				if (name != "ask") != step.release.is_some() {
					return Err(at(
						json,
						keys["kind"],
						"Deciding and PlanDecision need a release option and Asking must omit it",
					));
				}
			}
			bound.insert(name, step);
		}
	}
	if let Some(s) = o.steps.iter().find(|s| !used.contains(&s.number)) {
		return Err(at(json, loc.steps[s.number as usize - 1]["number"], "each reviewed step needs a phase"));
	}
	// Checks, approvals and the trial are promised for one commit, so the work has to name it.
	for name in ["make", "fix", "merge"] {
		let step = bound[name];
		if !step.gives.iter().any(|v| v.kind == ValueType::Commit && v.required) {
			return Err(at(
				json,
				loc.steps[step.number as usize - 1]["number"],
				&format!("{} must give a required commit", step.name),
			));
		}
	}
	let role_id = |name: &str| role(o, bound[name].role.as_ref().unwrap());
	let reviewer = |name: &str| &o.roles[role_id(name) as usize - 1];
	let mut exclusions = vec![
		("challenge", &["plan"][..]),
		("read", &["make", "fix"]),
		("break", &["make", "fix", "read"]),
		("tester", &["make", "fix", "merge"]),
	];
	if decisions.is_some() {
		if reviewer("judge").person {
			return Err(at(json, loc.steps[bound["judge"].number as usize - 1]["role"], "Judging needs an agent role"));
		}
		exclusions.push(("judge", &["plan", "make", "fix", "read", "break", "merge"]));
	}
	for (name, others) in exclusions {
		let r = reviewer(name);
		if others.iter().any(|other| role_id(other) == role_id(name)) {
			let step = bound[name];
			return Err(at(
				json,
				loc.steps[step.number as usize - 1]["role"],
				&format!("{} needs a role of its own", step.name),
			));
		}
		for &other in others {
			let excluded = &reviewer(other).name;
			if !r.never.contains(excluded) {
				return Err(at(
					json,
					item_offset(json, top["roles"], role_id(name) as usize - 1)?,
					&format!("{} must list {excluded} in never", r.name),
				));
			}
		}
	}
	if reviewer("read").apart != reviewer("break").apart {
		return Err(at(json, top["roles"], "Reviewing needs two distinct roles with the same apart rule"));
	}
	let vote = bound["vote"];
	let step = |name: &str| format!("Step({})", bound[name].number);
	let pair = |name: &str| format!("({}, Role({}))", step(name), role_id(name));
	let policy = if let Some((plan, delegate, label)) = decisions {
		let decision = bound["plan_vote"];
		let again = decision
			.options
			.iter()
			.position(|v| v == label)
			.ok_or_else(|| at(json, top["reviewed"], "replan_choice must name a PlanDecision option"))?
			+ 1;
		if again == release(decision) as usize || decision.options.len() < 3 {
			return Err(at(json, top["reviewed"], "use different options for release, replan_choice and stop"));
		}
		format!(
			"plan_input: {plan}, delegate_input: {delegate}, plan_vote: {}, build: {}, again: {again}, judge: {}, data: {}",
			pair("plan_vote"),
			release(decision),
			pair("judge"),
			step("data")
		)
	} else {
		"plan_input: 0, delegate_input: 0, plan_vote: (Step(0), Role(0)), build: 0, again: 0, judge: (Step(0), Role(0)), data: Step(0)".into()
	};
	for p in promises {
		match p.id.as_str() {
			"plan_accepted" => {
				let plans = match (profile.replans, decisions.is_some()) {
					(1, true) => "one replan".into(),
					(2, true) => "two replans".into(),
					(n, true) => format!("{n} replans"),
					(1, false) => "one new plan".into(),
					(2, false) => "two new plans".into(),
					(n, false) => format!("{n} new plans"),
				};
				if decisions.is_some() {
					p.text = "Build follows an independent review accepting the latest plan and, if requested, your \
						‘{release}’ for that plan. There are at most {replans}. Every repair follows that build."
						.into();
				}
				p.text = p.text.replace("{replans}", &plans);
				if decisions.is_some() {
					bind_release(json, bound["plan_vote"], p)?;
				}
			}
			"all_required" => {
				if decisions.is_some() {
					p.text = "Every merge needs three passes and two independent approvals on this commit. Unless you \
						say {release} for it, approval before every merge must be off, the data check must pass and either \
						the risk check passes or an authorized independent judge approves this commit."
						.into();
				}
				bind_release(json, vote, p)?;
			}
			"on_red" if decisions.is_some() => {
				p.text =
					"We wait for the group. A problem uses a replan or repair if available. Failure to run costs no \
					repair. Possible data loss always needs you. Other risks follow your choice. A stuck run stops or \
					asks who takes over. Refused merges stop."
						.into();
			}
			"progress" => {
				if decisions.is_some() {
					p.text = "Each answer brings the run closer to its end. There are at most {answers} answers and {orders} orders.".into();
				}
				p.text =
					p.text.replace("{answers}", &(orders - 1).to_string()).replace("{orders}", &orders.to_string());
			}
			"repairs" => p.text = p.text.replace("{repairs}", &repair_budget(profile.repairs)),
			_ => (),
		}
	}
	let mut base = String::new();
	for name in ["plan", "make", "fix", "vote", "merge", "ask", "tester"] {
		base.push_str(&format!("{name}: {},\n", pair(name)));
	}
	Ok(format!(
		r#"
#[cfg(verus_only)]
verus! {{
pub open spec fn ids() -> Ids {{
	Ids {{ code: true, confirm: true, conditional: true, repairs: {}, ask_before_merge: {input},
		{base} yes: {}, safe: {}, test: {}, review: {}, deployed: {} }}
}}
pub open spec fn reviewed_ids() -> crate::reviewed::ReviewedIds {{
	crate::reviewed::ReviewedIds {{ base: ids(), replans: {}, challenge: {}, {policy},
		checks: [{}, {}, {}], reviews: [{}, {}], confirmations: [{}, {}] }}
}}
}}
"#,
		profile.repairs,
		release(vote),
		step("safe"),
		step("first"),
		pair("read"),
		step("two"),
		profile.replans,
		pair("challenge"),
		step("first"),
		step("second"),
		step("third"),
		pair("read"),
		pair("break"),
		step("one"),
		step("two")
	))
}

pub fn ids_at(json: &str, o: &Outline, promises: &mut [Promise]) -> Result<String> {
	if let Some(profile) = &o.reviewed {
		return reviewed_ids(json, o, profile, promises);
	}
	let state = |name: &str| o.states.iter().find(|s| o.library_phase(s) == Some(name));
	let display = |name: &str| state(name).map_or_else(|| name.to_owned(), |s| excerpt(&s.name));
	let merging = state("Merging").is_some();
	let code = state("Planning").is_some() || merging;
	let confirm = state("Confirming").is_some();
	let conditional = promises.iter().any(|p| p.id == "person_where_needed");
	let always = promises.iter().any(|p| p.id == "person_said_yes");
	let invalid = |msg: &str| problem(OUTLINE, 1, 1, msg);
	if !confirm && (conditional || promises.iter().any(|p| p.id == "confirmed")) {
		return Err(invalid("confirmed and person_where_needed require a Confirming phase"));
	}
	if confirm && (!code || always == conditional) {
		return Err(invalid(&format!(
			"{} needs a merge and exactly one of person_said_yes and person_where_needed",
			display("Confirming")
		)));
	}
	let mut ask_before_merge = 0;
	if conditional {
		let n = o.needs.iter().position(|n| n.name == "ask_before_merge" && n.kind == NeedType::YesNo && n.required);
		ask_before_merge =
			n.ok_or_else(|| invalid("person_where_needed needs a required yes_no input ask_before_merge"))? + 1;
	}
	let repairs = if confirm {
		if o.limits.steps < 12 || o.limits.at_once < 3 {
			return Err(invalid(&format!("{} needs at least 12 steps and 3 orders at once", display("Confirming"))));
		}
		(o.limits.steps - 12) / 9
	} else if code {
		3
	} else {
		2
	};
	if confirm {
		for (id, description) in
			crate::TRACE.lines().filter_map(|line| line.strip_prefix("// confirming ")?.split_once(' '))
		{
			if let Some(p) = promises.iter_mut().find(|p| p.id == id) {
				p.text = description
					.replace("{repairs}", &repair_budget(repairs))
					.replace("{answers}", &(11 + 9 * repairs).to_string())
					.replace("{orders}", &(12 + 9 * repairs).to_string());
			}
		}
	} else if !merging {
		review_sentences(promises, code);
	}
	if !code && promises.iter().any(|p| p.id == "test_before_merge") {
		return Err(problem(OUTLINE, 1, 1, "test_before_merge needs a merge step"));
	}
	let versions = promises.iter().any(|p| {
		crate::sentence(&p.id).is_some()
			&& !matches!(p.id.as_str(), "outline" | "start_order" | "frontier" | "progress")
	});
	let start = promises.iter().any(|p| p.id == "start_order");
	let mut used = BTreeSet::new();
	let mut contributors = BTreeSet::new();
	let mut fields = format!(
		"confirm: {confirm}, conditional: {conditional}, repairs: {repairs}, ask_before_merge: {ask_before_merge},\n"
	);
	for (field, name, kind, code_only) in [
		("plan", "Planning", StepKind::Work, true),
		("make", "Building", StepKind::Work, false),
		("test", "Checking", StepKind::Check, true),
		("review", "Checking", StepKind::Review, false),
		("fix", "Repairing", StepKind::Work, false),
		("vote", "Deciding", StepKind::Decide, false),
		("merge", "Merging", StepKind::Work, true),
		("ask", "Asking", StepKind::Decide, false),
		("safe", "Weighing", StepKind::Check, true),
		("deployed", "Confirming", StepKind::Check, true),
		("tester", "Confirming", StepKind::Review, true),
	] {
		let unused = match field {
			"safe" => !confirm || (!conditional && state(name).is_none()),
			"deployed" | "tester" => !confirm,
			_ => !code && code_only,
		};
		let (step, role) = if unused {
			(0, 0)
		} else {
			let label = display(name);
			let mut candidates = state(name)
				.into_iter()
				.flat_map(|s| &s.steps)
				.map(|n| &o.steps[*n as usize - 1])
				.filter(|s| s.kind == kind);
			let candidate = candidates.next().filter(|s| candidates.next().is_none() && used.insert(s.number));
			if candidate.is_none() && (versions || (start && matches!(field, "plan" | "make"))) {
				return Err(problem(
					OUTLINE,
					1,
					1,
					format!("library promises need one distinct {kind:?} step in {label}"),
				));
			}
			if confirm && let Some(s) = candidate {
				if kind == StepKind::Check && s.run.as_deref() != Some(field) {
					return Err(invalid(&format!("the check in {label} must run the {field} command")));
				}
				if matches!(field, "vote" | "ask")
					&& !o.roles.iter().any(|r| r.person && Some(&r.name) == s.role.as_ref())
				{
					return Err(invalid(&format!("the decision in {label} needs a person")));
				}
				if field == "ask" && s.release.is_some() {
					return Err(invalid(&format!("{label} must have no release option")));
				}
				if matches!(field, "make" | "fix" | "merge") {
					contributors.insert(s.role.as_ref().unwrap());
				}
				if field == "tester" {
					if state(name).unwrap().steps.len() != 2 {
						return Err(invalid(&format!(
							"{label} issues exactly one deployed check and one tester review"
						)));
					}
					let tester = &o.roles[role(o, s.role.as_ref().unwrap()) as usize - 1];
					for role in &contributors {
						if !tester.never.contains(role) {
							return Err(invalid(&format!("the tester must list {role} in never")));
						}
					}
				}
			}
			if field == "vote" {
				fields.push_str(&format!("yes: {},\n", candidate.map_or(0, release)));
				if let Some(p) =
					promises.iter_mut().find(|p| matches!(p.id.as_str(), "person_said_yes" | "person_where_needed"))
				{
					let step = candidate
						.filter(|s| s.release.is_some())
						.ok_or_else(|| invalid(&format!("{} needs a step in {label} with a release option", p.id)))?;
					bind_release(json, step, p)?;
				}
			}
			candidate.map_or((0, 0), |s| (s.number, s.role.as_ref().map_or(0, |r| role(o, r))))
		};
		if kind == StepKind::Check {
			fields.push_str(&format!("{field}: Step({step}),\n"));
		} else {
			fields.push_str(&format!("{field}: (Step({step}), Role({role})),\n"));
		}
	}
	if versions && let Some(s) = o.steps.iter().find(|s| s.kind == StepKind::Work && !used.contains(&s.number)) {
		return Err(problem(
			OUTLINE,
			1,
			1,
			format!(
				"work step {} ({}) must be bound to planning, making, repairing or merging for these promises",
				s.number,
				excerpt(&s.name)
			),
		));
	}
	Ok(format!(
		"
#[cfg(verus_only)]
verus! {{
pub open spec fn ids() -> Ids {{
    Ids {{ code: {code}, {fields} }}
}}
}}
"
	))
}

pub fn generate(o: &Outline) -> (String, String) {
	let mut variants = String::new();
	let mut states = Vec::new();
	let mut transitions = Vec::new();
	let mut numbers = String::new();
	let mut read = String::new();
	let mut write = String::new();
	for s in &o.states {
		let name = phase(o, s);
		let id = s.number;
		let (ty, pattern, payload) = match name.as_str() {
			"Checking" | "Confirming" | "Reviewing" | "Draining" | "RiskChecks" => ("(Gate)", "(g)", "Checking(g)"),
			"Deciding" | "Merging" | "Weighing" | "Challenging" | "Trying" | "PlanDecision" | "Judging" => {
				("(OrderNo)", "(q)", "Subject(q)")
			}
			_ => ("", "", "Plain"),
		};
		for step in &s.steps {
			states.push(format!("p == {id} && s.0 == {step}"));
		}
		for follow in &s.next {
			transitions.push(format!("p == {id} && q == {}", follow.to));
		}
		let field = if ty.is_empty() { "" } else { "(_)" };
		numbers.push_str(&format!("Phase::{name}{field} => {id}u32,\n"));
		variants.push_str(&format!("    {name}{ty},\n"));
		read.push_str(&format!("            ({id}, Payload::{payload}) => Phase::{name}{pattern},\n"));
		write.push_str(&format!("        Phase::{name}{pattern} => ({id}, Payload::{payload}),\n"));
	}
	// Keep the model's vocabulary even for partial outlines. No absent
	// phase has a wire number or a constructor in the author's language.
	let declared_phase = |name: &str| o.states.iter().any(|s| o.library_phase(s) == Some(name));
	let mut missing = false;
	for &name in LIBRARY_PHASES {
		// Only confirmation outlines add the two optional variants.
		if !matches!(name, "Weighing" | "Confirming") && !declared_phase(name) {
			missing = true;
			let ty = match name {
				"Checking" => "(Gate)",
				"Deciding" | "Merging" => "(OrderNo)",
				_ => "",
			};
			variants.push_str(&format!("    {name}{ty},\n"));
		}
	}
	if missing {
		numbers.push_str("_ => 0u32,\n");
		write.push_str("_ => unreachable!(),\n");
	}
	let mut valid = vec![format!("n.values@.len() == {}", o.needs.len())];
	for (i, n) in o.needs.iter().enumerate() {
		let variant = match n.kind {
			NeedType::Number => "Number",
			NeedType::YesNo => "Flag",
			NeedType::Choice => "Choice",
			NeedType::Text | NeedType::Url | NeedType::Commit => "Hidden",
			NeedType::Unknown => unreachable!(),
		};
		valid.push(value(&format!("n.values@[{i}]"), variant, n.required, n.choices.len()));
	}
	let (mut owners, mut human, mut excludes) = (vec![], vec![], vec![]);
	for (i, r) in o.roles.iter().enumerate() {
		let index = i + 1;
		if r.apart == Some(Apart::Owners) {
			owners.push(format!("r.0 == {index}"));
		}
		if r.person {
			human.push(format!("r.0 == {index}"));
		}
		for other in &r.never {
			excludes.push(format!("r.0 == {index} && t.0 == {}", role(o, other)));
		}
	}
	let mut declared = Vec::new();
	let mut outputs = vec![];
	let mut choices = vec![];
	let mut releases = String::new();
	let mut commands = String::new();
	for step in &o.steps {
		let index = step.number;
		let kind = match step.kind {
			StepKind::Work => 1,
			StepKind::Check => 2,
			StepKind::Review => 3,
			StepKind::Decide => 4,
			StepKind::Unknown => unreachable!(),
		};
		let r = step.role.as_ref().filter(|_| kind != 2).map_or(0, |name| role(o, name));
		declared.push(format!("s.0 == {index} && kind == {kind} && r.0 == {r}"));
		match step.kind {
			StepKind::Work => {
				let mut check = format!("s.0 == {index} && v.len() == {}", step.gives.len());
				for (i, v) in step.gives.iter().enumerate() {
					let variant = match v.kind {
						ValueType::Number => "Number",
						ValueType::Boolean => "Flag",
						ValueType::Text | ValueType::Url | ValueType::Commit => "Hidden",
						ValueType::Choice => "Choice",
						ValueType::Unknown(_) => unreachable!(),
					};
					check.push_str(" && ");
					check.push_str(&value(&format!("v[{i}]"), variant, v.required, v.choices.len()));
				}
				outputs.push(check);
			}
			StepKind::Check => {
				let command = o.commands.iter().position(|v| Some(v) == step.run.as_ref()).unwrap() + 1;
				commands.push_str(&format!("{index} => {command}u32,\n"));
			}
			StepKind::Decide => {
				choices.push(format!("s.0 == {index} && 1 <= c <= {}", step.options.len()));
				releases.push_str(&format!("{index} => {}u32,\n", release(step)));
			}
			StepKind::Review => (),
			StepKind::Unknown => unreachable!(),
		}
	}
	// Old outlines keep their original enum, including exhaustive matches.
	let gate =
		if declared_phase("Confirming") { "match p { Phase::Confirming(g) => Some(g), _ => None }" } else { "None" };
	let subject =
		if declared_phase("Weighing") { "match p { Phase::Weighing(q) => Some(q), _ => None }" } else { "None" };
	let projection = |name: &str| {
		if declared_phase(name) {
			format!("match p {{ Phase::{name}(x) => Some(x), _ => None }}")
		} else {
			"None".into()
		}
	};
	let plan = projection("PlanDecision");
	let risks = projection("RiskChecks");
	let judge = projection("Judging");
	let reviewed_phases = if o.reviewed.is_some() {
		format!(
			"
pub open spec fn plan_phase(p: Phase) -> Option<OrderNo> {{ {plan} }}
pub open spec fn risk_phase(p: Phase) -> Option<Gate> {{ {risks} }}
pub open spec fn judge_phase(p: Phase) -> Option<OrderNo> {{ {judge} }}"
		)
	} else {
		String::new()
	};
	let tables = format!(
		"{reviewed_phases}
pub open spec fn confirming_phase(p: Phase) -> Option<Gate> {{ {gate} }}
pub open spec fn weighing_phase(p: Phase) -> Option<OrderNo> {{ {subject} }}
pub open spec fn phase_number(p: Phase) -> u32 {{ match p {{ {numbers} }} }}
pub open spec fn in_state(p: u32, s: Step) -> bool {{ {} }}
pub open spec fn follows(p: u32, q: u32) -> bool {{ {} }}
pub open spec fn declared(s: Step, kind: u32, r: Role) -> bool {{ {} }}
pub open spec fn limits() -> (u32, u32, u32) {{ ({}u32, {}u32, {}u32) }}
pub open spec fn valid(n: Needs) -> bool {{
    &&& {}
}}
pub open spec fn output(s: Step, v: Seq<Val>) -> bool {{ {} }}
pub open spec fn command(s: Step) -> u32 {{ match s.0 {{ {commands} _ => 0u32 }} }}
pub open spec fn owners(r: Role) -> bool {{ {} }}
pub open spec fn human(r: Role) -> bool {{ {} }}
pub open spec fn excludes(r: Role, t: Role) -> bool {{ {} }}
pub open spec fn release_choice(s: Step) -> u32 {{ match s.0 {{ {releases} _ => 0u32 }} }}
pub open spec fn choice(s: Step, c: u32) -> bool {{ {} }}
",
		any(states),
		any(transitions),
		any(declared),
		o.limits.steps,
		o.limits.at_once,
		o.limits.days,
		valid.join("\n    &&& "),
		any(outputs),
		any(owners),
		any(human),
		any(excludes),
		any(choices)
	);
	let generated = include_str!("../../../contracts/builder/outline.rs")
		.replace("@tables@", &tables)
		.replace("@phases@", &variants);
	let adapter = include_str!("../../../contracts/builder/adapter.rs")
		.replace("// READ PHASE", &read)
		.replace("// WRITE PHASE", &write);
	(generated, adapter)
}
