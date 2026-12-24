//! Takes secrets out of everything that leaves this machine. Rule W13.

use std::sync::{LazyLock, RwLock};

use serde_json::Value;

const GONE: &str = "[removed]";
/// Shorter values are too likely to be ordinary words.
const SHORTEST: usize = 8;

/// Values that this process knows to be secret.
static KNOWN: LazyLock<RwLock<Vec<String>>> = LazyLock::new(|| {
	let named = |name: &str| {
		let name = name.to_uppercase();
		["TOKEN", "SECRET", "PASSWORD", "PASSWD", "API_KEY", "ACCESS_KEY", "PRIVATE_KEY", "CREDENTIAL"]
			.iter()
			.any(|part| name.contains(part))
	};
	let values =
		std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
	let values = values.filter(|(name, value)| named(name) && value.len() >= SHORTEST);
	RwLock::new(values.map(|(_, value)| value).collect())
});

/// How secrets of common services begin. What follows must be long enough to be one.
const BEGINNINGS: &[(&str, usize)] = &[
	("sk-", 16),
	("sk_live_", 16),
	("ghp_", 20),
	("gho_", 20),
	("ghs_", 20),
	("ghu_", 20),
	("github_pat_", 20),
	("glpat-", 16),
	("xoxb-", 16),
	("xoxp-", 16),
	("AKIA", 16),
	("ASIA", 16),
	("AIza", 30),
	("whsec_", 16),
	("eyJ", 40),
	("nyxid_", 16),
	("Bearer ", 12),
];

pub fn remember(secret: &str) {
	let mut known = KNOWN.write().expect("nobody panics while it is held");
	if secret.len() >= SHORTEST && !known.iter().any(|value| value == secret) {
		known.push(secret.into());
	}
}

pub fn remove(text: &str) -> String {
	let mut text = text.to_owned();
	for secret in KNOWN.read().expect("nobody panics while it is held").iter() {
		if text.contains(secret.as_str()) {
			text = text.replace(secret.as_str(), GONE);
		}
	}
	for (beginning, least) in BEGINNINGS {
		text = without(&text, beginning, *least);
	}
	private_keys(&passwords(&text))
}

/// From every text and every name in it. A number can be a secret too.
pub fn remove_from(value: Value) -> Value {
	match value {
		Value::String(text) => remove(&text).into(),
		Value::Array(parts) => parts.into_iter().map(remove_from).collect(),
		Value::Object(fields) => fields
			.into_iter()
			.map(|(name, part)| (remove(&name), remove_from(part)))
			.collect::<serde_json::Map<_, _>>()
			.into(),
		Value::Number(number) if remove(&number.to_string()) == GONE => GONE.into(),
		other => other,
	}
}

fn part_of_secret(c: char) -> bool {
	c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+' | '=')
}

fn without(text: &str, beginning: &str, least: usize) -> String {
	let mut out = String::with_capacity(text.len());
	let mut rest = text;
	while let Some(at) = rest.find(beginning) {
		let (before, from) = rest.split_at(at);
		out.push_str(before);
		let tail = &from[beginning.len()..];
		let long = tail.find(|c| !part_of_secret(c)).unwrap_or(tail.len());
		let inside_word = before.chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric());
		if long >= least && !inside_word {
			out.push_str(GONE);
		} else {
			out.push_str(&from[..beginning.len() + long]);
		}
		rest = &tail[long..];
	}
	out + rest
}

/// The password in `scheme://user:password@host`.
fn passwords(text: &str) -> String {
	let mut out = String::with_capacity(text.len());
	let mut rest = text;
	while let Some(at) = rest.find("://") {
		let (before, from) = rest.split_at(at + 3);
		out.push_str(before);
		let host =
			from.find(|c: char| c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '<' | '>')).unwrap_or(from.len());
		match (from[..host].find(':'), from[..host].rfind('@')) {
			(Some(colon), Some(sign)) if colon < sign => {
				out.push_str(&from[..=colon]);
				out.push_str(GONE);
				rest = &from[sign..];
			}
			_ => rest = from,
		}
	}
	out + rest
}

fn private_keys(text: &str) -> String {
	const BEGIN: &str = "-----BEGIN ";
	const END: &str = "-----END ";
	let mut out = String::with_capacity(text.len());
	let mut rest = text;
	while let Some(at) = rest.find(BEGIN) {
		let (before, from) = rest.split_at(at);
		out.push_str(before);
		let title = from.lines().next().unwrap_or_default();
		if !title.contains("PRIVATE KEY") {
			out.push_str(BEGIN);
			rest = &from[BEGIN.len()..];
			continue;
		}
		out.push_str(GONE);
		// A key whose end is missing goes up to the end of the text.
		rest = from.find(END).map_or("", |end| {
			let last = &from[end + END.len()..];
			last.find("-----").map_or("", |dashes| &last[dashes + 5..])
		});
	}
	out + rest
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	#[test]
	fn secrets_do_not_leave() {
		remember("a-secret-of-this-process");
		// The marks keep scanners from taking the samples for real secrets.
		for (text, left) in [
			("say a-secret-of-this-process twice", "say [removed] twice"),
			("key=ghp~_0123456789abcdefghijABCDEFGHIJ;", "key=[removed];"),
			("Authorization: Bearer abcdefghijklmnop", "Authorization: [removed]"),
			("mongodb://guild:pass@word@db.example/x", "mongodb://guild:[removed]@db.example/x"),
			("a -----BEGIN RSA PRIVATE~ KEY-----\nabc\n-----END RSA PRIVATE KEY----- b", "a [removed] b"),
			("-----BEGIN PRIVATE~ KEY-----\nabc", "[removed]"),
		] {
			assert_eq!(remove(&text.replace('~', "")), left);
		}
	}

	#[test]
	fn secrets_do_not_leave_in_values() {
		remember("another-secret-here");
		remember("9876543210");
		let given = json!({
			"a": ["another-secret-here", { "another-secret-here": "x another-secret-here y" }],
			"b": 9_876_543_210_u64,
			"c": [4, 0.5, true, null, "text"],
		});
		let left = json!({
			"a": ["[removed]", { "[removed]": "x [removed] y" }],
			"b": "[removed]",
			"c": [4, 0.5, true, null, "text"],
		});
		assert_eq!(remove_from(given), left);
	}

	#[test]
	fn other_text_stays() {
		for text in [
			"the task-force asked for sk-short",
			"see https://example.com:8080/a@b and ünïcödé ://",
			"-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----",
			"a://b:c",
		] {
			assert_eq!(remove(text), text);
		}
	}
}
