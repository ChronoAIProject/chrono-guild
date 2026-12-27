//! Keeps the calls of a run until Guild has answered them, also over a crash of the worker.
//!
//! [`Outbox::keep`] stores a call before it is first sent. [`Outbox::send`] sends what is stored, and the
//! caller repeats it while something waits. A repeat is safe, because each call keeps its key and its fence.

use std::{
	collections::BTreeMap,
	fmt::Display,
	fs,
	future::Future,
	io::{self, Write},
	path::{Path, PathBuf},
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures_util::{StreamExt, stream};
use guild_contract::{error::ErrorCode, ids::*, work::*};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{Client, Error, Held};

/// Guild remembers a key for 7 days. The rest is room for clocks that differ and for a slow last call.
const GIVE_UP_MS: u64 = (7 * 24 - 1) * 3_600_000;
const RUNS_AT_ONCE: usize = 8;

/// What an agent does because it holds a run. A claim is not here, because it must never happen later.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "body", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Call {
	Submit(Submit),
	Release(Release),
	Fail(Fail),
	/// A child of the work item that the run is about.
	CreateWorkItem(Box<CreateWorkItem>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum State {
	Waiting,
	/// Guild will not do it. `code` is missing if this crate does not know it, or if the answer was not from Guild.
	Refused {
		code: Option<ErrorCode>,
		detail: String,
		/// The agent of this run must stop, as [`Error::ends_run`] says. Rule W8.
		#[serde(default)]
		ends_run: bool,
	},
	/// The key is too old to send it again. It may have been done.
	GaveUp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
	/// Calls of one run are sent in this order. No two entries have the same.
	pub order: u64,
	/// Milliseconds since 1970.
	pub kept_ms: u64,
	pub key: String,
	pub agent: AgentId,
	pub run: Held,
	pub call: Call,
	pub state: State,
}

/// Where entries are kept. A product can use its own database.
///
/// One outbox at a time may use a store, because the outbox holds the entries in memory and does not see
/// what another one writes. With several replicas, give each worker or each run a store of its own. Another
/// replica may take it over only under a lease of your product, and opens a new outbox on it then.
pub trait Store: Send + Sync {
	type Error: Display + Send;

	/// Adds the entry or replaces the one with the same `order`. It must survive a crash after this. The outbox
	/// waits for the end of one before it begins the next.
	fn put(&self, entry: &Entry) -> impl Future<Output = Result<(), Self::Error>> + Send;
	fn remove(&self, order: u64) -> impl Future<Output = Result<(), Self::Error>> + Send;
	fn all(&self) -> impl Future<Output = Result<Vec<Entry>, Self::Error>> + Send;
}

/// What was sent, and the work item in the answer.
pub type Done = (Entry, Option<WorkItem>);

#[derive(Debug, Default)]
pub struct Sent {
	/// Guild has these. The work item is missing if this crate could not read the answer.
	pub done: Vec<Done>,
	/// These will not be sent again, and every later `send` names them too, until you call
	/// [`Outbox::forget`].
	pub failed: Vec<Entry>,
	/// These wait until you forget the failed call before them, because they may rely on it.
	pub held: Vec<HeldBack>,
	/// Other calls still wait. Send again after this time, plus your own growing delay.
	pub again: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HeldBack {
	pub entry: Entry,
	/// The key of the failed call of the same run.
	pub by: String,
}

#[derive(Debug, thiserror::Error)]
pub enum KeepError<E> {
	/// Nothing was stored. A new call needs a new key.
	#[error("the key already belongs to another call")]
	KeyInUse,
	/// Nothing was stored.
	#[error("the call does not survive being written as JSON: {0}")]
	Json(serde_json::Error),
	#[error("the outbox cannot store the call: {0}")]
	Store(E),
}

pub struct Outbox<S> {
	store: S,
	entries: Mutex<BTreeMap<u64, Entry>>,
	/// Held while it sends, so that no two rounds mix up the order.
	sending: Mutex<()>,
}

impl<S: Store> Outbox<S> {
	/// Reads what an earlier process left.
	pub async fn open(store: S) -> Result<Self, S::Error> {
		let entries = store.all().await?.into_iter().map(|entry| (entry.order, entry)).collect();
		Ok(Self { store, entries: Mutex::new(entries), sending: Mutex::default() })
	}

	/// Stores the call. It is not sent before [`Outbox::send`]. The same call with the same key again
	/// changes nothing. After a refusal, a new try needs a new key. Rule W10.
	pub async fn keep(&self, agent: &AgentId, run: &Held, call: Call, key: &str) -> Result<(), KeepError<S::Error>> {
		let call = as_read_back(call).map_err(KeepError::Json)?;
		let mut entries = self.entries.lock().await;
		if let Some(known) = entries.values().find(|entry| entry.key == key) {
			let same = known.agent == *agent && known.run == *run && known.call == call;
			return if same { Ok(()) } else { Err(KeepError::KeyInUse) };
		}
		let now = now_ms();
		let next = entries.last_key_value().map_or(0, |(last, _)| last + 1);
		let entry = Entry {
			order: next.max(now),
			kept_ms: now,
			key: key.to_owned(),
			agent: agent.clone(),
			run: run.clone(),
			call,
			state: State::Waiting,
		};
		self.store.put(&entry).await.map_err(KeepError::Store)?;
		entries.insert(entry.order, entry);
		Ok(())
	}

	/// Sends every waiting call once. The calls of one run go one after another, and none overtakes one
	/// that still waits or that failed. `client` needs the credential of the runtime and a timeout.
	pub async fn send(&self, client: &Client) -> Result<Sent, S::Error> {
		let _alone = self.sending.lock().await;
		let mut runs = BTreeMap::<String, Vec<Entry>>::new();
		for entry in self.entries.lock().await.values() {
			runs.entry(entry.run.run_id.to_string()).or_default().push(entry.clone());
		}
		let rounds = stream::iter(runs.into_values().map(|run| self.send_run(client, run)));
		let mut rounds = std::pin::pin!(rounds.buffer_unordered(RUNS_AT_ONCE));
		let mut sent = Sent::default();
		while let Some(round) = rounds.next().await {
			let (done, again) = round?;
			sent.done.extend(done);
			sent.again = sent.again.into_iter().chain(again).min();
		}
		let entries = self.entries.lock().await;
		for entry in entries.values() {
			if entry.state != State::Waiting {
				sent.failed.push(entry.clone());
			} else if let Some(failed) = holder(&entries, entry) {
				sent.held.push(HeldBack { entry: entry.clone(), by: failed.key.clone() });
			} else {
				// Its time is known, unless it was kept during this round.
				sent.again.get_or_insert_default();
			}
		}
		Ok(sent)
	}

	/// Stops at the first call that failed or must wait, and says for how long.
	async fn send_run(&self, client: &Client, run: Vec<Entry>) -> Result<(Vec<Done>, Option<Duration>), S::Error> {
		let mut done = vec![];
		for mut entry in run {
			if entry.state != State::Waiting {
				break;
			}
			if now_ms().saturating_sub(entry.kept_ms) >= GIVE_UP_MS {
				entry.state = State::GaveUp;
				self.change(entry).await?;
				break;
			}
			let item = match entry.send(client).await {
				Ok(item) => Some(item),
				Err(Error::Unreadable { .. }) => None,
				Err(error) => {
					if let Some(wait) = error.repeat().or(error.signed_out().then_some(Duration::ZERO)) {
						return Ok((done, Some(wait)));
					}
					// An earlier version of this crate that opens the store cannot read `Unknown`.
					let code = error.code().filter(|code| *code != ErrorCode::Unknown);
					entry.state = State::Refused { code, detail: error.to_string(), ends_run: error.ends_run() };
					self.change(entry).await?;
					break;
				}
			};
			self.store.remove(entry.order).await?;
			self.entries.lock().await.remove(&entry.order);
			done.push((entry, item));
		}
		Ok((done, None))
	}

	async fn change(&self, entry: Entry) -> Result<(), S::Error> {
		// A new call can come meanwhile, and the store gets one entry at a time.
		let mut entries = self.entries.lock().await;
		self.store.put(&entry).await?;
		entries.insert(entry.order, entry);
		Ok(())
	}

	/// Removes a call that failed, once you have dealt with it, or withdraws one that a failed call holds
	/// back. Withdraw those first, because the next `send` sends what is held no longer. Returns false if
	/// there is no such call, or if it still waits and may already be with Guild.
	pub async fn forget(&self, key: &str) -> Result<bool, S::Error> {
		let mut entries = self.entries.lock().await;
		let Some(entry) = entries.values().find(|entry| entry.key == key) else { return Ok(false) };
		if entry.state == State::Waiting && holder(&entries, entry).is_none() {
			return Ok(false);
		}
		let order = entry.order;
		self.store.remove(order).await?;
		entries.remove(&order);
		Ok(true)
	}
}

/// The failed call that holds this one back.
fn holder<'a>(entries: &'a BTreeMap<u64, Entry>, held: &Entry) -> Option<&'a Entry> {
	let mut earlier = entries.range(..held.order).map(|(_, entry)| entry);
	earlier.find(|entry| entry.run.run_id == held.run.run_id && entry.state != State::Waiting)
}

/// A number can change in its last digit when it is read. A repeat after a restart must have the same
/// body as the first try, so the outbox holds the call as a restart would find it.
fn as_read_back(mut call: Call) -> Result<Call, serde_json::Error> {
	loop {
		let read = serde_json::from_slice(&serde_json::to_vec(&call)?)?;
		if read == call {
			return Ok(call);
		}
		call = read;
	}
}

impl Entry {
	async fn send(&self, client: &Client) -> Result<WorkItem, Error> {
		let agent = client.as_agent(&self.agent);
		match &self.call {
			Call::Submit(body) => agent.submit_run(&self.run, body, &self.key).await,
			Call::Release(body) => agent.release_run(&self.run, body, &self.key).await,
			Call::Fail(body) => agent.fail_run(&self.run, body, &self.key).await,
			Call::CreateWorkItem(body) => {
				agent.during(&self.run).create_work_item(&self.run.workspace_id, body, &self.key).await
			}
		}
	}
}

fn now_ms() -> u64 {
	let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
	u64::try_from(now.as_millis()).unwrap_or(u64::MAX)
}

/// One file for each entry in a folder that only its user can read. The files hold results in plain
/// text. Each call writes to the disk before it returns.
#[derive(Debug)]
pub struct Folder(PathBuf);

impl Folder {
	/// Creates the folder if it is not there. Its parent must exist.
	pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
		let path = path.into();
		let mut folder = fs::DirBuilder::new();
		#[cfg(unix)]
		std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
		match folder.create(&path) {
			Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
			_ => {}
		}
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
			sync(path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new(".")))?;
		}
		Ok(Self(path))
	}

	fn file(&self, order: u64) -> PathBuf {
		self.0.join(format!("{order:020}.json"))
	}

	fn write(&self, entry: &Entry) -> io::Result<()> {
		let new = self.0.join("new");
		let mut options = fs::OpenOptions::new();
		options.write(true).create_new(true);
		#[cfg(unix)]
		std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
		// A crash can have left one half written.
		match fs::remove_file(&new) {
			Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
			_ => {}
		}
		let mut file = options.open(&new)?;
		file.write_all(&serde_json::to_vec(entry)?)?;
		file.sync_all()?;
		fs::rename(&new, self.file(entry.order))?;
		sync(&self.0)
	}

	fn read(&self) -> io::Result<Vec<Entry>> {
		let mut entries = vec![];
		for file in fs::read_dir(&self.0)? {
			let path = file?.path();
			if path.extension().is_some_and(|kind| kind == "json") {
				let entry = serde_json::from_slice(&fs::read(&path)?);
				entries.push(entry.map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?);
			}
		}
		Ok(entries)
	}
}

/// Makes the names in a folder survive a crash.
fn sync(folder: &Path) -> io::Result<()> {
	if cfg!(unix) { fs::File::open(folder)?.sync_all() } else { Ok(()) }
}

impl Store for Folder {
	type Error = io::Error;

	async fn put(&self, entry: &Entry) -> io::Result<()> {
		self.write(entry)
	}

	async fn remove(&self, order: u64) -> io::Result<()> {
		match fs::remove_file(self.file(order)) {
			Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
			_ => sync(&self.0),
		}
	}

	async fn all(&self) -> io::Result<Vec<Entry>> {
		self.read()
	}
}

#[cfg(test)]
mod tests {
	use guild_contract::common::Fence;

	use super::*;

	fn folder(name: &str) -> PathBuf {
		let path = std::env::temp_dir().join(format!("guild-outbox-{name}-{}", std::process::id()));
		let _ = fs::remove_dir_all(&path);
		path
	}

	fn held() -> Held {
		let id = |kind: &str| format!("{kind}_01k6z0000000000000000000aa");
		Held {
			workspace_id: serde_json::from_value(id("wsp").into()).unwrap(),
			run_id: serde_json::from_value(id("run").into()).unwrap(),
			fence: Fence(1),
		}
	}

	fn release() -> Call {
		Call::Release(Release { reason: String::new(), counts: false, continuation: None, usage: None })
	}

	fn nobody() -> Client {
		Client::new(reqwest::Client::new(), "http://127.0.0.1:1", None)
	}

	/// The status says that it is about the sign-in. A later version can have another code for it, and a proxy has none.
	#[tokio::test]
	async fn a_call_waits_for_a_new_sign_in_whatever_the_refusal_is_called() {
		let path = folder("sign-in");
		let agent: AgentId = serde_json::from_value("agt_01k6z0000000000000000000aa".into()).unwrap();
		let outbox = Outbox::open(Folder::open(&path).unwrap()).await.unwrap();
		outbox.keep(&agent, &held(), release(), "a").await.unwrap();
		let problem = |code: &str| {
			format!(r#"{{"type":"x","title":"x","status":401,"detail":"x","code":"{code}","request_id":"r"}}"#)
		};
		for body in [problem("unauthenticated"), problem("a_new_code"), "no JSON".into()] {
			let url = crate::tests::refuses("401 X", &body);
			let sent = outbox.send(&Client::new(reqwest::Client::new(), &url, None)).await.unwrap();
			assert!(sent.failed.is_empty() && sent.again.is_some(), "{body}: {sent:?}");
		}
		// `run_ended` counts whatever the code is.
		let ended =
			problem("a_new_code").replace("401", "409").replace("\"x\",\"code", "\"x\",\"run_ended\":true,\"code");
		let url = crate::tests::refuses("409 X", &ended);
		let sent = outbox.send(&Client::new(reqwest::Client::new(), &url, None)).await.unwrap();
		let [Entry { state: State::Refused { code: None, ends_run: true, detail }, .. }] = &sent.failed[..] else {
			panic!("{sent:?}");
		};
		assert!(detail.contains("409"), "{detail}");
		// An entry of an earlier version of this crate has no `ends_run`.
		let before = serde_json::json!({ "type": "refused", "code": null, "detail": "x" });
		let read: State = serde_json::from_value(before).unwrap();
		assert_eq!(read, State::Refused { code: None, detail: "x".into(), ends_run: false });
		fs::remove_dir_all(path).unwrap();
	}

	#[tokio::test]
	async fn entries_survive_and_only_their_user_can_read_them() {
		let path = folder("survive");
		let agent: AgentId = serde_json::from_value("agt_01k6z0000000000000000000aa".into()).unwrap();
		let outbox = Outbox::open(Folder::open(&path).unwrap()).await.unwrap();
		for key in ["a", "b", "a"] {
			outbox.keep(&agent, &held(), release(), key).await.unwrap();
		}
		drop(outbox);
		fs::write(path.join("new"), "{ half").unwrap();
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
			assert_eq!(mode(&path), 0o700);
			for file in fs::read_dir(&path).unwrap().map(|file| file.unwrap().path()) {
				assert!(file.ends_with("new") || mode(&file) == 0o600);
			}
		}
		let outbox = Outbox::open(Folder::open(&path).unwrap()).await.unwrap();
		let sent = outbox.send(&nobody()).await.unwrap();
		assert!(sent.done.is_empty() && sent.failed.is_empty() && sent.again.is_some());
		assert!(!outbox.forget("a").await.unwrap());
		let keys = outbox.entries.lock().await.values().map(|entry| entry.key.clone()).collect::<Vec<_>>();
		assert_eq!(keys, ["a", "b"], "a waiting call was forgotten, doubled or moved");
		fs::remove_dir_all(path).unwrap();
	}

	#[tokio::test]
	async fn a_call_is_the_same_after_a_restart() {
		let mut changed = vec![];
		let mut same = release();
		for n in 1..20_000_u32 {
			let output = serde_json::json!({ "n": f64::from(n).sqrt() * 1e-7, "m": 1.0 / f64::from(n) });
			let result = Submission { summary: "done".into(), output: Some(output) };
			let given =
				Call::Submit(Submit { result, artifacts: vec![], model: None, usage: None, continuation: None });
			let kept = as_read_back(given.clone()).unwrap();
			let text = serde_json::to_string(&kept).unwrap();
			let read: Call = serde_json::from_str(&text).unwrap();
			assert_eq!(serde_json::to_string(&read).unwrap(), text);
			if kept == given {
				same = given;
			} else {
				changed.push(given);
			}
		}
		println!("{} of 19999 calls had a number that changes when it is read", changed.len());
		// None changes when another crate turns on `float_roundtrip` of `serde_json`.
		let given = changed.pop().unwrap_or(same);
		let path = folder("number");
		let agent: AgentId = serde_json::from_value("agt_01k6z0000000000000000000aa".into()).unwrap();
		let outbox = Outbox::open(Folder::open(&path).unwrap()).await.unwrap();
		outbox.keep(&agent, &held(), given.clone(), "a").await.unwrap();
		let first = outbox.entries.lock().await.clone();
		let outbox = Outbox::open(Folder::open(&path).unwrap()).await.unwrap();
		assert_eq!(*outbox.entries.lock().await, first);
		outbox.keep(&agent, &held(), given.clone(), "a").await.unwrap();
		fs::remove_dir_all(path).unwrap();
	}

	#[tokio::test]
	async fn a_key_names_one_call_only() {
		let path = folder("key");
		let agent: AgentId = serde_json::from_value("agt_01k6z0000000000000000000aa".into()).unwrap();
		let other: AgentId = serde_json::from_value("agt_01k6z0000000000000000000bb".into()).unwrap();
		let outbox = Outbox::open(Folder::open(&path).unwrap()).await.unwrap();
		outbox.keep(&agent, &held(), release(), "a").await.unwrap();
		drop(outbox);
		let outbox = Outbox::open(Folder::open(&path).unwrap()).await.unwrap();
		let before = Folder::open(&path).unwrap().read().unwrap();
		outbox.keep(&agent, &held(), release(), "a").await.unwrap();
		let counted = Call::Release(Release { reason: String::new(), counts: true, continuation: None, usage: None });
		let next = Held { fence: Fence(2), ..held() };
		for (agent, run, call) in [(&agent, held(), counted), (&agent, next, release()), (&other, held(), release())] {
			let refused = outbox.keep(agent, &run, call, "a").await;
			assert!(matches!(refused, Err(KeepError::KeyInUse)), "{refused:?}");
		}
		assert_eq!(Folder::open(&path).unwrap().read().unwrap(), before);
		fs::remove_dir_all(path).unwrap();
	}

	#[tokio::test]
	async fn no_call_overtakes_one_of_its_run_that_waits() {
		use std::io::Read;

		let path = folder("order");
		let agent: AgentId = serde_json::from_value("agt_01k6z0000000000000000000aa".into()).unwrap();
		let outbox = Outbox::open(Folder::open(&path).unwrap()).await.unwrap();
		for key in ["first", "second"] {
			outbox.keep(&agent, &held(), release(), key).await.unwrap();
		}
		let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		let url = format!("http://{}", listener.local_addr().unwrap());
		let (seen, keys) = std::sync::mpsc::channel();
		std::thread::spawn(move || {
			for stream in listener.incoming() {
				let (mut stream, mut request) = (stream.unwrap(), [0; 4096]);
				let length = stream.read(&mut request).unwrap();
				seen.send(String::from_utf8_lossy(&request[..length]).into_owned()).unwrap();
				write!(stream, "HTTP/1.1 503 X\r\nretry-after: 7\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
					.unwrap();
			}
		});
		let sent = outbox.send(&Client::new(reqwest::Client::new(), &url, None)).await.unwrap();
		assert_eq!(sent.again, Some(Duration::from_secs(7)));
		let requests = keys.try_iter().collect::<Vec<_>>();
		assert_eq!(requests.len(), 1, "the second call was sent too");
		assert!(requests[0].contains("idempotency-key: first") && requests[0].contains("fencing-token: 1"));
		fs::remove_dir_all(path).unwrap();
	}

	/// Takes its time for each entry.
	#[derive(Default)]
	struct Slow(std::sync::atomic::AtomicBool);

	impl Store for Slow {
		type Error = &'static str;

		async fn put(&self, _: &Entry) -> Result<(), Self::Error> {
			use std::sync::atomic::Ordering;
			if self.0.swap(true, Ordering::Relaxed) {
				return Err("two at once");
			}
			tokio::time::sleep(Duration::from_millis(20)).await;
			self.0.store(false, Ordering::Relaxed);
			Ok(())
		}

		async fn remove(&self, _: u64) -> Result<(), Self::Error> {
			Ok(())
		}

		async fn all(&self) -> Result<Vec<Entry>, Self::Error> {
			Ok(vec![])
		}
	}

	#[tokio::test]
	async fn a_call_that_failed_and_a_new_one_are_written_one_after_the_other() {
		let agent: AgentId = serde_json::from_value("agt_01k6z0000000000000000000aa".into()).unwrap();
		let outbox = Outbox::open(Slow::default()).await.unwrap();
		outbox.keep(&agent, &held(), release(), "old").await.unwrap();
		outbox.entries.lock().await.values_mut().for_each(|entry| entry.kept_ms -= GIVE_UP_MS);
		let (client, run) = (nobody(), held());
		let (sent, kept) = tokio::join!(outbox.send(&client), outbox.keep(&agent, &run, release(), "new"));
		assert_eq!((sent.unwrap().failed.len(), kept.map_err(|error| error.to_string())), (1, Ok(())));
	}

	#[tokio::test]
	async fn a_call_whose_key_is_too_old_is_not_sent_and_not_lost() {
		let path = folder("old");
		let agent: AgentId = serde_json::from_value("agt_01k6z0000000000000000000aa".into()).unwrap();
		let outbox = Outbox::open(Folder::open(&path).unwrap()).await.unwrap();
		outbox.keep(&agent, &held(), release(), "old").await.unwrap();
		outbox.entries.lock().await.values_mut().for_each(|entry| entry.kept_ms -= GIVE_UP_MS);
		outbox.keep(&agent, &held(), release(), "later").await.unwrap();
		for _ in 0..2 {
			let sent = outbox.send(&nobody()).await.unwrap();
			assert_eq!((sent.failed.len(), &sent.failed[0].state, sent.again), (1, &State::GaveUp, None));
			assert_eq!((sent.held.len(), &*sent.held[0].entry.key, &*sent.held[0].by), (1, "later", "old"));
		}
		assert!(outbox.forget("old").await.unwrap());
		let sent = outbox.send(&nobody()).await.unwrap();
		assert!(sent.held.is_empty() && sent.again.is_some(), "the later call does not go on: {sent:?}");
		assert!(!outbox.forget("later").await.unwrap(), "a call that may be with Guild was withdrawn");
		outbox.entries.lock().await.values_mut().for_each(|entry| entry.kept_ms -= GIVE_UP_MS);
		outbox.send(&nobody()).await.unwrap();
		assert!(outbox.forget("later").await.unwrap());
		assert!(Folder::open(&path).unwrap().read().unwrap().is_empty());
		fs::remove_dir_all(path).unwrap();
	}
}
