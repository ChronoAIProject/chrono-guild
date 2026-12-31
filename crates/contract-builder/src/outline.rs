//! Only indices, lengths and closed enums enter the generated source.
use std::collections::BTreeSet;

use guild_contract::{common::name_problem, contracts::*, values::ValueType};

use crate::{Result, problem, source::OUTLINE};

// Look only at top-level keys. Both the limits and each state have a
// nested "steps" field, and a display name can also contain a field name.
fn key_offset(json: &str, name: &str) -> Option<usize> {
	let mut rest = json.trim_start().strip_prefix('{')?.trim_start();
	while !rest.starts_with('}') {
		let mut keys = serde_json::Deserializer::from_str(rest).into_iter::<String>();
		if keys.next()?.ok()? == name {
			return Some(json.len() - rest.len());
		}
		rest = rest[keys.byte_offset()..].trim_start().strip_prefix(':')?.trim_start();
		let mut values = serde_json::Deserializer::from_str(rest).into_iter::<serde::de::IgnoredAny>();
		values.next()?.ok()?;
		rest = rest[values.byte_offset()..].trim_start().strip_prefix(',')?.trim_start();
	}
	None
}

pub fn parse(json: &str) -> Result<Outline> {
	let o: Outline = serde_json::from_str(json).map_err(|e| problem(OUTLINE, e.line(), e.column(), e.to_string()))?;
	let invalid = |field: &str, message: &str| {
		let at = key_offset(json, field).unwrap_or(0);
		let mut lines = json[..at].split('\n');
		let column = lines.next_back().unwrap().chars().count() + 1;
		problem(OUTLINE, lines.count() + 1, column, message)
	};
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
	let commands: BTreeSet<_> = o.commands.iter().collect();
	if commands.len() != o.commands.len() || o.commands.iter().any(|s| !key(s, 56)) {
		return Err(invalid("commands", "expected distinct command names"));
	}
	for (i, s) in o.steps.iter().enumerate() {
		let mut outputs = BTreeSet::new();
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
					|| v.kind == ValueType::Unknown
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
	let mut phases = BTreeSet::new();
	for (i, s) in o.states.iter().enumerate() {
		if s.number as usize != i + 1
			|| !phases.insert(phase(s))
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
	if choices > 0 {
		test = format!("({v} matches Val::Choice(c) && 1 <= c <= {choices})");
	}
	if !required && variant != "Hidden" {
		test = format!("({test} || {v} is Hidden)");
	}
	test
}

fn any(cases: Vec<String>) -> String {
	if cases.is_empty() { "false".into() } else { format!("\n    ||| {}", cases.join("\n    ||| ")) }
}

// Only the kit's closed set of phase names can carry data. Give every
// other display name a numeric variant, keeping user text out of Rust.
fn phase(s: &StateOutline) -> String {
	match s.name.as_str() {
		"Planning" | "Building" | "Checking" | "Repairing" | "Deciding" | "Merging" | "Asking" | "Done" | "Stopped" => {
			s.name.clone()
		}
		_ => format!("State{}", s.number),
	}
}

pub fn generate(o: &Outline) -> (String, String) {
	let mut variants = String::new();
	let mut states = Vec::new();
	let mut transitions = Vec::new();
	let mut numbers = String::new();
	let mut read = String::new();
	let mut write = String::new();
	for s in &o.states {
		let name = phase(s);
		let id = s.number;
		let (ty, decode, pattern, encode) = match name.as_str() {
			"Checking" => ("(Gate)", "(self.gate())", "(g)", "gate(&mut v, g);"),
			"Deciding" | "Merging" => ("(OrderNo)", "(OrderNo(self.number()))", "(q)", "v.push(q.0);"),
			_ => ("", "", "", ""),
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
		read.push_str(&format!("            {id} => Phase::{name}{decode},\n"));
		write.push_str(&format!("        Phase::{name}{pattern} => {{ v.push({id}); {encode} }}\n"));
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
		let r = step.role.as_ref().map_or(0, |name| role(o, name));
		declared.push(format!("s.0 == {index} && kind == {kind} && r.0 == {r}"));
		match step.kind {
			StepKind::Work => {
				let mut check = format!("s.0 == {index} && v.len() == {}", step.gives.len());
				for (i, v) in step.gives.iter().enumerate() {
					let variant = match v.kind {
						ValueType::Number => "Number",
						ValueType::Boolean => "Flag",
						ValueType::Text => "Hidden",
						ValueType::Choice => "Choice",
						ValueType::Unknown => unreachable!(),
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
			StepKind::Decide => choices.push(format!("s.0 == {index} && 1 <= c <= {}", step.options.len())),
			StepKind::Review => (),
			StepKind::Unknown => unreachable!(),
		}
	}
	let tables = format!(
		"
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
