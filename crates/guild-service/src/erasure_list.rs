//! The list of all erasures as text. It lives outside the database, for the day when a backup comes back.
//!
//! Each line is one erasure. The last line says how many there are and has a digest of them. A list that was
//! cut off or changed on its way is refused, because the people on the lost lines would come back unnoticed.

use guild_contract::{common::Timestamp, erasure::Erasure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, PartialEq)]
pub struct ErasureList {
	pub erasures: Vec<Erasure>,
	/// It knows nothing that happened later.
	pub written_at: Timestamp,
}

#[derive(Serialize, Deserialize)]
struct LastLine {
	erasures: usize,
	sha256: String,
	written_at: Timestamp,
}

/// Counts the lines without the end that each system gives them.
fn digest<'a>(lines: impl IntoIterator<Item = &'a str>) -> String {
	let mut sha = Sha256::new();
	for line in lines {
		sha.update(line);
		sha.update("\n");
	}
	sha.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

impl ErasureList {
	pub fn write(&self) -> Result<String, String> {
		let json = |why: serde_json::Error| why.to_string();
		let mut lines = self.erasures.iter().map(serde_json::to_string).collect::<Result<Vec<_>, _>>().map_err(json)?;
		let sha256 = digest(lines.iter().map(String::as_str));
		let last = LastLine { erasures: lines.len(), sha256, written_at: self.written_at };
		lines.push(serde_json::to_string(&last).map_err(json)?);
		Ok(lines.join("\n") + "\n")
	}

	/// Says what is wrong if this is not the whole list as it was written.
	pub fn read(text: &str) -> Result<Self, String> {
		let mut lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
		let last =
			lines.pop().ok_or("the list is empty. Also a list without erasures has a last line with their number")?;
		let last: LastLine = serde_json::from_str(last).map_err(
			|_| "the list does not end with the number of its erasures. It was cut off, or an older version of Guild wrote it",
		)?;
		if lines.len() != last.erasures {
			return Err(format!("the list has {} of its {} erasures", lines.len(), last.erasures));
		}
		if digest(lines.iter().copied()) != last.sha256 {
			return Err("the list is not as `guild erasures export` wrote it. Its digest is different".into());
		}
		let read = lines.iter().enumerate().map(|(n, line)| {
			serde_json::from_str(line).map_err(|why| format!("erasure {} cannot be read: {why}", n + 1))
		});
		Ok(Self { erasures: read.collect::<Result<_, _>>()?, written_at: last.written_at })
	}
}

#[cfg(test)]
mod tests {
	use guild_contract::erasure::ErasureState;

	use super::*;

	fn list(of: usize) -> ErasureList {
		let at: Timestamp = serde_json::from_str("\"2026-12-01T00:00:00Z\"").unwrap();
		let erasure = |n: usize| Erasure {
			id: format!("ers_{n:026}").try_into().unwrap(),
			workspace_id: "wsp_01j00000000000000000000000".to_owned().try_into().unwrap(),
			member_id: Some("mem_01j00000000000000000000000".to_owned().try_into().unwrap()),
			erase_text: false,
			erase_workspace: false,
			new_owner: None,
			state: ErasureState::Done,
			created_at: at,
			completed_at: Some(at),
		};
		ErasureList { erasures: (0..of).map(erasure).collect(), written_at: at }
	}

	#[test]
	fn only_the_whole_list_is_read() {
		for of in [0, 1, 3] {
			let text = list(of).write().unwrap();
			assert_eq!(ErasureList::read(&text), Ok(list(of)));
			assert_eq!(ErasureList::read(&text.replace('\n', "\r\n")), Ok(list(of)), "another system's lines");
		}
		let text = list(3).write().unwrap();
		let lines: Vec<&str> = text.lines().collect();
		let refused = |lines: &[&str]| ErasureList::read(&lines.join("\n")).unwrap_err();
		assert!(refused(&[]).contains("empty"));
		assert!(refused(&lines[..3]).contains("does not end with the number"));
		assert!(refused(&[lines[0], lines[1], &lines[2][..40]]).contains("does not end with the number"));
		assert!(refused(&[lines[0], lines[2], lines[3]]).contains("2 of its 3"));
		assert!(refused(&[lines[1], lines[0], lines[2], lines[3]]).contains("digest"));
		let other = lines[1].replace("\"erase_text\":false", "\"erase_text\":true");
		assert!(refused(&[lines[0], &other, lines[2], lines[3]]).contains("digest"));
	}
}
