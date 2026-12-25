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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
	Number,
	Text,
	Boolean,
	/// One of the texts in `choices`.
	Choice,
	/// Reads a value that is newer than this build. Guild never sends it.
	#[serde(other)]
	#[schemars(skip)]
	Unknown,
}

/// Whether a result without values would be refused.
pub fn requires_values(expected: &[ExpectedValue]) -> bool {
	expected.iter().any(|value| value.required)
}

/// What is wrong with the values in a result. Service and runtimes use the same check. Other names in
/// `output.values` are allowed, and so is a null for a value that is not required.
pub fn wrong_values(expected: &[ExpectedValue], output: Option<&Value>) -> Vec<FieldError> {
	let values = output.and_then(|output| output.get("values"));
	let wrong = |one: &ExpectedValue| {
		let value = values.and_then(|values| values.get(&one.name)).filter(|value| !value.is_null());
		let absent = value.is_none_or(|value| value == "");
		let fits = |value: &Value| match one.kind {
			ValueType::Number => value.is_number(),
			ValueType::Text => value.is_string(),
			ValueType::Boolean => value.is_boolean(),
			ValueType::Choice => value.as_str().is_some_and(|text| one.choices.iter().any(|choice| choice == text)),
			ValueType::Unknown => true,
		};
		let message = match one.kind {
			_ if one.required && absent => "is required",
			_ if value.is_none_or(fits) => return None,
			ValueType::Number => "must be a number",
			ValueType::Text => "must be a text",
			ValueType::Boolean => "must be true or false",
			ValueType::Choice | ValueType::Unknown => "must be one of the `choices`",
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
			let found = wrong_values(&expected, Some(&json!({ "values": values })));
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
