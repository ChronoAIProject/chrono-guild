//! When each agent last came with a key of its own, in a call or with an open stream. A replica remembers it and
//! stores it about once a minute, so that every replica can tell which agents are away. Also whether each key signs
//! in, which it stores in the agent as soon as that changes.

use std::{
	collections::{BTreeMap, BTreeSet, HashMap},
	sync::Mutex,
	time::Duration,
};

use guild_contract::{
	common::Timestamp,
	ids::WorkspaceId,
	org::Owner,
	runtime::{KeyRefusal, KeyState, KeyStatus},
};
use tokio::sync::{Notify, oneshot};

use crate::{
	app::Shared,
	background::{in_time, interval, report},
	cx::Cx,
	docs::{AgentDoc, KeyUseDoc, MemberDoc, WorkspaceDoc, owner_key, within},
	fault::Fault,
	org::next,
	store::Query,
};

const LOOK: Duration = Duration::from_secs(5);
/// How long a stored time may stay behind.
const BEHIND_MS: i64 = 60_000;

#[derive(Default)]
pub struct KeyUses {
	/// By the key of the document.
	uses: Mutex<HashMap<String, Use>>,
	/// What the agents do not say yet, by their workspace and the id of the key.
	news: Mutex<BTreeMap<(WorkspaceId, String), News>>,
	heard: Notify,
}

/// How a key was received at that moment. Without a reason, it signed in.
#[derive(Clone, Copy, PartialEq)]
pub struct News {
	pub refused: Option<KeyRefusal>,
	pub at: i64,
}

#[derive(Clone, Copy, Default)]
struct Use {
	at: i64,
	/// None before the first time.
	stored: Option<i64>,
}

impl News {
	/// Changes what the agent says about this key. Returns false if it says so already.
	fn tell(self, doc: &mut AgentDoc, id: &str) -> Result<bool, Fault> {
		if !doc.agent.key_ids.iter().any(|key| key == id) || self.is_told(doc, id) {
			return Ok(false);
		}
		let state = if self.refused.is_some() { KeyState::Refused } else { KeyState::Works };
		let since = Timestamp(jiff::Timestamp::from_millisecond(self.at).map_err(Fault::internal)?);
		let status = KeyStatus { id: id.to_owned(), state, since, reason: self.refused };
		match doc.agent.keys.iter_mut().find(|key| key.id == id) {
			Some(old) => *old = status,
			None => doc.agent.keys.push(status),
		}
		Ok(true)
	}

	/// A key that has ended never comes back, so an answer that NyxID gave before says nothing.
	fn is_told(self, doc: &AgentDoc, id: &str) -> bool {
		doc.agent.keys.iter().find(|key| key.id == id).is_some_and(|key| {
			let works = key.state == KeyState::Works;
			key.reason == Some(KeyRefusal::Ended) || (works || key.reason.is_some()) && key.reason == self.refused
		})
	}
}

impl KeyUses {
	/// A call came with this key of the agent.
	pub fn signed_in(&self, doc: &AgentDoc, id: &str, refused: Option<KeyRefusal>, at: i64) {
		let news = News { refused, at };
		if !news.is_told(doc, id) {
			let of = (doc.workspace_id.clone(), id.to_owned());
			self.news.lock().expect("no holder panics").insert(of, news);
			self.heard.notify_one();
		}
	}

	pub fn note(&self, of: String, at: i64) {
		let mut uses = self.uses.lock().expect("no holder panics");
		let last = uses.entry(of).or_default();
		last.at = last.at.max(at);
	}

	/// What is to be stored now. Forgets who has not come for a while.
	fn due(&self, now: i64, flush: bool) -> BTreeMap<String, i64> {
		let mut uses = self.uses.lock().expect("no holder panics");
		let old = |time: i64| flush || now - time >= BEHIND_MS;
		uses.retain(|_, last| last.stored != Some(last.at) || !old(last.at));
		let due = uses.iter().filter(|(_, last)| last.stored.is_none_or(|stored| stored < last.at && old(stored)));
		due.map(|(of, last)| (of.clone(), last.at)).collect()
	}

	fn stored(&self, all: BTreeMap<String, i64>) {
		let mut uses = self.uses.lock().expect("no holder panics");
		for (of, at) in all {
			if let Some(last) = uses.get_mut(&of) {
				last.stored = Some(at);
			}
		}
	}
}

/// A key can sign in until the last HTTP request ends, even after the streams close.
pub async fn watch(app: Shared, mut served: oneshot::Receiver<()>) {
	// Until a moment ago, a replica of an older version may have run, which stores nothing here. So the start of a
	// replica counts as a use by everyone.
	app.key_uses.note(KeyUseDoc::EVERYONE.to_owned(), now());
	let mut look = interval(LOOK);
	loop {
		let last = tokio::select! {
			_ = look.tick() => false,
			() = app.key_uses.heard.notified() => false,
			_ = &mut served => true,
		};
		report("uses of agent keys", in_time(store(&app, last)).await);
		tell_all(&app).await;
		if last {
			return;
		}
	}
}

/// What fails stays for the next time, unless the workspace is gone.
async fn tell_all(app: &Shared) {
	let all = app.key_uses.news.lock().expect("no holder panics").clone();
	for (of, news) in all {
		let told = in_time(tell(app, &of.0, &of.1, news)).await;
		if matches!(told, Err(Fault::Conflict)) {
			// Somebody else changed the workspace at the same moment.
			app.key_uses.heard.notify_one();
		}
		if matches!(told, Ok(()) | Err(Fault::Refused(_))) {
			let mut left = app.key_uses.news.lock().expect("no holder panics");
			if left.get(&of) == Some(&news) {
				left.remove(&of);
			}
		}
		report("states of agent keys", told);
	}
}

async fn tell(app: &Shared, workspace: &WorkspaceId, id: &str, news: News) -> Result<(), Fault> {
	let _turn = app.turns.take(workspace.as_str()).await;
	let mut cx = Cx::begin(app, None).await?;
	cx.load_workspace(workspace.as_str()).await?;
	for mut doc in cx.tx.find::<AgentDoc>(Query::default().is("key", within(workspace, id))).await? {
		if news.tell(&mut doc, id)? {
			doc.agent.revision = next(doc.agent.revision);
			doc.agent.updated_at = cx.time();
			cx.tx.put(&doc).await?;
			cx.agent_changed(&doc.agent, vec!["keys".into()]).await?;
		}
	}
	cx.commit().await
}

/// NyxID said that this key of theirs has ended. It can be tied to an agent in each workspace where they are or were,
/// or that they own.
pub async fn ended(app: &Shared, whose: &str, id: &str, at: i64) -> Result<(), Fault> {
	let mut look = app.store.look().await?;
	let of_member: Vec<MemberDoc> = look.find(Query::default().is("person", whose)).await?;
	let owners = [Owner::Person(whose.to_owned()), Owner::Organization(whose.to_owned())];
	let owned: Vec<WorkspaceDoc> = look.find(Query::default().one_of("owner", owners.iter().map(owner_key))).await?;
	let mut workspaces: BTreeSet<WorkspaceId> = of_member.into_iter().map(|doc| doc.workspace_id).collect();
	workspaces.extend(owned.into_iter().map(|doc| doc.workspace.id));
	let keys = workspaces.iter().map(|workspace| within(workspace, id));
	let agents: Vec<AgentDoc> = look.find(Query::default().one_of("key", keys.collect::<Vec<_>>())).await?;
	for doc in agents {
		tell(app, &doc.workspace_id, id, News { refused: Some(KeyRefusal::Ended), at }).await?;
	}
	Ok(())
}

async fn store(app: &Shared, last: bool) -> Result<(), Fault> {
	let due = app.key_uses.due(now(), last);
	if due.is_empty() {
		return Ok(());
	}
	let mut tx = app.store.begin().await?;
	tx.load::<KeyUseDoc>(due.keys().cloned()).await?;
	for (of, at) in &due {
		let at = Timestamp(jiff::Timestamp::from_millisecond(*at).map_err(Fault::internal)?);
		// Another replica can have a later one.
		if tx.get::<KeyUseDoc>(of).await?.is_none_or(|doc| doc.at < at) {
			tx.put(&KeyUseDoc { of: of.clone(), at }).await?;
		}
	}
	tx.commit().await?;
	app.key_uses.stored(due);
	Ok(())
}

fn now() -> i64 {
	jiff::Timestamp::now().as_millisecond()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_key_that_has_ended_never_works_again() {
		let agent = serde_json::json!({
			"id": "agt_01jzzzzzzzzzzzzzzzzzzzzzzz", "revision": 1, "runtime_id": "rtm_01jzzzzzzzzzzzzzzzzzzzzzzz",
			"external_id": "one", "name": "One", "description": "", "owner": { "type": "workspace" },
			"access": "owner", "state": "available", "enabled": true, "max_concurrent_runs": 1, "active_runs": 0,
			"capabilities": [], "skills": [], "key_ids": ["key"],
			"created_at": "2026-12-28T00:00:00Z", "updated_at": "2026-12-28T00:00:00Z",
		});
		let doc = serde_json::json!({ "workspace_id": "wsp_01jzzzzzzzzzzzzzzzzzzzzzzz", "agent": agent });
		let mut doc: AgentDoc = serde_json::from_value(doc).unwrap();
		let mut tell = |refused, at| {
			let changed = News { refused, at }.tell(&mut doc, "key").unwrap();
			(changed, doc.agent.keys[0].state)
		};
		assert_eq!(tell(None, 1), (true, KeyState::Works));
		assert_eq!(tell(None, 2), (false, KeyState::Works));
		assert_eq!(tell(Some(KeyRefusal::OtherOwner), 3), (true, KeyState::Refused));
		assert_eq!(tell(None, 4), (true, KeyState::Works));
		assert_eq!(tell(Some(KeyRefusal::Ended), 5), (true, KeyState::Refused));
		// Another replica can still have an answer of NyxID from before.
		assert_eq!(tell(None, 6), (false, KeyState::Refused));
		assert_eq!(tell(Some(KeyRefusal::OtherOwner), 7), (false, KeyState::Refused));
	}

	#[test]
	fn a_time_is_stored_at_once_and_then_once_a_minute() {
		let uses = KeyUses::default();
		let due = |now: i64| {
			let due = uses.due(now, false);
			uses.stored(due.clone());
			due.into_values().collect::<Vec<_>>()
		};
		// An open stream comes every 15 seconds.
		let mut stored = vec![];
		for now in (0..300).map(|second| second * 1000) {
			if now % 15_000 == 0 {
				uses.note("agent".into(), now);
			}
			stored.extend(due(now));
		}
		assert_eq!(stored, [0, 60_000, 120_000, 180_000, 240_000]);
		assert_eq!(uses.due(299_999, true)["agent"], 285_000);
		// The last use is stored too, and then nothing is left.
		assert_eq!((due(299_999), due(300_000)), (vec![], vec![285_000]));
		assert!(!uses.uses.lock().unwrap().is_empty());
		assert_eq!(due(345_000), vec![0; 0]);
		assert!(uses.uses.lock().unwrap().is_empty());
	}
}
