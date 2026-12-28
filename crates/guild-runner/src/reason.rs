//! Why a run failed. Nothing of a long reason is lost.

use std::time::{Duration, Instant};

use guild_client::{
	Client,
	contract::{
		confirmation::body_digest,
		work::{self, CreateComment},
	},
};

use crate::{
	secrets,
	settings::Failure,
	state::Run,
	work::{Machine, cut},
};

/// What the message of a failure has room for.
const LONGEST_MESSAGE: usize = 2000;
const BEGINNING: usize = 1900;
const REST: &str = "This is only the beginning. The whole reason is in a comment on this work item.";
/// One comment has room for 20,000 characters. The rest is for the line that counts the parts.
const LONGEST_PART: usize = 19_900;
/// A program can print without an end.
const MOST_PARTS: usize = 5;

/// A reason that does not fit goes into a comment first.
pub async fn failure(machine: &Machine, run: &Run, code: &str, reason: &str) -> work::Failure {
	let reason = secrets::remove(reason);
	let mut message = cut(&reason, LONGEST_MESSAGE);
	if message != reason {
		match comment(machine, run, &reason).await {
			Ok(()) => message = format!("{}\n\n{REST}", cut(&reason, BEGINNING)),
			// The failure is what counts.
			Err(error) => {
				tracing::warn!(run = %run.held.run_id, %error, "a long reason was cut, and it has no comment")
			}
		}
	}
	work::Failure { code: code.into(), message }
}

async fn comment(machine: &Machine, run: &Run, reason: &str) -> Result<(), Failure> {
	// A process that stops has 20 seconds for everything.
	let until = Instant::now() + Duration::from_secs(if *machine.stopping.borrow() { 5 } else { 60 });
	let (held, item) = (&run.held, &run.work_item);
	for text in parts(reason) {
		// The same after a crash, so that Guild keeps only one.
		let key = &body_digest(format!("{}\n{text}", held.run_id).as_bytes());
		let body = &CreateComment { text, reply_to: None, mentions: vec![], mentioned_agents: vec![] };
		let write = |c: Client| async move {
			c.as_agent(&run.agent).during(held).create_comment(&held.workspace_id, item, body, key).await
		};
		machine.guild.settle(until.duration_since(Instant::now()), write).await?;
	}
	Ok(())
}

fn parts(reason: &str) -> Vec<String> {
	let all: Vec<_> = cut(reason, MOST_PARTS * LONGEST_PART).chars().collect();
	let count = all.len().div_ceil(LONGEST_PART);
	let of = |n| if count > 1 { format!("Part {n} of {count}\n\n") } else { String::new() };
	let parts = all.chunks(LONGEST_PART).zip(1..);
	parts.map(|(part, n)| of(n) + &part.iter().collect::<String>()).collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_comment_has_room_for_each_part() {
		assert_eq!(parts("grün"), ["grün"]);
		let long = "ü".repeat(2 * LONGEST_PART + 1);
		let three = parts(&long);
		assert_eq!((three.len(), three[2].as_str()), (3, "Part 3 of 3\n\nü"));
		let whole: String = three.iter().map(|part| part.split_once("\n\n").unwrap().1).collect();
		assert_eq!(whole, long);
		let endless = parts(&"ü".repeat(20 * LONGEST_PART));
		assert!(endless.len() == MOST_PARTS && endless[MOST_PARTS - 1].ends_with("ü…"));
		assert!(endless.iter().all(|part| part.chars().count() <= 20_000));
	}

	#[test]
	fn the_message_has_room_for_the_beginning_and_the_hint() {
		assert!(BEGINNING + 2 + REST.chars().count() <= LONGEST_MESSAGE);
	}
}
