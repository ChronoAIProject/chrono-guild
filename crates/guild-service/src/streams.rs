//! Open event streams. One task for each stream reads what is new, checks what the caller may see and
//! hands it to the connection. It keeps only positions, so a stream can end at any moment without loss.

use std::{
	collections::{BTreeMap, HashMap},
	sync::{Arc, Mutex},
	time::{Duration, Instant},
};

use axum::body::{Body, Bytes};
use guild_contract::{ask::StopReason, common::Timestamp, error::ErrorCode, event::Event, ids::*, work::LogSlice};
use guild_rules::positions::{self, Room, Taken};
use tokio::sync::mpsc;

use crate::{
	app::Shared,
	auth::Caller,
	background::{drained, in_time, interval},
	cx::{Call, Cx},
	docs::*,
	events::{Filter, Sight, changes_rights},
	fault::{Fault, not_found, refuse},
	feeds::{AT_ONCE, Feed},
	limits::too_many,
	memberships::Rounds,
	starts::AWAY_MS,
	store::Query,
	wakes::Wakes,
};

/// Keeps proxies and readers from closing a stream on which nothing happens.
const COMMENT: Duration = Duration::from_secs(15);
/// How often to make sure that the stream may stay open, also when nothing happens.
const LOOK: Duration = Duration::from_secs(15);
/// Nothing is sent on a check that is older. A withdrawn right ends within 5 seconds.
const FRESH: Duration = Duration::from_secs(4);
/// How long a reader may take nothing before its stream ends.
const SLOWEST: Duration = Duration::from_secs(30);
/// How often a connection notes that its stream is open.
const SEEN: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_secs(1);
/// A stream takes whatever one read of the database finds.
const NO_LIMIT: Room = Room { count: usize::MAX, bytes: usize::MAX };
/// For one person on one replica, together with their agent keys.
const MOST: usize = 100;
/// The part of a replica's streams that only runtimes can open, as one in so many. Without its stream, an agent
/// hears of its work late, and an open page only shows less.
const FOR_RUNTIMES: usize = 10;

pub enum Opening {
	Workspace {
		id: WorkspaceId,
		after: u64,
		filter: Filter,
	},
	Runtime {
		id: RuntimeId,
		stream_id: StreamId,
	},
	/// The run is in the workspace that the path names. `after` moves with what was sent.
	Log {
		id: RunId,
		after: u64,
	},
}

impl Opening {
	fn name(&self) -> &str {
		match self {
			Self::Workspace { id, .. } => id.as_str(),
			Self::Runtime { id, .. } => id.as_str(),
			Self::Log { id, .. } => id.as_str(),
		}
	}
}

/// How many streams are open here.
#[derive(Default)]
pub struct Places(Mutex<Open>);

#[derive(Default)]
struct Open {
	all: usize,
	callers: HashMap<String, usize>,
}

impl Open {
	fn full(&self, most: u32, for_runtime: bool) -> bool {
		let most = most as usize;
		self.all >= if for_runtime { most } else { most - most / FOR_RUNTIMES }
	}
}

impl Places {
	pub fn full(&self, most: u32, for_runtime: bool) -> bool {
		self.0.lock().expect("no holder panics").full(most, for_runtime)
	}
}

pub struct Place {
	app: Shared,
	who: String,
}

impl Place {
	pub fn take(app: &Shared, caller: &Caller, for_runtime: bool) -> Result<Self, Fault> {
		// A product acts for many people, so each of its agent keys counts for itself.
		let who = if caller.product { &caller.subject } else { caller.counts_for() };
		let mut open = app.places.0.lock().expect("no holder panics");
		if open.callers.get(who).is_some_and(|count| *count >= MOST) {
			return Err(too_many(StopReason::OpenStreams, Duration::from_secs(1)));
		}
		if open.full(app.limits.streams, for_runtime) {
			return Err(Fault::Full);
		}
		*open.callers.entry(who.to_owned()).or_default() += 1;
		open.all += 1;
		metrics::gauge!("guild_open_streams").increment(1);
		Ok(Self { app: app.clone(), who: who.to_owned() })
	}
}

impl Drop for Place {
	fn drop(&mut self) {
		metrics::gauge!("guild_open_streams").decrement(1);
		let mut open = self.app.places.0.lock().expect("no holder panics");
		open.all -= 1;
		if let Some(count) = open.callers.get_mut(&self.who) {
			*count -= 1;
			if *count == 0 {
				open.callers.remove(&self.who);
			}
		}
	}
}

struct Stream {
	app: Shared,
	call: Call,
	opening: Opening,
	bell: Arc<Wakes>,
	/// By workspace.
	lines: BTreeMap<String, Line>,
	/// When the caller was last known to be who they say, and this stream the current one.
	checked: Option<Instant>,
	/// When the runtime last said that the stream arrives. None if it does not say so.
	confirmed: Option<Timestamp>,
	out: mpsc::Sender<Bytes>,
}

struct Line {
	feed: Arc<Feed>,
	position: u64,
	look: Option<Look>,
}

/// What the caller may see, as the database said at one moment.
struct Look {
	sight: Sight,
	at: Instant,
	/// The newest event at that moment.
	newest: u64,
	/// Nothing up to here is for this runtime, because it acknowledged it or was connected later.
	from: u64,
	/// The event that records a disconnection. Nothing after it is for this runtime.
	last: Option<u64>,
}

/// Follows until the caller leaves, their token expires, their access ends, or this replica stops.
pub fn start(app: Shared, call: Call, opening: Opening, place: Place) -> Body {
	let (out, chunks) = mpsc::channel(1);
	tokio::spawn(async move {
		let _place = place;
		let (operation, request_id) = (call.operation.id, call.request_id.clone());
		let expires = call.caller.expires;
		let mut draining = app.draining.subscribe();
		let closed = out.clone();
		let mut stream = Stream {
			bell: Arc::default(),
			lines: BTreeMap::new(),
			checked: None,
			confirmed: None,
			app,
			call,
			opening,
			out,
		};
		let why = tokio::select! {
			ended = stream.follow() => match ended {
				Ok(()) => "complete",
				Err(Fault::Refused(refusal)) => refusal.code.as_str(),
				Err(Fault::Internal(why)) => {
					tracing::error!(operation, request_id, why, "a stream failed");
					"internal"
				}
				Err(_) => "unavailable",
			},
			() = expiry(expires) => "expired",
			() = drained(&mut draining) => "draining",
			() = comments(&closed) => ErrorCode::InvalidState.as_str(),
			() = closed.closed() => "left",
		};
		tracing::info!(operation, request_id, why, "a stream ended");
	});
	let chunks = futures_util::stream::unfold(chunks, async |mut chunks| {
		let chunk = chunks.recv().await?;
		Some((Ok::<_, std::convert::Infallible>(chunk), chunks))
	});
	Body::from_stream(chunks)
}

/// Until the reader takes nothing. No look at the database can hold it up, so an outage ends no stream.
async fn comments(out: &mpsc::Sender<Bytes>) {
	let mut due = interval(COMMENT);
	loop {
		due.tick().await;
		if send(out, ": open\n\n".into()).await.is_err() {
			return;
		}
	}
}

async fn send(out: &mpsc::Sender<Bytes>, text: String) -> Result<(), Fault> {
	let sent = tokio::time::timeout(SLOWEST, out.send(text.into())).await;
	sent.ok().and_then(Result::ok).ok_or_else(|| refuse(ErrorCode::InvalidState, "The reader takes nothing."))
}

async fn expiry(at: Option<i64>) {
	let Some(at) = at else { return std::future::pending().await };
	loop {
		let left = at.saturating_mul(1000).saturating_sub(jiff::Timestamp::now().as_millisecond());
		let Some(left) = u64::try_from(left).ok().filter(|left| *left > 0) else { return };
		// In short steps, because the clock of the machine can be set.
		tokio::time::sleep(Duration::from_millis(left.min(60_000))).await;
	}
}

/// Whether it can work a moment later. If not, the stream ends.
fn passes(fault: &Fault) -> bool {
	match fault {
		Fault::Conflict | Fault::Unreachable | Fault::Limited { .. } => true,
		Fault::Membership(_) | Fault::Wish(_) | Fault::People(_) | Fault::Name => true,
		Fault::Refused(refusal) => matches!(refusal.code, ErrorCode::Unavailable | ErrorCode::IdentityUnavailable),
		Fault::Full | Fault::Internal(_) => false,
	}
}

fn sse(id: &str, kind: &str, data: &str) -> String {
	format!("id: {id}\nevent: {kind}\ndata: {data}\n\n")
}

impl Stream {
	/// Returns without a fault when nothing more can come.
	async fn follow(&mut self) -> Result<(), Fault> {
		match &self.opening {
			Opening::Workspace { id, after, .. } => {
				let (id, after) = (id.to_string(), *after);
				self.add(id, after);
			}
			Opening::Runtime { id, .. } => drop(self.app.feeds.follow(id.as_str(), &self.bell)),
			Opening::Log { id, .. } => {
				drop(self.app.feeds.follow(id.as_str(), &self.bell));
				self.bell.add(id.as_str());
			}
		}
		let bell = self.bell.clone();
		let mut look = interval(LOOK);
		loop {
			tokio::select! {
				_ = look.tick() => match self.still_open().await {
					// Nothing can come here any more, and on another replica it does.
					Err(Fault::Refused(refusal)) if refusal.code == ErrorCode::IdentityUnavailable
						&& crate::outage::others_take_over(&self.app).await => return Err(Fault::Refused(refusal)),
					Err(fault) if passes(&fault) => self.bell.add(self.opening.name()),
					checked => checked?,
				},
				names = bell.take() => if self.answer(names).await? {
					return Ok(());
				},
			}
		}
	}

	/// Whether nothing more can come.
	async fn answer(&mut self, names: std::collections::BTreeSet<String>) -> Result<bool, Fault> {
		for name in names {
			let done = match &self.opening {
				Opening::Runtime { id, .. } if name == id.as_str() => self.check().await.map(|()| false),
				Opening::Log { after, .. } => self.pass_on_log(*after).await,
				_ => self.pass_on(&name).await.map(|()| false),
			};
			match done {
				Err(fault) if passes(&fault) => {
					tracing::debug!(operation = self.call.operation.id, ?fault, "a stream looks again in a moment");
					tokio::time::sleep(RETRY).await;
					self.bell.add(&name);
				}
				Ok(false) => {}
				other => return other,
			}
		}
		Ok(false)
	}

	/// Sends the next entries of the log. Each read also checks that the caller may see the run.
	async fn pass_on_log(&mut self, position: u64) -> Result<bool, Fault> {
		if self.checked.is_none_or(|at| at.elapsed() > FRESH) {
			self.check().await?;
		}
		let (slice, over) = self.log_after(position, AT_ONCE).await?;
		if !slice.items.is_empty() {
			let mut text = String::new();
			for entry in &slice.items {
				let data = serde_json::to_string(entry).map_err(Fault::internal)?;
				text.push_str(&sse(&entry.number.to_string(), "log", &data));
			}
			send(&self.out, text).await?;
		}
		if let Opening::Log { id, after } = &mut self.opening {
			*after = slice.through;
			if slice.more {
				self.bell.add(id.as_str());
			}
		}
		Ok(over && !slice.more)
	}

	async fn log_after(&self, position: u64, limit: usize) -> Result<(LogSlice, bool), Fault> {
		let mut rounds = Rounds::default();
		loop {
			let read = async {
				let mut cx = Cx::begin(&self.app, Some(&self.call)).await?;
				let read = cx.log_after(position, limit).await?;
				cx.commit().await?;
				Ok(read)
			};
			match in_time(read).await {
				Err(Fault::Membership(checks)) => rounds.learn(&self.app, Some(&self.call), &checks).await?,
				read => return read,
			}
		}
	}

	fn add(&mut self, workspace: String, position: u64) {
		if !self.lines.contains_key(&workspace) {
			let feed = self.app.feeds.follow(&workspace, &self.bell);
			self.bell.add(&workspace);
			self.lines.insert(workspace, Line { feed, position, look: None });
		}
	}

	/// A workspace that was erased sends no last event.
	async fn still_open(&mut self) -> Result<(), Fault> {
		self.check().await?;
		match &self.opening {
			Opening::Workspace { id, .. } => drop(self.look(id.as_str()).await?),
			Opening::Log { after, .. } => drop(self.log_after(*after, 0).await?),
			Opening::Runtime { .. } => {}
		}
		Ok(())
	}

	/// Asks again who the caller is, and which workspaces the runtime is connected to.
	async fn check(&mut self) -> Result<(), Fault> {
		let started = Instant::now();
		self.app.identity.verify(&self.call.headers, None, false, None).await?;
		if let Some(session) = &self.call.session {
			crate::board::still_signed_in(&self.app, session).await?;
		}
		if let Opening::Runtime { id, stream_id } = &self.opening {
			let (connections, confirmed) = in_time(async {
				let mut cx = Cx::begin(&self.app, Some(&self.call)).await?;
				cx.own_runtime(id).await?;
				let current: Option<StreamDoc> = cx.tx.get(id.as_str()).await?;
				let Some(mut current) = current.filter(|doc| doc.open.as_ref() == Some(stream_id)) else {
					return Err(refuse(ErrorCode::InvalidState, "Another stream took over."));
				};
				let mut connections: Vec<ConnectionDoc> =
					cx.tx.find(Query::default().is("stream", id.as_str())).await?;
				let seen = connections.iter().filter_map(|doc| doc.connection.last_seen_at);
				// The latest of these can go with its workspace.
				let confirmed =
					current.confirmed_at.map(|first| seen.chain(self.confirmed).fold(first, Timestamp::max));
				if confirmed.is_some_and(|at| cx.now_ms() - at.0.as_millisecond() >= AWAY_MS)
					&& crate::outage::read(&mut cx).await?.steady_ms() >= AWAY_MS
				{
					// So a runtime that wakes up hears at once that it needs a new one.
					current.open = None;
					cx.tx.put(&current).await?;
					cx.commit().await?;
					return Err(refuse(
						ErrorCode::InvalidState,
						"The runtime no longer says that it hears this stream.",
					));
				}
				let seen = confirmed.unwrap_or_else(|| cx.time());
				for doc in &mut connections {
					// Each has its own time, because one may be connected again while the stream is open.
					if doc.connection.last_seen_at.is_none_or(|at| at.0 + SEEN <= seen.0) {
						doc.connection.last_seen_at = Some(seen);
						cx.tx.put(doc).await?;
					}
				}
				cx.commit().await?;
				Ok((connections, confirmed))
			})
			.await?;
			self.confirmed = confirmed;
			for doc in connections {
				self.add(doc.connection.workspace_id.to_string(), doc.connection.acknowledged.get());
			}
		}
		self.checked = Some(started);
		Ok(())
	}

	/// What the caller may see now. None if nothing in this workspace is for them any more.
	async fn look(&self, workspace: &str) -> Result<Option<Look>, Fault> {
		let mut rounds = Rounds::default();
		loop {
			match in_time(self.look_once(workspace)).await {
				Err(Fault::Membership(checks)) => rounds.learn(&self.app, Some(&self.call), &checks).await?,
				looked => return looked,
			}
		}
	}

	async fn look_once(&self, workspace: &str) -> Result<Option<Look>, Fault> {
		let at = Instant::now();
		let mut cx = Cx::begin(&self.app, Some(&self.call)).await?;
		let (sight, from, last) = match &self.opening {
			Opening::Workspace { .. } => {
				let who = cx.enter().await?;
				(cx.sight(&who).await?, 0, None)
			}
			Opening::Runtime { id, .. } => {
				cx.load_workspace(workspace).await?;
				let doc: Option<ConnectionDoc> = cx.tx.get(&within(&cx.workspace_id(), id)).await?;
				let doc = doc.ok_or_else(not_found)?;
				if !doc.connected && doc.closing.is_none() {
					return Ok(None);
				}
				let sight = cx.sight_of_runtime(&doc.connection).await?;
				(sight, doc.connection.acknowledged.get(), doc.closing.map(|last| last.get()))
			}
			Opening::Log { .. } => return Ok(None),
		};
		let newest = cx.workspace().sequence;
		cx.commit().await?;
		Ok(Some(Look { sight, at, newest, from, last }))
	}

	/// Sends the next events of one workspace.
	async fn pass_on(&mut self, workspace: &str) -> Result<(), Fault> {
		let Some(line) = self.lines.get(workspace) else { return Ok(()) };
		let found = line.feed.after(&self.app, workspace, line.position).await?;
		let Some(newest) = found.last().map(|doc| doc.event.sequence.get()) else { return Ok(()) };
		if self.checked.is_none_or(|at| at.elapsed() > FRESH) {
			self.check().await?;
		}
		let changed = found.iter().rev().find(|doc| changes_rights(&doc.event.body));
		let changed = changed.map_or(0, |doc| doc.event.sequence.get());
		let look = self.lines.get(workspace).and_then(|line| line.look.as_ref());
		if look.is_none_or(|look| look.at.elapsed() > FRESH || look.newest < changed) {
			let look = self.look(workspace).await?;
			if look.is_none() {
				self.lines.remove(workspace);
				return Ok(());
			}
			if let Some(line) = self.lines.get_mut(workspace) {
				line.look = look;
			}
		}
		let Some(line) = self.lines.get(workspace) else { return Ok(()) };
		let Some(look) = line.look.as_ref() else { return Ok(()) };
		let mut text = String::new();
		let mut taken = Taken { through: line.position, count: 0, bytes: 0 };
		for doc in &found {
			let sequence = doc.event.sequence.get();
			let event = look.sight.of(doc).filter(|_| sequence > look.from);
			let frame = match event {
				Some(event) if self.wants(doc).await? => Some(self.frame(&event)?),
				_ => None,
			};
			let size = frame.as_ref().map(String::len);
			let Some(more) = positions::look(taken, sequence, size, NO_LIMIT, look.last) else { break };
			taken = more;
			text.extend(frame);
		}
		if !text.is_empty() {
			send(&self.out, text).await?;
		}
		if let Some(line) = self.lines.get_mut(workspace) {
			line.position = taken.through;
			if taken.through == newest && found.len() == AT_ONCE {
				self.bell.add(workspace);
			}
		}
		Ok(())
	}

	async fn wants(&self, doc: &EventDoc) -> Result<bool, Fault> {
		let Opening::Workspace { filter, .. } = &self.opening else { return Ok(true) };
		match filter.fits_alone(doc) {
			Some(fits) => Ok(fits),
			None => filter.fits(&mut self.app.store.begin().await?, doc).await,
		}
	}

	fn frame(&self, event: &Event) -> Result<String, Fault> {
		let data = serde_json::to_value(event).map_err(Fault::internal)?;
		let kind = data["type"].as_str().unwrap_or_default();
		let waited = jiff::Timestamp::now().as_millisecond().abs_diff(event.time.0.as_millisecond());
		metrics::histogram!("guild_commit_to_stream_seconds").record(Duration::from_millis(waited));
		Ok(match &self.opening {
			Opening::Workspace { .. } => sse(&String::from(event.sequence), kind, &data.to_string()),
			// Sequences of several workspaces say nothing next to each other.
			_ => sse(event.id.as_str(), kind, &data.to_string()),
		})
	}
}
