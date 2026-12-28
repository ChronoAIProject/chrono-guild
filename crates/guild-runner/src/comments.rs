//! What was written about a work item, the newest first. A long conversation is too much for one answer, so the agent
//! gets the rest when it asks for it.

use std::time::Duration;

use guild_client::{
	Client,
	contract::{ids::*, operation::EventOrder, work::*},
};
use serde_json::{Value, json};

use crate::{
	guild::{Guild, is_refused},
	settings::Failure,
};

/// Characters that the comments of one answer can take together. One comment is there even if it takes more.
const MOST: usize = 40_000;
const A_PAGE: u32 = 200;

/// Adds the newest comments to what an agent is told, or with `before` those before a place that an earlier answer
/// named. They stand in the order in which they were written. `client` acts as the agent.
pub async fn add(
	told: &mut Value,
	guild: &Guild,
	client: impl Fn(Client) -> Client,
	workspace: &WorkspaceId,
	item: &WorkItemId,
	agent: &AgentId,
	before: Option<String>,
) -> Result<(), Failure> {
	let patience = Duration::from_secs(60);
	let list = |c: Client, order, limit, cursor| {
		let c = client(c);
		let page = CommentQuery { order, limit: Some(limit), cursor, ..Default::default() };
		async move { c.list_comments(workspace, item, &page).await }
	};
	let read = async |limit| guild.settle(patience, |c| list(c, Some(EventOrder::Newest), limit, before.clone())).await;
	let (mut comments, next, more) = match read(A_PAGE).await {
		// A Guild before 1.0.0 always begins with the oldest. It names no place to go on from.
		Err(error) if before.is_none() && is_refused(&error) => {
			let mut all = guild.every(patience, |c, cursor| list(c, None, A_PAGE, cursor)).await?;
			all.reverse();
			let fits = fitting(&all);
			let more = fits < all.len();
			all.truncate(fits);
			(all, None, more)
		}
		page => {
			let mut page = page?;
			let fits = fitting(&page.items);
			if fits < page.items.len() {
				// Only Guild can name the place after the last one that fits.
				page = read(fits as u32).await?;
			}
			let more = page.next_cursor.is_some();
			(page.items, page.next_cursor, more)
		}
	};
	comments.reverse();
	told["comments"] = marked(&comments, agent);
	if more {
		let note = match &next {
			Some(_) => "There are older comments. Call `look` with `comments_before` for them.",
			None => "There are older comments. They are left out.",
		};
		told["comments_note"] = note.into();
	}
	if let Some(next) = next {
		told["comments_before"] = next.into();
	}
	Ok(())
}

/// The comments as this agent is told them. `for_you` stands at each one that names it.
pub fn marked(comments: &[Comment], agent: &AgentId) -> Value {
	let told = comments.iter().map(|comment| {
		let mut told = json!(comment);
		if comment.mentioned_agents.contains(agent) {
			told["for_you"] = true.into();
		}
		told
	});
	told.collect()
}

/// How many of these have room, and one at least.
fn fitting(comments: &[Comment]) -> usize {
	let mut room = MOST;
	let fits = comments.iter().take_while(|comment| {
		let size = json!(comment).to_string().chars().count();
		let fits = size <= room;
		room = room.saturating_sub(size);
		fits
	});
	fits.count().max(1).min(comments.len())
}
