//! What a request may write into a name, a title, a label or an address.

use std::collections::BTreeSet;

use guild_contract::common::{ResourceRef, name_problem};

use crate::fault::Fault;

/// A browser that opens one of these runs a program or shows a page that somebody wrote into the address.
const RUNS_A_PROGRAM: [&str; 4] = ["javascript", "data", "vbscript", "blob"];

/// Checks the texts of a request. Something that is stored already may stay as it is, also if it is older than one
/// of these rules.
#[derive(Default)]
pub struct Clean<'a>(BTreeSet<&'a str>);

impl<'a> Clean<'a> {
	pub fn keeps(mut self, texts: impl IntoIterator<Item = &'a String>) -> Self {
		self.0.extend(texts.into_iter().map(String::as_str));
		self
	}

	pub fn keeps_resources(self, resources: &'a [ResourceRef]) -> Self {
		self.keeps(resources.iter().flat_map(|resource| [&resource.name, &resource.uri]))
	}

	pub fn name(&self, field: &str, name: &str) -> Result<(), Fault> {
		match name_problem(name) {
			Some(problem) if !self.0.contains(name) => Err(Fault::field(field, problem)),
			_ => Ok(()),
		}
	}

	pub fn labels(&self, labels: &[String]) -> Result<(), Fault> {
		labels.iter().enumerate().try_for_each(|(i, label)| self.name(&format!("/labels/{i}"), label))
	}

	/// The url library makes the scheme lowercase and drops blanks and control characters in front of it, as a
	/// browser does.
	pub fn address(&self, field: &str, address: &str) -> Result<(), Fault> {
		let url = parsed(field, address)?;
		if RUNS_A_PROGRAM.contains(&url.scheme()) && !self.0.contains(address) {
			return Err(Fault::field(field, format!("must not begin with `{}:`", url.scheme())));
		}
		Ok(())
	}

	pub fn resources(&self, resources: &[ResourceRef]) -> Result<(), Fault> {
		for (i, resource) in resources.iter().enumerate() {
			self.name(&format!("/resources/{i}/name"), &resource.name)?;
			self.address(&format!("/resources/{i}/uri"), &resource.uri)?;
		}
		Ok(())
	}
}

fn parsed(field: &str, address: &str) -> Result<url::Url, Fault> {
	match url::Url::parse(address) {
		Ok(url) if url.username().is_empty() && url.password().is_none() => Ok(url),
		Ok(_) => Err(Fault::field(field, "must not contain credentials")),
		Err(_) => Err(Fault::field(field, "is not a URI")),
	}
}

/// A page where a person signs in. Only their own machine may have one without TLS.
pub fn sign_in_page(field: &str, address: &str) -> Result<(), Fault> {
	let url = parsed(field, address)?;
	match (url.scheme(), url.host_str()) {
		("https", _) | ("http", Some("localhost" | "127.0.0.1" | "[::1]")) => Ok(()),
		_ => Err(Fault::field(field, "must begin with `https://`, or with `http://` for this machine")),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_address_runs_no_program() {
		let clean = Clean::default();
		for good in
			["https://example.com/a", "http://example.com", "urn:uuid:6e8bc430-9c3a", "s3://bucket/key", "git:x"]
		{
			assert!(clean.address("/uri", good).is_ok(), "{good}");
		}
		for bad in [
			"javascript:alert(1)",
			"JavaScript:alert(1)",
			" \t\njavascript:alert(1)",
			"\u{1}javascript:alert(1)",
			"java\nscript:alert(1)",
			"data:text/html,x",
			"DATA:text/html,x",
			"vbscript:x",
			"blob:https://example.com/x",
			"\u{a0}javascript:alert(1)",
			"no scheme",
			"https://user:word@example.com",
		] {
			assert!(clean.address("/uri", bad).is_err(), "{bad:?}");
		}
		let stored = "data:text/plain,x".to_owned();
		assert!(Clean::default().keeps([&stored]).address("/uri", &stored).is_ok());
	}

	#[test]
	fn a_name_that_nyxid_says_is_kept_as_one_line() {
		let kept = |said| crate::auth::display_name(said);
		assert_eq!(kept("  Ann\nLee\u{2028}X\t").as_deref(), Some("Ann Lee X"));
		assert_eq!(kept(" \u{200b}\n"), None);
	}

	#[test]
	fn a_person_signs_in_with_tls_or_on_their_own_machine() {
		for good in [
			"https://example.com/sign-in",
			"HTTPS://example.com",
			"http://localhost:8080/x",
			"http://127.0.0.1:1",
			"http://[::1]:8080/x",
		] {
			assert!(sign_in_page("/url", good).is_ok(), "{good}");
		}
		for bad in [
			"http://example.com",
			"http://localhost.example.com",
			"http://127.0.0.1.example.com",
			"http://user@localhost",
			"ftp://localhost",
			"urn:uuid:6e8bc430",
			"javascript:alert(1)",
			"app://callback",
		] {
			assert!(sign_in_page("/url", bad).is_err(), "{bad}");
		}
	}
}
