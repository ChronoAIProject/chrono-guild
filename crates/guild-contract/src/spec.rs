use std::{collections::BTreeMap, fmt::Write};

use schemars::generate::SchemaSettings;
use serde_json::{Value, json};

use crate::{
	common::WorkspaceLimits,
	error::ErrorCode,
	event::{CORE_EVENTS, EVENT_TYPES, SCHEMA_BASE, envelope},
	lifecycle::{Status, transitions},
	openapi,
	operation::{CORE_OPERATIONS, OPERATIONS, PEOPLE_OPERATIONS},
	signing::Secret,
};

const NOTICE: &str = "<!-- Generated from crates/guild-contract by `cargo run -p guild-contract --features spec --bin spec`. Do not edit. -->";

/// Every generated file, by path relative to `spec/`.
pub fn files() -> BTreeMap<String, String> {
	let mut files = BTreeMap::new();
	files.insert("openapi.json".into(), pretty(&openapi::document()));
	files.insert("signing/vectors.json".into(), pretty(&signing_vectors()));
	files.insert("reference/errors.md".into(), errors());
	files.insert("reference/events.md".into(), events());
	files.insert("reference/state-machine.md".into(), state_machine());
	files.insert("reference/limits.md".into(), limits());
	files.insert("reference/core.md".into(), core());
	files.insert("reference/people.md".into(), people());
	for event in EVENT_TYPES {
		let mut generator = SchemaSettings::draft2020_12().into_generator();
		let mut schema = envelope(event, &mut generator).to_value();
		schema["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
		schema["$id"] = json!(format!("{SCHEMA_BASE}/{}.json", event.name));
		schema["$defs"] = Value::Object(generator.take_definitions(true));
		files.insert(format!("events/{}.json", event.name), pretty(&schema));
	}
	files
}

fn pretty(value: &Value) -> String {
	let mut text = serde_json::to_string_pretty(value).expect("a JSON value always serializes");
	text.push('\n');
	text
}

fn wire<T: serde::Serialize>(value: T) -> String {
	serde_json::to_value(value)
		.ok()
		.and_then(|v| v.as_str().map(str::to_owned))
		.expect("the enum serializes to a string")
}

fn errors() -> String {
	let mut text = format!(
		"{NOTICE}\n\n# Errors\n\nEvery failure is an RFC 9457 problem document with the media type `application/problem+json`. Branch on `code`. `title` and `detail` are for people and can change.\n\n| `code` | Status | Meaning | Retry |\n| --- | --- | --- | --- |\n"
	);
	for code in ErrorCode::ALL {
		writeln!(text, "| `{}` | {} | {} | {} |", code.as_str(), code.status(), code.meaning(), code.retry()).unwrap();
	}
	text
}

fn events() -> String {
	let mut text = format!("{NOTICE}\n\n# Event types\n\n| `type` | Sent when | Schema |\n| --- | --- | --- |\n");
	for event in EVENT_TYPES {
		writeln!(text, "| `{0}` | {1} | [{0}.json](../events/{0}.json) |", event.name, event.when).unwrap();
	}
	text
}

const CORE_ALONE: &str = "\n## A service that has core only

The first releases serve core alone. They behave as the full service does, with these differences.

- `createRuntime` refuses `stream` with `invalid_request`. Core delivers by push.
- `createWorkItem` refuses `department_id`, `project_id`, any `review` other than `none`, and a department as assignee, with `invalid_request`.
- Limits, attempts, returns and waits work as [Coordination](../coordination.md) says. When Guild stops, the work item is `waiting` for a `decision`, and `waiting_for` holds the ask's id. Read it with `getAsk` and answer it with `answerAsk`.
- There is no inbox. `work_item.moved` with `waiting_for` set to `decision` is the signal that a person is needed.

## Core events
";

fn core() -> String {
	let mut text = format!(
		"{NOTICE}\n\n# Core set\n\nThe smallest set that lets a product take work, keep it, finish it and stop when it loses it. Core has {} of {} operations and {} of {} event types. In `openapi.json` each core operation has `x-core` set to true.\n\n| Operation | Does | Rules and who may call |\n| --- | --- | --- |\n",
		CORE_OPERATIONS.len(),
		OPERATIONS.len(),
		CORE_EVENTS.len(),
		EVENT_TYPES.len(),
	);
	for operation in OPERATIONS.iter().filter(|o| CORE_OPERATIONS.contains(&o.id)) {
		writeln!(text, "| `{}` | {} | {} |", operation.id, operation.summary, openapi::prose(operation)).unwrap();
	}
	text.push_str(CORE_ALONE);
	text.push_str("\n| Event | Sent when |\n| --- | --- |\n");
	for event in EVENT_TYPES.iter().filter(|e| CORE_EVENTS.contains(&e.name)) {
		writeln!(text, "| `{}` | {} |", event.name, event.when).unwrap();
	}
	text
}

fn people() -> String {
	let mut text = format!(
		"{NOTICE}\n\n# Set for people\n\nWhat a product needs that shows Guild to people, beyond the [core set](core.md). It has {} operations, and [Versioning](../versioning.md#what-you-can-rely-on) promises the same for them as for core. In `openapi.json` each has `x-people` set to true. [Products that people use](../../docs/products-for-people.md) shows how to call them.\n\n| Operation | Does | Rules and who may call |\n| --- | --- | --- |\n",
		PEOPLE_OPERATIONS.len(),
	);
	for operation in OPERATIONS.iter().filter(|o| PEOPLE_OPERATIONS.contains(&o.id)) {
		writeln!(text, "| `{}` | {} | {} |", operation.id, operation.summary, openapi::prose(operation)).unwrap();
	}
	text
}

fn limits() -> String {
	let schema = schemars::schema_for!(WorkspaceLimits).to_value();
	let defaults = serde_json::to_value(WorkspaceLimits::DEFAULTS).expect("limits serialize");
	let mut text = format!(
		"{NOTICE}\n\n# Coordination limits\n\nA workspace uses the default for each limit it does not set.\n\n| Limit | What it counts | Default | Highest |\n| --- | --- | --- | --- |\n"
	);
	for (name, field) in schema["properties"].as_object().expect("limits has fields") {
		let about = field["description"].as_str().expect("every limit is described").replace('\n', " ");
		let highest = field.get("maximum").map_or_else(|| "None".into(), Value::to_string);
		writeln!(text, "| `{name}` | {about} | {} | {highest} |", defaults[name]).unwrap();
	}
	text
}

fn state_machine() -> String {
	let mut text = format!(
		"{NOTICE}\n\n# Work item states\n\n```mermaid\nstateDiagram-v2\n\t[*] --> backlog: created with start false\n\t[*] --> queued: created\n"
	);
	for t in transitions() {
		writeln!(text, "\t{} --> {}: {}", wire(t.from), wire(t.to), wire(t.cause)).unwrap();
	}
	for status in Status::ALL.into_iter().filter(|s| s.is_terminal()) {
		writeln!(text, "\t{} --> [*]", wire(status)).unwrap();
	}
	text.push_str("```\n\nA move that is not in this table answers `invalid_state`.\n\n| From | Cause | To | Who |\n| --- | --- | --- | --- |\n");
	for t in transitions() {
		writeln!(text, "| `{}` | `{}` | `{}` | {} |", wire(t.from), wire(t.cause), wire(t.to), t.by).unwrap();
	}
	text.push_str(
		"\n## A2A 1.0 states\n\n| Status | A2A `TaskState` | When waiting for authorization |\n| --- | --- | --- |\n",
	);
	for status in Status::ALL {
		let auth = if status == Status::Waiting { format!("`{}`", status.a2a(true)) } else { String::from("Same") };
		writeln!(text, "| `{}` | `{}` | {auth} |", wire(status), status.a2a(false)).unwrap();
	}
	text
}

/// Public test keys. They are published in `spec/signing/vectors.json`.
const TEST_SECRETS: [&str; 2] =
	["whsec_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=", "whsec_Hx4dHBsaGRgXFhUUExIREA8ODQwLCgkIBwYFBAMCAQA="];

fn signing_vectors() -> Value {
	let [current, previous] = TEST_SECRETS;
	let id = "dlv_01kd2yq6v8w3x5z7a9b1c2d3e4";
	let at = 1_797_940_800_i64;
	let body = r#"[{"specversion":"1.0","id":"evt_01kd2yq6v8w3x5z7a9b1c2d3e5"}]"#;
	let unicode = r#"[{"note":"部門 é 🚀"}]"#;
	let sign = |secret: &str, id: &str, at: i64, body: &str| {
		Secret::parse(secret).expect("the test secret is valid").sign(id, at, body.as_bytes())
	};
	let good = sign(current, id, at, body);
	let case = |name: &str,
	            secrets: Vec<&str>,
	            id: &str,
	            timestamp: &str,
	            signature: &str,
	            body: &str,
	            now: i64,
	            result: &str| {
		json!({
			"name": name, "secrets": secrets, "webhook_id": id, "webhook_timestamp": timestamp,
			"webhook_signature": signature, "body": body, "now": now, "result": result,
		})
	};
	let time = at.to_string();
	let two = format!("{} {good}", sign(previous, id, at, body));
	let foreign = format!("v2a,AAAA {good}");
	json!({
		"description": "Verify each case with every listed secret at time `now`. `result` is `valid` or the reason to refuse. These secrets are public test values.",
		"cases": [
			case("one signature", vec![current], id, &time, &good, body, at, "valid"),
			case("text outside ASCII is signed as UTF-8 bytes", vec![current], id, &time, &sign(current, id, at, unicode), unicode, at, "valid"),
			case("rotation: the receiver still has the old secret", vec![previous], id, &time, &two, body, at, "valid"),
			case("rotation: the receiver has the new secret", vec![current], id, &time, &two, body, at, "valid"),
			case("an unknown signature version is skipped", vec![current], id, &time, &foreign, body, at, "valid"),
			case("exactly five minutes old", vec![current], id, &time, &good, body, at + 300, "valid"),
			case("one second too old", vec![current], id, &time, &good, body, at + 301, "outside_tolerance"),
			case("one second too far ahead", vec![current], id, &time, &good, body, at - 301, "outside_tolerance"),
			case("the body changed by one space", vec![current], id, &time, &good, &format!("{body} "), at, "no_match"),
			case("the id changed", vec![current], "dlv_01kd2yq6v8w3x5z7a9b1c2d3e6", &time, &good, body, at, "no_match"),
			case("the timestamp changed", vec![current], id, &(at + 1).to_string(), &good, body, at, "no_match"),
			case("another secret", vec![previous], id, &time, &good, body, at, "no_match"),
			case("the timestamp is not a whole number", vec![current], id, "1797940800.5", &good, body, at, "malformed_timestamp"),
		],
	})
}
