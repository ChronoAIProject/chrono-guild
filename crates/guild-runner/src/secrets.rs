//! Takes secrets out of everything that leaves this machine. Rule W13.

use std::{
	borrow::Cow,
	collections::{BTreeSet, VecDeque},
	ffi::{OsStr, OsString},
	path::Path,
	sync::{LazyLock, RwLock},
};

use serde_json::Value;

const GONE: &str = "[removed]";
/// Shorter values are too likely to be ordinary words.
const SHORTEST: usize = 8;

/// Tokens that this process got or made. It gets new ones for as long as it runs. No run of an agent lasts
/// for so many of them, so what is dropped opens nothing any more.
static NEWEST: RwLock<VecDeque<String>> = RwLock::new(VecDeque::new());
const NEWEST_KEPT: usize = 1000;

/// Secrets in the environment.
static KNOWN: LazyLock<Vec<String>> = LazyLock::new(|| {
	let named = |name: &str| {
		let name = name.to_uppercase();
		["TOKEN", "SECRET", "PASSWORD", "PASSWD", "API_KEY", "ACCESS_KEY", "PRIVATE_KEY", "CREDENTIAL"]
			.iter()
			.any(|part| name.contains(part))
	};
	let values =
		std::env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)));
	let values = values.filter(|(name, value)| named(name) && value.len() >= SHORTEST);
	values.map(|(_, value)| value).collect()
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

/// A token command can read a variable with any name. Keep its name even after the token rotates.
static PRIVATE: RwLock<BTreeSet<OsString>> = RwLock::new(BTreeSet::new());

pub fn remember(secret: &str) {
	if !secret.is_empty() {
		let mut private = PRIVATE.write().expect("nobody panics while it is held");
		for (name, value) in std::env::vars_os() {
			let bytes = value.as_encoded_bytes();
			if bytes == secret.as_bytes()
				|| (secret.len() >= SHORTEST && bytes.windows(secret.len()).any(|part| part == secret.as_bytes()))
			{
				private.insert(name);
			}
		}
	}
	let mut newest = NEWEST.write().expect("nobody panics while it is held");
	if secret.len() >= SHORTEST && !newest.iter().any(|value| value == secret) {
		newest.push_back(secret.into());
		if newest.len() > NEWEST_KEPT {
			newest.pop_front();
		}
	}
}

/// A check must not inherit the runner key or a path to the settings, including a link to the file.
pub fn private_variable(name: &OsStr, value: &OsStr, settings: &Path, folder: &Path) -> bool {
	use std::os::unix::fs::MetadataExt;

	if PRIVATE.read().expect("nobody panics while it is held").contains(name) {
		return true;
	}
	let path = Path::new(value);
	let same = |path: &Path| {
		path == settings
			|| std::fs::metadata(path).is_ok_and(|file| {
				file.is_file()
					&& std::fs::metadata(settings)
						.is_ok_and(|ours| (ours.dev(), ours.ino()) == (file.dev(), file.ino()))
			})
	};
	same(path) || (path.is_relative() && same(&folder.join(path)))
}

pub fn remove(text: &str) -> String {
	private_keys(&without_values(text, false), &mut false)
}

fn without_values(text: &str, lines: bool) -> String {
	let mut text = text.to_owned();
	let newest = NEWEST.read().expect("nobody panics while it is held");
	for secret in KNOWN.iter().chain(newest.iter()) {
		if lines && secret.contains('\n') {
			for part in secret.lines().map(normalized).filter(|line| line.trim().len() >= SHORTEST) {
				text = text.replace(part.as_ref(), GONE);
			}
			continue;
		}
		let secret = if lines { normalized(secret) } else { Cow::Borrowed(secret.as_str()) };
		if (!lines || !secret.trim().is_empty()) && text.contains(secret.as_ref()) {
			text = text.replace(secret.as_ref(), GONE);
		}
	}
	drop(newest);
	for (beginning, least) in BEGINNINGS {
		text = without(&text, beginning, *least);
	}
	passwords(&text)
}

#[derive(Default)]
pub struct ErrorText {
	inside_key: bool,
}

impl ErrorText {
	pub fn clean(&mut self, text: &str) -> String {
		let text = private_keys(&normalized(text), &mut self.inside_key);
		without_values(&text, true).trim().to_owned()
	}
}

fn normalized(text: &str) -> Cow<'_, str> {
	let control = |c: char| c != '\n' && c.is_control();
	if !text.contains(control) {
		return Cow::Borrowed(text);
	}
	let mut text = text.replace(['\r', '\t'], " ");
	text.retain(|c| !control(c));
	Cow::Owned(text)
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

fn private_keys(text: &str, inside: &mut bool) -> String {
	const BEGIN: &str = "-----BEGIN ";
	const END: &str = "-----END ";
	let mut out = String::with_capacity(text.len());
	let mut rest = text;
	loop {
		if *inside {
			let Some((_, after)) = rest.split_once(END).and_then(|(_, title)| title.split_once("-----")) else {
				return out;
			};
			*inside = false;
			rest = after;
		}
		let Some(at) = rest.find(BEGIN) else { return out + rest };
		let (before, from) = rest.split_at(at);
		out.push_str(before);
		let title = from.lines().next().unwrap_or_default();
		if !title.contains("PRIVATE KEY") {
			out.push_str(BEGIN);
			rest = &from[BEGIN.len()..];
			continue;
		}
		out.push_str(GONE);
		*inside = true;
		rest = from;
	}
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
