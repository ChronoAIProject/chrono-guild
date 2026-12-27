//! What a message of GitHub means for a trigger. It reads only what this needs, and hands on even less.

use guild_contract::{
	common::{ResourceRef, Timestamp},
	trigger::*,
};
use serde::{Deserialize, de::DeserializeOwned};

use crate::{docs::FIRING_MS, fault::Fault, texts::Clean};

/// In bytes of JSON, so that the whole `input` always fits.
const LONGEST_BODY: usize = 32 * 1024;
const MOST_LABELS: usize = 100;
const LONGEST_TITLE: usize = 200;

pub enum Wish {
	Work {
		issue: Box<GithubIssue>,
		/// New work starts at once, and does not only wait in the backlog.
		starts: bool,
		/// A person has just asked for it with the label, so work that waits in the backlog starts too.
		asked: bool,
	},
	/// Nobody has to begin with it any more.
	Closed { repository: String, number: u64 },
}

#[derive(Deserialize)]
struct Head {
	action: Option<String>,
	repository: Option<Repository>,
}

#[derive(Deserialize)]
struct Repository {
	full_name: String,
}

#[derive(Deserialize)]
struct Message {
	issue: Issue,
	label: Option<Label>,
	sender: Option<User>,
}

#[derive(Deserialize)]
struct Issue {
	number: u64,
	title: String,
	body: Option<String>,
	user: Option<User>,
	#[serde(default)]
	author_association: String,
	#[serde(default)]
	state: String,
	#[serde(default)]
	labels: Vec<Label>,
	updated_at: Timestamp,
}

#[derive(Deserialize)]
struct Label {
	name: String,
}

#[derive(Deserialize)]
struct User {
	id: u64,
	login: String,
	#[serde(default, rename = "type")]
	kind: String,
}

pub fn check(source: &GithubIssues) -> Result<(), Fault> {
	match &source.label {
		Some(label) => Clean::default().name("/source/label", label),
		None if source.events.contains(&GithubEvent::IssueLabeled) => {
			Err(Fault::field("/source/label", "is needed for `issue_labeled`"))
		}
		None => Ok(()),
	}
}

/// `event` is what the header says, and GitHub does not sign it. So the body has to fit it.
pub fn read(source: &GithubIssues, event: &str, body: &[u8], now_ms: i64) -> Result<Result<Wish, LeftOut>, Fault> {
	let head: Head = parse(body)?;
	let repository = head.repository.map(|repository| repository.full_name);
	let ours = repository.as_ref().is_none_or(|name| name.eq_ignore_ascii_case(&source.repository));
	let (Some(repository), true) = (repository, ours) else {
		// A webhook of a whole organization names no repository when GitHub tries it.
		return Ok(Err(if ours && event == "ping" { LeftOut::Ping } else { LeftOut::Repository }));
	};
	if event == "ping" {
		return Ok(Err(LeftOut::Ping));
	}
	let happened = match head.action.as_deref() {
		_ if event != "issues" => return Ok(Err(LeftOut::Event)),
		Some("opened") => Some(GithubEvent::IssueOpened),
		Some("reopened") => Some(GithubEvent::IssueReopened),
		Some("labeled") => Some(GithubEvent::IssueLabeled),
		Some("closed") => None,
		_ => return Ok(Err(LeftOut::Event)),
	};
	if happened.is_some_and(|happened| !source.events.contains(&happened)) {
		return Ok(Err(LeftOut::Event));
	}
	let Message { issue, label, sender } = parse(body)?;
	// Someone can put the label on an issue long after it was closed.
	if happened.is_some() && issue.state == "closed" {
		return Ok(Err(LeftOut::Event));
	}
	// Guild knows a repeat only for this long.
	if now_ms - issue.updated_at.0.as_millisecond() >= FIRING_MS {
		return Ok(Err(LeftOut::TooOld));
	}
	let Some(happened) = happened else { return Ok(Ok(Wish::Closed { repository, number: issue.number })) };
	if let Some(wanted) = &source.label {
		let is_it = |label: &Label| label.name.to_lowercase() == wanted.to_lowercase();
		let got_it = happened != GithubEvent::IssueLabeled || label.as_ref().is_some_and(is_it);
		if !got_it || !issue.labels.iter().any(is_it) {
			return Ok(Err(LeftOut::Label));
		}
	}
	let trusted = source.authors.iter().any(|author| said(*author) == issue.author_association);
	// A form can put labels on the issue of a stranger, and then its author is the sender.
	let another = |sender: &User| issue.user.as_ref().is_none_or(|author| author.id != sender.id);
	let person = sender.filter(|sender| sender.kind == "User").is_some_and(|sender| trusted || another(&sender));
	let asked = happened == GithubEvent::IssueLabeled && person;
	if !trusted && !asked && source.others != GithubOthers::List {
		return Ok(Err(LeftOut::Author));
	}
	Ok(Ok(Wish::Work { issue: Box::new(kept(issue, repository, happened)), starts: trusted || asked, asked }))
}

/// Its errors never repeat what stands in the message.
fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, Fault> {
	serde_json::from_slice(body).map_err(|error| match body.starts_with(b"payload=") {
		true => {
			Fault::field("", "This is a form. Choose the content type `application/json` for this webhook at GitHub")
		}
		false => Fault::field(
			"",
			format!(
				"This is no message of GitHub that Guild can read, at line {} column {}",
				error.line(),
				error.column()
			),
		),
	})
}

fn said(author: GithubAuthor) -> &'static str {
	match author {
		GithubAuthor::Owner => "OWNER",
		GithubAuthor::Member => "MEMBER",
		GithubAuthor::Collaborator => "COLLABORATOR",
		GithubAuthor::Unknown => "a word that GitHub never sends",
	}
}

fn kept(issue: Issue, repository: String, event: GithubEvent) -> GithubIssue {
	let whole = issue.body.unwrap_or_default();
	let body = beginning(&whole);
	GithubIssue {
		address: format!("https://github.com/{repository}/issues/{}", issue.number),
		repository,
		number: issue.number,
		title: issue.title,
		body_cut: body.len() < whole.len(),
		body: body.to_owned(),
		author: issue.user.map(|user| user.login),
		association: issue.author_association.to_lowercase(),
		labels: issue.labels.into_iter().take(MOST_LABELS).map(|label| label.name).collect(),
		event,
	}
}

fn beginning(text: &str) -> &str {
	let mut left = LONGEST_BODY;
	for (at, letter) in text.char_indices() {
		let size = match letter {
			'"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
			'\0'..='\u{1f}' => 6,
			_ => letter.len_utf8(),
		};
		if size > left {
			return &text[..at];
		}
		left -= size;
	}
	text
}

/// Only the number comes from the message, so nobody at GitHub chooses what people read in their lists.
pub fn title(template: &str, number: u64) -> String {
	let number = format!(" #{number}");
	template.chars().take(LONGEST_TITLE - number.len()).collect::<String>() + &number
}

pub fn link(issue: &GithubIssue) -> ResourceRef {
	ResourceRef {
		kind: "github_issue".into(),
		name: format!("{}#{}", issue.repository, issue.number),
		uri: issue.address.clone(),
		version: None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use serde_json::{Value, json};

	const NOW: &str = "2026-12-27T12:00:00Z";

	fn source() -> GithubIssues {
		GithubIssues {
			repository: "acme/website".into(),
			events: vec![GithubEvent::IssueOpened, GithubEvent::IssueReopened, GithubEvent::IssueLabeled],
			label: Some("agent".into()),
			authors: GithubAuthor::trusted(),
			others: GithubOthers::List,
		}
	}

	/// The person 1 wrote the issue, and this one sends the message.
	fn message(action: &str, association: &str, sender: (u64, &str)) -> Value {
		json!({
			"action": action,
			"issue": {
				"number": 7, "title": "It is slow", "body": "Since today", "author_association": association,
				"state": "open", "user": { "id": 1, "login": "ann", "type": "User" },
				"labels": [{ "name": "bug" }, { "name": "Agent" }],
				"updated_at": NOW,
			},
			"label": { "name": "Agent" },
			"sender": { "id": sender.0, "login": "someone", "type": sender.1 },
			"repository": { "full_name": "Acme/Website" },
		})
	}

	fn at(hours: i64) -> i64 {
		NOW.parse::<jiff::Timestamp>().unwrap().as_millisecond() + hours * 3_600_000
	}

	/// What becomes of it: whether it starts, and whether it also starts what waits.
	fn decide(source: &GithubIssues, message: &Value) -> Result<(bool, bool), LeftOut> {
		match read(source, "issues", message.to_string().as_bytes(), at(0)).unwrap()? {
			Wish::Work { starts, asked, .. } => Ok((starts, asked)),
			Wish::Closed { .. } => panic!("it is not closed"),
		}
	}

	#[test]
	fn a_stranger_starts_nothing() {
		let (author, other, bot) = ((1, "User"), (2, "User"), (3, "Bot"));
		for association in ["NONE", "CONTRIBUTOR", "FIRST_TIME_CONTRIBUTOR", "FIRST_TIMER", "MANNEQUIN", "", "owner"] {
			for (action, sender, starts) in [
				("opened", author, false),
				("reopened", author, false),
				// Someone who may reopen it has not said that it shall be worked on.
				("reopened", other, false),
				// An issue form put the label on it.
				("labeled", author, false),
				("labeled", bot, false),
				("labeled", other, true),
			] {
				let message = message(action, association, sender);
				assert_eq!(decide(&source(), &message), Ok((starts, starts)), "{association} {action} {sender:?}");
				let ignore = GithubIssues { others: GithubOthers::Ignore, ..source() };
				let wanted = if starts { Ok((true, true)) } else { Err(LeftOut::Author) };
				assert_eq!(decide(&ignore, &message), wanted, "{association} {action} {sender:?}");
			}
		}
	}

	#[test]
	fn the_authors_that_were_named_start_their_issues() {
		for association in ["OWNER", "MEMBER", "COLLABORATOR"] {
			for (action, sender, asked) in [
				("opened", (1, "User"), false),
				("reopened", (3, "Bot"), false),
				("labeled", (3, "Bot"), false),
				("labeled", (1, "User"), true),
			] {
				assert_eq!(decide(&source(), &message(action, association, sender)), Ok((true, asked)));
			}
			let nobody = GithubIssues { authors: vec![], ..source() };
			assert_eq!(decide(&nobody, &message("opened", association, (1, "User"))), Ok((false, false)));
			assert_eq!(decide(&nobody, &message("labeled", association, (1, "User"))), Ok((false, false)));
			assert_eq!(decide(&nobody, &message("labeled", association, (2, "User"))), Ok((true, true)));
		}
		let owner = GithubIssues { authors: vec![GithubAuthor::Owner, GithubAuthor::Unknown], ..source() };
		assert_eq!(decide(&owner, &message("opened", "MEMBER", (1, "User"))), Ok((false, false)));
	}

	#[test]
	fn what_the_trigger_does_not_want_is_left_out() {
		let good = message("opened", "OWNER", (1, "User"));
		let read = |source: &GithubIssues, event, message: &Value, now| {
			super::read(source, event, message.to_string().as_bytes(), now).unwrap().err()
		};
		let with = |change: fn(&mut Value)| {
			let mut message = good.clone();
			change(&mut message);
			message
		};
		assert_eq!(read(&source(), "issues", &good, at(0)), None);
		assert_eq!(read(&source(), "ping", &json!({ "zen": "Keep it simple" }), at(0)), Some(LeftOut::Ping));
		assert_eq!(read(&source(), "ping", &with(|m| m["action"] = Value::Null), at(0)), Some(LeftOut::Ping));
		let elsewhere = with(|m| m["repository"]["full_name"] = "acme/website2".into());
		assert_eq!(read(&source(), "ping", &elsewhere, at(0)), Some(LeftOut::Repository));
		assert_eq!(read(&source(), "issues", &elsewhere, at(0)), Some(LeftOut::Repository));
		assert_eq!(read(&source(), "issues", &json!({ "action": "opened" }), at(0)), Some(LeftOut::Repository));
		assert_eq!(read(&source(), "issue_comment", &good, at(0)), Some(LeftOut::Event));
		for action in ["edited", "unlabeled", "deleted", "transferred", "created", ""] {
			let mut message = good.clone();
			message["action"] = action.into();
			assert_eq!(read(&source(), "issues", &message, at(0)), Some(LeftOut::Event), "{action}");
		}
		for action in ["opened", "reopened", "labeled"] {
			let mut closed = message(action, "OWNER", (2, "User"));
			assert_eq!(read(&source(), "issues", &closed, at(0)), None, "{action}");
			closed["issue"]["state"] = "closed".into();
			assert_eq!(read(&source(), "issues", &closed, at(0)), Some(LeftOut::Event), "{action}");
		}
		let only_opened = GithubIssues { events: vec![GithubEvent::IssueOpened], label: None, ..source() };
		assert_eq!(
			read(&only_opened, "issues", &message("reopened", "OWNER", (1, "User")), at(0)),
			Some(LeftOut::Event)
		);
		assert_eq!(read(&only_opened, "issues", &with(|m| m["issue"]["labels"] = json!([])), at(0)), None);
		assert_eq!(read(&source(), "issues", &with(|m| m["issue"]["labels"] = json!([])), at(0)), Some(LeftOut::Label));
		let mut another = message("labeled", "OWNER", (2, "User"));
		another["label"]["name"] = "bug".into();
		assert_eq!(read(&source(), "issues", &another, at(0)), Some(LeftOut::Label));
	}

	/// GitHub sends a message again for up to 3 days, and it has the same body then.
	#[test]
	fn a_message_counts_for_seven_days_after_the_issue_changed() {
		let good = message("opened", "OWNER", (1, "User")).to_string();
		let late = |hours| read(&source(), "issues", good.as_bytes(), at(hours)).unwrap().err();
		assert_eq!((late(3 * 24), late(7 * 24 - 1), late(7 * 24)), (None, None, Some(LeftOut::TooOld)));
		// The clock of GitHub can be ahead.
		assert_eq!(late(-1), None);
	}

	#[test]
	fn little_of_the_message_is_kept() {
		let mut sent = message("opened", "OWNER", (1, "User"));
		sent["issue"]["reactions"] = json!({ "heart": 1 });
		let Ok(Ok(Wish::Work { issue, .. })) = read(&source(), "issues", sent.to_string().as_bytes(), at(0)) else {
			panic!("it is work");
		};
		let kept = json!({
			"repository": "Acme/Website", "number": 7, "title": "It is slow", "body": "Since today", "author": "ann",
			"association": "owner", "labels": ["bug", "Agent"], "event": "issue_opened",
			"address": "https://github.com/Acme/Website/issues/7",
		});
		assert_eq!(serde_json::to_value(&issue).unwrap(), kept);
		assert_eq!(link(&issue).name, "Acme/Website#7");

		sent["issue"]["user"] = Value::Null;
		sent["issue"]["body"] = "\"ü\n".repeat(20_000).into();
		let Ok(Ok(Wish::Work { issue, .. })) = read(&source(), "issues", sent.to_string().as_bytes(), at(0)) else {
			panic!("it is work");
		};
		let size = json!(issue.body).to_string().len();
		assert!(
			issue.body_cut && issue.author.is_none() && (LONGEST_BODY - 6..=LONGEST_BODY + 2).contains(&size),
			"{size}"
		);
		assert_eq!(beginning("\u{1}\u{7f}é"), "\u{1}\u{7f}é");
	}

	#[test]
	fn the_example_of_the_guide_is_right() {
		let guide = include_str!("../../../docs/github-issues.md");
		let example = guide.split("```json").nth(1).and_then(|rest| rest.split("```").next()).unwrap();
		let TriggerSource::Github(source) = serde_json::from_str::<CreateTrigger>(example).unwrap().source else {
			panic!("it is for GitHub");
		};
		check(&source).unwrap();
		assert!(!source.events.contains(&GithubEvent::Unknown), "{source:?}");
	}

	#[test]
	fn a_title_has_room_for_the_number() {
		assert_eq!(title("Fix an issue", 7), "Fix an issue #7");
		let long = title(&"é".repeat(200), 12_345);
		assert_eq!((long.chars().count(), long.ends_with("é #12345")), (200, true));
	}

	#[test]
	fn an_error_says_what_to_change_and_repeats_nothing() {
		let error = |body: &[u8]| format!("{:?}", read(&source(), "issues", body, at(0)).err().unwrap());
		assert!(error(b"payload=%7B%7D").contains("application/json"));
		let mut sent = message("opened", "OWNER", (1, "User"));
		sent["issue"]["number"] = "a secret word".into();
		assert!(!error(sent.to_string().as_bytes()).contains("secret word"));
	}
}
