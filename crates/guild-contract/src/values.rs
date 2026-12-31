//! The values that the result of a work item should have, so that a program can read them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::FieldError;

/// What an agent has in `supports` if it returns the values that a work item expects.
pub const EXPECTED_VALUES: &str = "expected_values";

/// One value that the result should have, under its name in `output.values`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExpectedValue {
	/// The key in `output.values`. Each name is there once in a list.
	#[schemars(length(min = 1, max = 64), regex(pattern = "^[A-Za-z0-9_.-]+$"))]
	pub name: String,
	#[serde(rename = "type")]
	pub kind: ValueType,
	/// The texts to choose from. Only for `choice`, which needs at least one.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schemars(length(max = 50), inner(length(min = 1, max = 200)))]
	pub choices: Vec<String>,
	/// Whether Guild refuses a result without it, or with null or an empty text there.
	#[serde(default)]
	pub required: bool,
	/// What it means, for whoever does the work.
	#[serde(default, skip_serializing_if = "String::is_empty")]
	#[schemars(length(max = 500))]
	pub description: String,
}

/// What an expected value is in JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
	Number,
	Text,
	Boolean,
	/// An https address without credentials, spaces or control characters, up to 2048 characters.
	Url,
	/// A full commit id of 40 or 64 lowercase hexadecimal digits.
	Commit,
	/// One of the texts in `choices`.
	Choice,
	/// Keep the name when an older reader writes an item or a template back.
	#[serde(untagged)]
	#[schemars(skip, !untagged)]
	Unknown(String),
}

fn https_address(text: &str) -> bool {
	let Some(rest) = text.strip_prefix("https://") else { return false };
	let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
	!authority.is_empty()
		&& !authority.contains(['@', '\\'])
		&& text.chars().count() <= 2048
		&& !text.contains(|c: char| c.is_whitespace() || c.is_control())
		&& url::Url::parse(text).is_ok()
}

/// A full commit id as it may appear in a work item or its result.
pub fn commit_id(text: &str) -> bool {
	matches!(text.len(), 40 | 64) && text.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

/// Whether a result without values would be refused.
pub fn requires_values(expected: &[ExpectedValue]) -> bool {
	expected.iter().any(|value| value.required)
}

/// What the service refuses in a result. Other names in
/// `output.values` are allowed, and so is a null for a value that is not required.
pub fn wrong_values(expected: &[ExpectedValue], output: Option<&Value>) -> Vec<FieldError> {
	check_values(expected, output, false)
}

/// Rule W21. A runtime leaves the check of newer types to the server.
pub fn wrong_values_for_agent(expected: &[ExpectedValue], output: Option<&Value>) -> Vec<FieldError> {
	check_values(expected, output, true)
}

fn check_values(expected: &[ExpectedValue], output: Option<&Value>, agent: bool) -> Vec<FieldError> {
	let values = output.and_then(|output| output.get("values"));
	let wrong = |one: &ExpectedValue| {
		let value = values.and_then(|values| values.get(&one.name)).filter(|value| !value.is_null());
		let absent = value.is_none_or(|value| value == "");
		let fits = |value: &Value| match one.kind {
			ValueType::Number => value.is_number(),
			ValueType::Text => value.is_string(),
			ValueType::Boolean => value.is_boolean(),
			ValueType::Url => value.as_str().is_some_and(https_address),
			ValueType::Commit => value.as_str().is_some_and(commit_id),
			ValueType::Choice => value.as_str().is_some_and(|text| one.choices.iter().any(|choice| choice == text)),
			ValueType::Unknown(_) => agent,
		};
		let message = match one.kind {
			_ if one.required && absent => "is required",
			_ if value.is_none_or(fits) => return None,
			ValueType::Number => "must be a number",
			ValueType::Text => "must be a text",
			ValueType::Boolean => "must be true or false",
			ValueType::Url => "must be an https address",
			ValueType::Commit => "must be a commit id",
			ValueType::Choice => "must be one of the `choices`",
			ValueType::Unknown(_) => "has an unknown type. Ask a person to change the expected values",
		};
		Some(FieldError { field: format!("/result/output/values/{}", one.name), message: message.into() })
	};
	expected.iter().filter_map(wrong).collect()
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	#[test]
	fn urls_and_commits_are_checked_as_text() {
		let longest = format!("https://a/{}", "é".repeat(2038));
		for (kind, message, good, bad) in [
			(
				"url",
				"must be an https address",
				vec!["https://example.org/path@a".into(), longest.clone()],
				vec![
					"http://example.org",
					"https://",
					"https:///path",
					"https://a@b",
					"https://a:b@c",
					"https://a/\u{a0}",
					"https://a/\u{7f}",
					"https://a/\n",
					&format!("{longest}a"),
				],
			),
			(
				"commit",
				"must be a commit id",
				vec!["0123456789abcdef0123".repeat(2), "b".repeat(64)],
				vec![&"a".repeat(39), &"f".repeat(41), &"g".repeat(40), &"A".repeat(64)],
			),
		] {
			let wrong = |value: Value, required| {
				let expected = json!([{ "name": "x", "type": kind, "required": required }]);
				let expected: Vec<ExpectedValue> = serde_json::from_value(expected).unwrap();
				let errors = wrong_values(&expected, Some(&json!({ "values": { "x": value } })));
				errors.into_iter().map(|error| error.message).collect::<Vec<_>>()
			};
			for text in good {
				assert!(wrong(json!(text), true).is_empty());
			}
			for text in bad {
				assert_eq!(wrong(json!(text), false), [message], "{text:?}");
			}
			assert_eq!(wrong(json!(1), true), [message]);
			assert_eq!(wrong(json!(""), false), [message]);
			assert_eq!(wrong(json!(""), true), ["is required"]);
			assert_eq!(wrong(Value::Null, true), ["is required"]);
			assert!(wrong(Value::Null, false).is_empty());
		}
	}

	#[test]
	fn only_the_server_refuses_a_value_of_an_unknown_type() {
		for kind in ["date", "unknown"] {
			let list = json!([{ "name":"day", "type":kind, "required":true }]);
			let expected: Vec<ExpectedValue> = serde_json::from_value(list.clone()).unwrap();
			assert_eq!(serde_json::to_value(&expected).unwrap(), list);
			let output = json!({"values":{"day":1}});
			assert!(wrong_values_for_agent(&expected, Some(&output)).is_empty());
			assert!(wrong_values(&expected, Some(&output))[0].message.contains("unknown type"));
		}
	}

	#[test]
	fn a_result_is_held_against_the_list() {
		let expected: Vec<ExpectedValue> = serde_json::from_value(json!([
			{ "name": "amount", "type": "number", "required": true },
			{ "name": "why", "type": "text", "required": true },
			{ "name": "paid", "type": "boolean" },
			{ "name": "risk", "type": "choice", "choices": ["low", "high"] },
			{ "name": "when", "type": "date", "required": true },
		]))
		.unwrap();
		let wrong = |values: Value| -> Vec<(String, String)> {
			let found = wrong_values_for_agent(&expected, Some(&json!({ "values": values })));
			found.into_iter().map(|one| (one.field.replace("/result/output/values/", ""), one.message)).collect()
		};
		let says = |all: &[(&str, &str)]| -> Vec<(String, String)> {
			all.iter().map(|(name, what)| ((*name).into(), (*what).into())).collect()
		};
		let good = json!({ "amount": 0, "why": "Late", "paid": false, "risk": "low", "when": "today", "more": [1] });
		assert_eq!(wrong(good), []);
		let few = json!({ "amount": 1.5, "why": "Late", "paid": null, "when": 3 });
		assert_eq!(wrong(few), [], "null is as good as nothing, and a new type is not checked");
		let none = says(&[("amount", "is required"), ("why", "is required"), ("when", "is required")]);
		assert_eq!(wrong(json!({ "amount": null, "why": "" })), none);
		for shape in [json!([1]), json!("amount"), Value::Null] {
			assert_eq!(wrong(shape), none);
		}
		assert_eq!(wrong_values(&expected, None).len(), 3);
		assert_eq!(
			wrong(json!({ "amount": "12", "why": 1, "paid": "yes", "risk": "Low", "when": 1 })),
			says(&[
				("amount", "must be a number"),
				("why", "must be a text"),
				("paid", "must be true or false"),
				("risk", "must be one of the `choices`"),
			])
		);
		assert_eq!(wrong_values(&expected[2..4], Some(&json!({ "branch": "b" }))), []);
	}
}
