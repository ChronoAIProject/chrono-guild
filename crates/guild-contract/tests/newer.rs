//! A client has to read what a later version of v1 sends. This puts something new into every place of every
//! answer and event.
#![cfg(feature = "spec")]

use std::collections::BTreeSet;

use guild_contract::{
	ask::*,
	common::{HIGHEST, Page},
	contracts::{
		BuiltInContract, ChainEntry, ChainKind, Contract, ContractGraph, ContractRun, ContractVersion, Verification,
	},
	erasure::*,
	error::Problem,
	event::*,
	inbox::*,
	openapi,
	org::*,
	runtime::*,
	spec,
	trigger::*,
	usage::*,
	view::*,
	work::*,
};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

const NEW: &str = "new_in_v1_9";

/// Every shape that a value of this schema can have, also with what a later version may add.
struct Shapes<'a> {
	root: &'a Value,
	/// References that are open. A tree ends at the second one.
	open: Vec<&'a str>,
}

impl<'a> Shapes<'a> {
	fn of(&mut self, schema: &'a Value) -> Vec<Value> {
		if let Some(path) = schema["$ref"].as_str() {
			if self.open.contains(&path) {
				return vec![];
			}
			self.open.push(path);
			let shapes = self.of(self.root.pointer(&path[1..]).unwrap());
			self.open.pop();
			return shapes;
		}
		if let Some(value) = schema.get("const") {
			return vec![value.clone()];
		}
		let grows = schema["description"].as_str().is_some_and(|about| about.ends_with("This list can grow in v1."));
		if let Some(values) = schema["enum"].as_array() {
			return values.iter().cloned().chain(grows.then(|| json!(NEW))).collect();
		}
		for key in ["oneOf", "anyOf"] {
			let Some(options) = schema[key].as_array() else { continue };
			let mut shapes: Vec<Value> = options.iter().flat_map(|option| self.of(option)).collect();
			if grows {
				shapes.extend(new_kinds(options));
			}
			if schema["properties"].is_object() {
				let shared = self.object(schema);
				shapes = shapes.iter().flat_map(|shape| shared.iter().map(|all| both(all, shape))).collect();
			}
			return shapes;
		}
		let kinds = match &schema["type"] {
			Value::Array(kinds) => kinds.iter().collect(),
			kind => vec![kind],
		};
		kinds.into_iter().flat_map(|kind| self.plain(schema, kind.as_str())).collect()
	}

	fn plain(&mut self, schema: &'a Value, kind: Option<&str>) -> Vec<Value> {
		match kind {
			Some("null") => vec![Value::Null],
			Some("object") => self.object(schema),
			Some("array") => {
				let items = self.of(&schema["items"]);
				[json!([])].into_iter().chain(items.into_iter().map(|item| json!([item]))).collect()
			}
			// Later versions can raise what the schema names as the highest.
			Some("integer") => vec![schema.get("minimum").cloned().unwrap_or(json!(1)), larger(&schema["maximum"])],
			Some("number") => vec![json!(1.5)],
			Some("boolean") => vec![json!(true), json!(false)],
			Some("string") => text(schema),
			_ => vec![json!({ "any": "value" })],
		}
	}

	/// With only what is required, with everything, and then each field in each of its other shapes.
	fn object(&mut self, schema: &'a Value) -> Vec<Value> {
		let required: Vec<&str> =
			schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
		let fields: Vec<(&String, Vec<Value>)> = schema["properties"]
			.as_object()
			.into_iter()
			.flatten()
			.map(|(name, field)| (name, self.of(field)))
			.collect();
		let all: Map<String, Value> =
			fields.iter().filter_map(|(name, shapes)| Some(((*name).clone(), shapes.last()?.clone()))).collect();
		let mut full = all.clone();
		if schema["additionalProperties"].is_null() {
			full.insert(NEW.into(), json!({ "a": [1] }));
		}
		let few = all.into_iter().filter(|(name, _)| required.contains(&name.as_str())).collect();
		let mut shapes = vec![Value::Object(few), Value::Object(full.clone())];
		for (name, others) in &fields {
			for other in others.iter().rev().skip(1) {
				let mut shape = full.clone();
				shape.insert((*name).clone(), other.clone());
				shapes.push(Value::Object(shape));
			}
		}
		shapes
	}
}

/// A kind that does not exist yet, alone, with an id and with something else.
fn new_kinds(options: &[Value]) -> Vec<Value> {
	let tag = ["type", "kind", "event_type"].into_iter().find(|tag| options[0]["properties"][tag]["const"].is_string());
	let Some(tag) = tag else { return vec![json!(NEW)] };
	vec![json!({ tag: NEW }), json!({ tag: NEW, "id": "new_1" }), json!({ tag: NEW, NEW: [1], "id": { "a": 1 } })]
}

fn both(one: &Value, other: &Value) -> Value {
	let mut all = one.as_object().unwrap().clone();
	all.extend(other.as_object().unwrap().clone());
	Value::Object(all)
}

/// The last number of a type stays the highest, so that a client can use that type.
fn larger(highest: &Value) -> Value {
	let of_a_type = [u8::MAX.into(), u16::MAX.into(), u32::MAX.into(), HIGHEST];
	let highest = highest.as_u64().unwrap_or(HIGHEST);
	json!(if of_a_type.contains(&highest) { highest } else { highest + 1 })
}

fn text(schema: &Value) -> Vec<Value> {
	let one = |text: &str| vec![json!(text)];
	match schema["format"].as_str() {
		Some("date-time") => return vec![json!("2026-12-22T10:00:00Z"), json!("2026-12-22T10:00:00.123456789Z")],
		Some("date") => return one("2026-12-22"),
		Some("uri") => return one("https://example.com/a"),
		_ => {}
	}
	let Some(pattern) = schema["pattern"].as_str() else {
		let longest = schema["maxLength"].as_u64().map_or(1, |longest| longest as usize + 1);
		return vec![json!("x"), json!("x".repeat(longest))];
	};
	if let Some(prefix) = pattern.strip_suffix("_[0-7][0-9a-hjkmnp-tv-z]{25}$") {
		return one(&format!("{}_01kd2yq6v8w3x5z7a9b1c2d3e4", &prefix[1..]));
	}
	match pattern {
		"^[0-9]{19}$" => one("0000000000000000042"),
		"^[A-Z][A-Z0-9]{1,9}$" => one("OPS"),
		"^[0-9a-f]{64}$" => one(&"ab".repeat(32)),
		_ => one("example"),
	}
}

fn read<T: DeserializeOwned>(name: &str, schema: &Value, root: &Value) -> (usize, Vec<String>) {
	let shapes = Shapes { root, open: vec![] }.of(schema);
	let failed = shapes.iter().filter_map(|shape| {
		let error = serde_json::from_value::<T>(shape.clone()).err()?;
		Some(format!("{name}: {error}\n    {shape}"))
	});
	(shapes.len(), failed.collect())
}

#[test]
fn every_history_kind_keeps_its_text() {
	let document = openapi::document();
	let kinds = Shapes { root: &document, open: vec![] }.of(&document["components"]["schemas"]["ChainKind"]);
	assert!(kinds.contains(&json!(NEW)));
	for text in kinds {
		let kind: ChainKind = serde_json::from_value(text.clone()).unwrap();
		assert_eq!(matches!(kind, ChainKind::Unknown(_)), text == NEW);
		assert_eq!(serde_json::to_value(kind).unwrap(), text);
	}
}

#[test]
fn something_new_in_any_place_of_an_answer_can_be_read() {
	let document = openapi::document();
	let (mut names, mut tried, mut failed) = (BTreeSet::new(), 0, vec![]);
	macro_rules! answers {
		($($answer:ty),* $(,)?) => {$({
			let name = <$answer as JsonSchema>::schema_name();
			let path = format!("/components/schemas/{name}");
			let schema = document.pointer(&path).unwrap_or_else(|| panic!("no schema {name}"));
			let (shapes, wrong) = read::<$answer>(&name, schema, &document);
			println!("{shapes:>6} {name}");
			tried += shapes;
			failed.extend(wrong);
			names.insert(name.into_owned());
		})*};
	}
	answers! {
		Agent, Artifact, Ask, Briefing, Comment, Connection, Contract, ContractGraph, ContractRun, ContractVersion,
		CreatedTrigger, Department, Erasure, EventSlice, Firing,
		FoundWorkspaces, Guidance, InboxEntry, InvitationPreview, IssuedSecret, LogPosition, LogSlice, Me, Member,
		MyWorkspaces, NewInvitation, Page<Agent>, Page<Artifact>, Page<Ask>, Page<AuditRecord>, Page<BuiltInContract>,
		Page<ChainEntry>, Page<Comment>, Page<Connection>, Page<Contract>, Page<ContractVersion>,
		Page<Department>, Page<Erasure>, Page<Guidance>, Page<HistoryEntry>, Page<InboxEntry>,
		Page<Invitation>, Page<Member>, Page<PersonRecord>, Page<Project>, Page<Run>, Page<Runtime>,
		Page<StoppedWorkspace>, Page<Trigger>, Page<WorkItem>, PeriodUse, Problem, Project, Readiness, Run, Runtime,
		RuntimeAndSecret, SentGuidance, SpendReported, StoppedWorkspace, Team, Trigger, UsageReport, Verification, WorkItem,
		Workspace, WorkStatsReport, WorkTree,
	}
	let sent = document["paths"].as_object().unwrap().values().flat_map(|path| path.as_object().unwrap().values());
	for content in sent.flat_map(|operation| operation["responses"].as_object().unwrap().values()) {
		for schema in
			content["content"].as_object().into_iter().flatten().filter_map(|(_, of)| of["schema"]["$ref"].as_str())
		{
			let name = schema.rsplit('/').next().unwrap();
			assert!(names.contains(name), "nobody tries {name}");
		}
	}
	println!("{tried} shapes of {} answers", names.len());
	assert!(failed.is_empty(), "{} of {tried} cannot be read:\n{}", failed.len(), failed.join("\n"));
}

#[test]
fn something_new_in_any_place_of_an_event_can_be_read() {
	let (files, mut tried, mut failed) = (spec::files(), 0, vec![]);
	for event in EVENT_TYPES {
		let schema: Value = serde_json::from_str(&files[&format!("events/{}.json", event.name)]).unwrap();
		let (shapes, wrong) = read::<Event>(event.name, &schema, &schema);
		println!("{shapes:>6} {}", event.name);
		tried += shapes;
		failed.extend(wrong);
	}
	println!("{tried} shapes");
	assert!(failed.is_empty(), "{} of {tried} cannot be read:\n{}", failed.len(), failed.join("\n"));
}
