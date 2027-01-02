//! Work that no request waits for: leases, offers that nobody took, and push delivery. Each step is
//! one transaction that checks the state it expects, so two replicas that try the same step do it once.

use std::{
	collections::{BTreeMap, BTreeSet, HashMap, hash_map::Entry},
	net::{IpAddr, SocketAddr},
	sync::{Arc, Mutex},
	time::{Duration, Instant},
};

use futures_util::{StreamExt, stream};
use guild_contract::{
	common::{Party, Sequence},
	error::ErrorCode,
	ids::{DeliveryId, Id, RunId, RuntimeId},
	runtime::{Delivery, DeliveryState},
	signing::{ID_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER},
	work::RunState,
};
use guild_rules::{
	leases::Due,
	positions::{self, Room, Taken},
};
use guild_valkey::Signal;
use reqwest::{
	Client,
	dns::{Addrs, Name, Resolve, Resolving},
	redirect,
};
use tokio::{
	sync::{Notify, Semaphore, mpsc::UnboundedReceiver, oneshot},
	task::JoinHandle,
	time::MissedTickBehavior,
};

use crate::{
	app::{PushPolicy, Shared},
	boxed::boxed,
	cx::Cx,
	docs::*,
	due::{AHEAD_MS, Timed},
	fault::Fault,
	memberships::{Check, Rounds, learn, silent},
	meters::MeterDoc,
	org::next,
	store::{Doc, Query},
	vault::random,
	wakes::Wakes,
};

const TICK: Duration = Duration::from_millis(250);
const SWEEP: Duration = Duration::from_secs(15);
/// How often streams look for new events while no signal from another replica can arrive.
const DEAF: Duration = Duration::from_secs(1);
const RENEW: Duration = Duration::from_secs(5);
pub const AT_ONCE: usize = 100;
/// Fewer than the driver's pool has connections by default, so that requests get some too.
const LOOKS_AT_ONCE: usize = 8;
/// In how many workspaces it looks at once for who gets a push.
const NEWS_AT_ONCE: usize = 4;
/// All signals share one connection to Valkey, which takes the next one before it has answered the last.
const SIGNALS_AT_ONCE: usize = 64;
/// How long a step may keep its turn when the database is silent.
const LONGEST_STEP: Duration = Duration::from_secs(12);
/// How long a run is left alone after its document was locked. Its worker tries again within this time.
const AFTER_LOCK: Duration = Duration::from_secs(15);
const BATCH_BYTES: usize = 1 << 20;
const PUSH_TIMEOUT: Duration = Duration::from_secs(10);
/// How much of a receiver's answer is read, and for how long. Nobody looks at it.
const REST_BYTES: usize = 65_536;
const REST_TIME: Duration = Duration::from_secs(1);
/// While an attempt runs, nobody else may start one. Longer than the attempt can take.
pub const ATTEMPT_MS: i64 = 12_000;
const SUSPEND_AFTER_MS: i64 = 24 * 3_600_000;
const LONGEST_RETRY_AFTER: u64 = 3600;

/// Does its share of the background work until the service drains. Requests that are under way then
/// still store events, so it sends or hands over those until `served` says that the last one ended.
pub async fn work(app: Shared, served: oneshot::Receiver<()>) {
	let sender = Sender {
		client: client(app.push),
		busy: Arc::default(),
		looks: Arc::new(Semaphore::new(LOOKS_AT_ONCE)),
		missed: Arc::default(),
		news: Arc::default(),
	};
	let mut signals = app.valkey.as_ref().map(guild_valkey::Valkey::listen);
	let mut draining = app.draining.subscribe();
	let mut renew = interval(RENEW);
	let mut deaf = interval(DEAF);
	app.shards.renew().await;
	let timed = Timed::ALL.map(|timed| tokio::spawn(watch(app.clone(), sender.clone(), timed)));
	tokio::spawn(crate::identity::watch_clears(app.clone()));
	tokio::spawn(crate::nyxid::watch_client(app.clone()));
	tokio::spawn(crate::outage::watch(app.clone()));
	tokio::spawn(crate::outage::ask_nyxid(app.clone()));
	tokio::spawn(crate::memberships::watch(app.clone()));
	tokio::spawn(crate::keys::watch(app.clone()));
	let mut served = tokio::spawn(crate::key_uses::watch(app.clone(), served));
	tokio::spawn(crate::reindex::watch_old_documents(app.clone()));
	tokio::spawn(crate::retention::watch(app.clone()));
	tokio::spawn(crate::erasure::watch(app.clone()));
	let mut leaving = false;
	// It cannot sign a push before.
	tokio::select! {
		() = app.keys.ready() => {}
		_ = &mut served => return app.shards.leave().await,
	}
	let builds = app.builder.as_ref().map(|_| tokio::spawn(crate::builder::work(app.clone())));
	let sweep = tokio::spawn(watch_missed(app.clone(), sender.clone()));
	let (no_more_news, over) = oneshot::channel::<()>();
	let news = tokio::spawn(watch_news(app.clone(), sender.clone(), over));
	// Nothing in this loop waits for the database, because every signal and every stream waits for this loop.
	loop {
		tokio::select! {
			workspaces = app.wakes.take() => announce(&app, &sender, workspaces).await,
			signal = next_signal(&mut signals), if !leaving => match signal {
				Signal::Workspace(workspace) => {
					app.feeds.heard(&workspace);
					if !elsewhere(&app, &workspace) {
						app.due.look_at_all();
						sender.news.add(&workspace);
					}
				}
				Signal::Streams(name) => app.feeds.heard(&name),
				Signal::Shards => if app.shards.renew().await { sender.look_at_all(&app) },
				// It may have missed that another replica gave shards back.
				Signal::Connected => {
					app.feeds.tell_all();
					app.shards.renew().await;
					sender.look_at_all(&app);
				}
			},
			_ = deaf.tick(), if !leaving && app.valkey.as_ref().is_some_and(|v| !v.hears()) => app.feeds.tell_all(),
			_ = renew.tick(), if !leaving => {
				// Another replica may have lost Valkey alone, and then its signals are missing here.
				app.feeds.tell_all();
				if app.shards.renew().await {
					sender.look_at_all(&app);
				}
			}
			() = drained(&mut draining), if !leaving => {
				leaving = true;
				sweep.abort();
				app.shards.leave().await;
			}
			_ = &mut served => break,
		}
	}
	// Without an open request, both ends come at the same moment, and the loop may see this one first.
	if !leaving {
		sweep.abort();
		app.shards.leave().await;
	}
	if let Some(builds) = builds {
		let _ = builds.await;
	}
	let _ = sweep.await;
	announce(&app, &sender, app.wakes.now()).await;
	drop(no_more_news);
	let _ = news.await;
	for timed in timed {
		let _ = timed.await;
	}
	while !sender.busy.lock().expect("no holder panics").is_empty() {
		tokio::time::sleep(Duration::from_millis(20)).await;
	}
}

/// Gets new events of these workspaces on their way.
async fn announce(app: &Shared, sender: &Sender, names: BTreeSet<String>) {
	names.iter().for_each(|name| app.feeds.wake(name));
	let each = |name: String| async move {
		let sent = if name.starts_with(RuntimeId::PREFIX) || name.starts_with(RunId::PREFIX) {
			app.shards.tell_streams(&name).await
		} else if !elsewhere(app, &name) {
			sender.news.add(&name);
			app.shards.tell_streams(&name).await
		} else {
			let told = app.shards.tell(&name).await;
			// If nobody may have heard it, this one does the work itself.
			if !told.unwrap_or(false) {
				sender.news.add(&name);
			}
			told.is_ok()
		};
		// The signal waits until this step is over, so this comes before it.
		if sent && app.valkey.as_ref().is_some_and(guild_valkey::Valkey::hears) {
			app.feeds.expect(&name);
		}
	};
	stream::iter(names).for_each_concurrent(SIGNALS_AT_ONCE, each).await;
}

pub(crate) async fn drained(draining: &mut tokio::sync::watch::Receiver<bool>) {
	let _ = draining.wait_for(|on| *on).await;
}

pub(crate) fn interval(every: Duration) -> tokio::time::Interval {
	let mut interval = tokio::time::interval(every);
	interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
	interval
}

/// Does one kind of timed work. A slow step holds up only others of its kind.
async fn watch(app: Shared, sender: Sender, timed: Timed) {
	let mut draining = app.draining.subscribe();
	let mut tick = interval(TICK);
	let mut held = Held::default();
	loop {
		tokio::select! {
			_ = tick.tick() => {}
			() = held.heard() => {}
			() = drained(&mut draining) => return,
		}
		// It cannot read any work before.
		if app.keys.waits_for().is_some() {
			continue;
		}
		match work_due(&app, &sender, timed, &mut held).await {
			Ok(true) => tick.reset_immediately(),
			Ok(false) => {}
			Err(fault) => {
				app.due.expect(timed, 0);
				report(timed.name(), Err(fault));
			}
		}
	}
}

/// What keeps single steps of one kind, while the others go on.
#[derive(Default)]
struct Held {
	/// When each run was last seen locked. MongoDB keeps what a crashed replica wrote locked for up to a minute
	/// and a half, which can be longer than a lease. No heartbeat gets in until then.
	locked: HashMap<String, Instant>,
	/// What NyxID has to say before each of these steps.
	needs: BTreeMap<String, BTreeSet<Check>>,
	/// One question for all of that. It ends with whether NyxID answered.
	question: Option<JoinHandle<bool>>,
	/// NyxID did not answer the last question, so the next round goes on without it.
	unanswered: bool,
	/// The one that was due first in the last round.
	first: Option<String>,
}

impl Held {
	/// Returns when NyxID has answered, or not in time.
	async fn heard(&mut self) {
		match &mut self.question {
			Some(question) => self.unanswered = !question.await.unwrap_or(false),
			None => std::future::pending().await,
		}
		self.question = None;
	}

	/// Whether the step has to wait for an answer that is on its way.
	fn waits(&self, key: &str) -> bool {
		self.question.is_some() && self.needs.contains_key(key)
	}

	/// Asks for all steps of a round together, and beside the next rounds. However slow NyxID is, it holds up only
	/// the steps that need it.
	fn ask(&mut self, app: &Shared) {
		if self.question.is_none() && !self.needs.is_empty() {
			let (app, all) = (app.clone(), self.needs.values().flatten().cloned().collect());
			self.question = Some(tokio::spawn(async move { learn(&app, None, &all).await.is_ok() }));
		}
	}
}

/// Whether there is more to do at once. A step that failed, or that has to wait for something else, is still the first
/// one in the next round, and is not tried without a pause.
async fn work_due(app: &Shared, sender: &Sender, timed: Timed, held: &mut Held) -> Result<bool, Fault> {
	let now = jiff::Timestamp::now().as_millisecond();
	let hears = app.shards.held().is_some() && app.valkey.as_ref().is_some_and(guild_valkey::Valkey::hears);
	// Nobody else says when there is something new while it hears no signals. So it looks every time then.
	if !app.due.take(timed, now) && hears {
		return Ok(false);
	}
	let mut look = app.store.look().await?;
	let (kind, field) = timed.field();
	// Those that wait come first, and must not hide the others.
	let query = own(app, Query::default().at_most(field, now + AHEAD_MS)).limit(AT_ONCE + held.needs.len());
	let mut found = in_time(look.first_by(kind, field, &query)).await?;
	let later = found.split_off(found.partition_point(|(_, at)| *at <= now));
	if let Some((_, first)) = later.first() {
		app.due.expect(timed, *first);
	}
	if held.question.is_none() {
		// Another replica may have done some of them meanwhile.
		let due: BTreeSet<&str> = found.iter().map(|(key, _)| &**key).collect();
		held.needs.retain(|key, _| due.contains(&**key));
		// What was asked for is gone, so the next one that needs NyxID asks for itself.
		held.unanswered &= !held.needs.is_empty();
	}
	if found.is_empty() {
		return Ok(false);
	}
	let first = found.first().map(|(key, _)| key.clone());
	let more = found.len() >= AT_ONCE && held.first != first;
	held.first = first;
	// There can be more, and a step that fails is still due.
	app.due.expect(timed, 0);
	if timed == Timed::Lease && !in_time(crate::outage::seen(&mut look)).await?.steady() {
		return Ok(false);
	}
	drop(look);
	tracing::debug!(step = timed.name(), count = found.len(), "this is due");
	held.locked.retain(|_, at| at.elapsed() < AFTER_LOCK);
	// Only a schedule cannot do without the answer, so it asks again also while NyxID is silent.
	let asks = !std::mem::take(&mut held.unanswered) && (timed == Timed::Schedule || !silent(app));
	let mut found: Vec<String> = found.into_iter().map(|(key, _)| key).filter(|key| !held.waits(key)).collect();
	if matches!(timed, Timed::Wake | Timed::LateAsk | Timed::Overdue) {
		found = boxed(|| together(app, timed, found, held, asks)).await;
	}
	// One that cannot be done must not keep the others.
	for key in found {
		let done = match timed {
			Timed::Lease if held.locked.contains_key(&key) => Err(Fault::Conflict),
			Timed::Lease => in_time(boxed(|| end_lease(app, &key, asks))).await,
			Timed::Wake | Timed::LateAsk | Timed::Overdue => {
				in_time(boxed(|| its_time_came(app, timed, std::slice::from_ref(&key), asks))).await
			}
			Timed::Telling => boxed(|| crate::blockers::go_on(app, &key, asks)).await,
			Timed::Sweep => in_time(boxed(|| sweep(app, &key, asks))).await,
			Timed::Queue => in_time(boxed(|| crate::queues::go_on(app, &key, asks))).await,
			Timed::Schedule => in_time(boxed(|| crate::triggers::fire(app, &key, asks))).await,
			// A stored batch whose next attempt is due. Once that starts, the batch is not due any more.
			Timed::Retry => {
				start(app, sender, &key);
				Ok(())
			}
		};
		if let Err(Fault::Membership(checks) | Fault::Wish(checks)) = &done
			&& asks
		{
			held.needs.entry(key).or_default().extend(checks.iter().cloned());
			continue;
		}
		held.needs.remove(&key);
		if timed == Timed::Lease && matches!(done, Err(Fault::Conflict)) && is_locked(app, &key).await {
			held.locked.insert(key, Instant::now());
		}
		report(timed.name(), done);
	}
	held.ask(app);
	Ok(more)
}

async fn next_signal(signals: &mut Option<UnboundedReceiver<Signal>>) -> Signal {
	match signals {
		Some(signals) => match signals.recv().await {
			Some(signal) => signal,
			None => std::future::pending().await,
		},
		None => std::future::pending().await,
	}
}

/// Whether the workspace's shard is known to belong to another replica, or to none yet.
pub(crate) fn elsewhere(app: &Shared, workspace: &str) -> bool {
	app.shards.held().is_some_and(|held| !held.contains(&guild_valkey::shard_of(workspace)))
}

/// Narrows a search to this replica's share.
pub(crate) fn own(app: &Shared, query: Query) -> Query {
	match app.shards.held() {
		Some(held) => query.one_of("shard", held.into_iter().map(i64::from)),
		None => query,
	}
}

pub(crate) fn report(step: &str, outcome: Result<(), Fault>) {
	match outcome {
		// Someone else took the step. The next round looks again.
		Ok(()) | Err(Fault::Conflict) => {}
		// It was erased a moment ago.
		Err(Fault::Refused(refusal)) if refusal.code == ErrorCode::NotFound => {
			tracing::debug!(step, "the workspace is gone");
		}
		Err(Fault::Refused(refusal)) if refusal.code == ErrorCode::IdentityUnavailable => {
			tracing::warn!(step, "NyxID does not answer");
		}
		Err(Fault::Membership(_) | Fault::Wish(_)) => tracing::warn!(step, "NyxID does not answer"),
		Err(Fault::Unreachable) => tracing::warn!(step, "the database does not answer"),
		Err(fault) => tracing::error!(step, ?fault, "background work failed"),
	}
}

pub(crate) async fn in_time<T>(step: impl Future<Output = Result<T, Fault>>) -> Result<T, Fault> {
	tokio::time::timeout(LONGEST_STEP, step).await.unwrap_or(Err(Fault::Unreachable))
}

/// Whether another transaction holds this run. This one ends without a commit.
async fn is_locked(app: &Shared, key: &str) -> bool {
	let held = [(RunDoc::NAME, key.to_owned())];
	matches!(in_time(app.store.begin_holding(&held)).await, Err(Fault::Conflict))
}

/// A lost lease counts as an attempt, except if the agent's owner may not work here any more. For that, NyxID
/// must have said so. Without its answer this is an ordinary end.
async fn end_lease(app: &Shared, key: &str, asks: bool) -> Result<(), Fault> {
	let _turn = app.turns.take(workspace_of(key)).await;
	let mut cx = Cx::begin(app, None).await?;
	cx.asks = asks;
	cx.load_workspace(workspace_of(key)).await?;
	let Some(mut run) = cx.tx.get::<RunDoc>(key).await? else { return Ok(()) };
	let Some(until) = run.run.lease_expires_at.filter(|_| run.run.state == RunState::Active) else { return Ok(()) };
	let outages = crate::outage::read(&mut cx).await?;
	match outages.due(&run, until.0.as_millisecond() - cx.now_ms()) {
		Due::Wait => return Ok(()),
		Due::Extend { left_ms } => {
			run.run.lease_expires_at = Some(cx.after_ms(left_ms));
			run.extra_lease_for = outages.latest().cloned();
			cx.tx.put(&run).await?;
			return cx.commit().await;
		}
		Due::End => {}
	}
	let agent: Option<AgentDoc> = match &run.run.holder {
		Party::Agent(id) => cx.tx.get(&within(&cx.workspace_id(), id)).await?,
		Party::Member(_) => None,
	};
	let refused = match cx.without_access(agent.as_slice()).await {
		// NyxID does not say it.
		Err(Fault::Membership(_)) if !asks => false,
		Err(Fault::Refused(_)) => false,
		refused => !refused?.is_empty(),
	};
	cx.expire(&run, !refused).await?;
	cx.commit().await
}

/// Thousands of offers in one workspace can be due at the same moment. All that are due in a workspace go in one step, so
/// that the other workspaces do not wait for each of them. Returns those that have to go alone.
async fn together(app: &Shared, timed: Timed, found: Vec<String>, held: &mut Held, asks: bool) -> Vec<String> {
	let mut of_each: BTreeMap<String, Vec<String>> = BTreeMap::new();
	for key in found {
		of_each.entry(workspace_of(&key).to_owned()).or_default().push(key);
	}
	let mut alone = vec![];
	for keys in of_each.into_values() {
		if keys.len() == 1 {
			alone.extend(keys);
			continue;
		}
		match in_time(boxed(|| its_time_came(app, timed, &keys, asks))).await {
			Ok(()) => held.needs.retain(|key, _| !keys.contains(key)),
			// Nothing of the step is stored. Whichever cannot be done says so when it goes alone.
			Err(fault) => {
				if matches!(fault, Fault::Unreachable) {
					report(timed.name(), Err(fault));
				}
				alone.extend(keys);
			}
		}
	}
	alone
}

/// Work items or asks of one workspace waited for this moment.
async fn its_time_came(app: &Shared, timed: Timed, keys: &[String], asks: bool) -> Result<(), Fault> {
	let workspace = workspace_of(&keys[0]);
	let _turn = app.turns.take(workspace).await;
	let mut cx = Cx::begin(app, None).await?;
	cx.asks = asks;
	cx.load_workspace(workspace).await?;
	for key in keys {
		match timed {
			Timed::LateAsk => cx.ask_is_late(key).await?,
			Timed::Overdue => cx.is_overdue(key).await?,
			_ => _ = cx.recheck.insert(key.clone()),
		}
	}
	cx.commit().await
}

/// A limit on a period was reached, or the workspace was stopped. The claim already refuses more, so holding
/// the queue can take several steps, however long it is. The end of either goes the same way.
async fn sweep(app: &Shared, key: &str, asks: bool) -> Result<(), Fault> {
	let workspace = workspace_of(key);
	let _turn = app.turns.take(workspace).await;
	let mut cx = Cx::begin(app, None).await?;
	cx.asks = asks;
	cx.load_workspace(workspace).await?;
	let Some(mut meter) = cx.tx.get::<MeterDoc>(key).await? else { return Ok(()) };
	let Some(last) = meter.sweep.take() else { return Ok(()) };
	let queued = Query::default().is("queued", workspace).after(Some(last.clone())).limit(AT_ONCE);
	let queued = cx.tx.keys_of::<ItemDoc>(queued).await?;
	let more = cx.tell_held_asks().await?;
	if queued.len() == AT_ONCE || more {
		meter.sweep = Some(queued.last().cloned().unwrap_or(last));
	}
	cx.tx.put(&meter).await?;
	cx.recheck.extend(queued);
	cx.commit().await
}

#[derive(Clone)]
struct Sender {
	client: Client,
	/// Connections that a task of this process is sending to, and whether it must look once more.
	busy: Arc<Mutex<HashMap<String, bool>>>,
	/// However many connections are behind, only so many read their next events at once. Nobody holds a place
	/// while a receiver answers, so a slow one keeps only itself waiting.
	looks: Arc<Semaphore>,
	/// Signals may have been lost, so somebody has to look at every connection.
	missed: Arc<Notify>,
	/// Workspaces in which there may be something to push.
	news: Arc<Wakes>,
}

impl Sender {
	/// Signals may have been lost, or this replica has more to do now.
	fn look_at_all(&self, app: &Shared) {
		app.due.look_at_all();
		self.missed.notify_one();
	}
}

/// Something was stored in this workspace. A connection with an attempt under way, or that waits for the next
/// one, needs nothing. Whoever ends the attempt looks again, and so does the timed work.
async fn push(app: &Shared, sender: &Sender, workspace: &str) -> Result<(), Fault> {
	let mut after = None;
	loop {
		let mut look = app.store.look().await?;
		let here = Query::default().is("deliver", workspace).without("retry").after(after).limit(AT_ONCE);
		let page = in_time(look.keys(ConnectionDoc::NAME, &here)).await?;
		drop(look);
		page.iter().for_each(|key| start(app, sender, key));
		if page.len() < AT_ONCE {
			return Ok(());
		}
		after = page.into_iter().last();
	}
}

/// Looks for pushes wherever something is new. Once nothing more can come, it ends with the last of them.
async fn watch_news(app: Shared, sender: Sender, mut over: oneshot::Receiver<()>) {
	loop {
		let workspaces = tokio::select! {
			biased;
			workspaces = sender.news.take() => workspaces,
			_ = &mut over => return,
		};
		let each = async |workspace: String| report("push", push(&app, &sender, &workspace).await);
		stream::iter(workspaces).for_each_concurrent(NEWS_AT_ONCE, each).await;
	}
}

async fn watch_missed(app: Shared, sender: Sender) {
	let mut tick = interval(SWEEP);
	loop {
		tokio::select! {
			_ = tick.tick() => {}
			() = sender.missed.notified() => tick.reset(),
		}
		report("sweep", missed(&app, &sender).await);
	}
}

/// Every connection with events that nobody sent, in case a signal was lost.
async fn missed(app: &Shared, sender: &Sender) -> Result<(), Fault> {
	let mut after = None;
	loop {
		let mut look = app.store.look().await?;
		let open = own(app, Query::default().is("open", 1).without("retry")).after(after).limit(AT_ONCE);
		let page: Vec<ConnectionDoc> = in_time(look.find(open)).await?;
		let workspaces = page.iter().map(|doc| doc.connection.workspace_id.to_string()).collect();
		// After the connections, so that no event is missed that they do not know.
		let workspaces: Vec<WorkspaceDoc> = in_time(look.find(Query::default().among(workspaces))).await?;
		drop(look);
		let last: HashMap<_, _> =
			workspaces.iter().map(|doc| (&doc.workspace.id, Sequence::new(doc.sequence))).collect();
		for doc in &page {
			if last.get(&doc.connection.workspace_id) > Some(&Some(doc.connection.acknowledged)) {
				start(app, sender, &doc.key());
			}
		}
		if page.len() < AT_ONCE {
			return Ok(());
		}
		after = page.last().map(Doc::key);
	}
}

/// Sends to this connection until nothing is left. If a task does so already, it looks once more.
fn start(app: &Shared, sender: &Sender, key: &str) {
	match sender.busy.lock().expect("no holder panics").entry(key.to_owned()) {
		Entry::Occupied(mut busy) => {
			busy.insert(true);
			return;
		}
		Entry::Vacant(free) => free.insert(false),
	};
	let (app, sender, key) = (app.clone(), sender.clone(), key.to_owned());
	tokio::spawn(async move {
		loop {
			match deliver(&app, &sender, &key).await {
				Ok(true) => {}
				Err(Fault::Conflict) => tokio::time::sleep(Duration::from_millis(20)).await,
				other => {
					report("delivery", other.map(|_| ()));
					let mut busy = sender.busy.lock().expect("no holder panics");
					if busy.get(&key) != Some(&true) {
						busy.remove(&key);
						break;
					}
					busy.insert(key.clone(), false);
				}
			}
		}
	});
}

struct Ready {
	url: String,
	batch: Batch,
	runtime: String,
	secrets: Vec<String>,
}

/// Sends one batch. Returns whether there may be more to send now.
async fn deliver(app: &Shared, sender: &Sender, key: &str) -> Result<bool, Fault> {
	let mut rounds = Rounds::default();
	let next = loop {
		let place = sender.looks.acquire().await.expect("nobody closes it");
		let next = in_time(prepare(app, key)).await;
		drop(place);
		match next {
			Err(Fault::Membership(checks)) => rounds.learn(app, None, &checks).await?,
			other => break other?,
		}
	};
	let ready = match next {
		Next::Nothing => return Ok(false),
		Next::Skipped => return Ok(true),
		Next::Send(ready) => ready,
	};
	let at = jiff::Timestamp::now().as_second();
	let id = ready.batch.id.as_str();
	let mut signatures = vec![];
	for sealed in &ready.secrets {
		signatures.push(app.secret::<RuntimeDoc>(&ready.runtime, sealed).await?.sign(
			id,
			at,
			ready.batch.body.as_bytes(),
		));
	}
	let signatures = signatures.join(" ");
	let sent = sender
		.client
		.post(&ready.url)
		.header("content-type", "application/cloudevents-batch+json")
		.header(ID_HEADER, id)
		.header(TIMESTAMP_HEADER, at.to_string())
		.header(SIGNATURE_HEADER, signatures)
		.body(ready.batch.body.clone())
		.send()
		.await;
	let (accepted, retry_after) = match &sent {
		Ok(response) => {
			let wait = response.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
			let respected = matches!(response.status().as_u16(), 429 | 503);
			(response.status().is_success(), wait.filter(|_| respected))
		}
		Err(_) => (false, None),
	};
	let status = sent.as_ref().ok().map(|response| response.status().as_u16());
	let result = if accepted { "accepted" } else { status.map_or("no_answer", |_| "refused") };
	metrics::counter!("guild_pushes_total", "result" => result).increment(1);
	if !accepted {
		// The metric names nobody. This is the id of the workspace and of the runtime.
		tracing::warn!(connection = key, status, "a push was not accepted");
	}
	let (settled, ()) = tokio::join!(in_time(settle(app, key, &ready.batch.id, accepted, retry_after)), finish(sent));
	settled
}

/// Reads the rest of the answer. A connection with something left on it cannot take the next push.
async fn finish(sent: reqwest::Result<reqwest::Response>) {
	let Ok(mut answer) = sent else { return };
	let read = async {
		let mut bytes = 0;
		while let Ok(Some(part)) = answer.chunk().await {
			bytes += part.len();
			if bytes > REST_BYTES {
				break;
			}
		}
	};
	let _ = tokio::time::timeout(REST_TIME, read).await;
}

enum Next {
	Nothing,
	/// The next events are not for this runtime. The position moved past them.
	Skipped,
	Send(Ready),
}

/// Finds the batch to send. A new one is stored before its first attempt.
async fn prepare(app: &Shared, key: &str) -> Result<Next, Fault> {
	let mut cx = Cx::begin(app, None).await?;
	let Some(mut doc) = cx.tx.get::<ConnectionDoc>(key).await? else { return Ok(Next::Nothing) };
	let stopped = !doc.connected && doc.closing.is_none() || doc.connection.delivery_state == DeliveryState::Suspended;
	if stopped || doc.next_attempt_ms > cx.now_ms() {
		return Ok(Next::Nothing);
	}
	let runtime = cx.tx.get::<RuntimeDoc>(doc.connection.runtime_id.as_str()).await?;
	let runtime = runtime.ok_or_else(|| Fault::Internal("a connection has no runtime".into()))?;
	let runtime_id = runtime.runtime.id.to_string();
	let Delivery::Push { url, max_batch } = runtime.runtime.delivery else { return Ok(Next::Nothing) };
	let now = cx.now_ms();
	let secrets =
		runtime.secrets.into_iter().filter(|s| s.expires_ms.is_none_or(|at| at > now)).map(|s| s.sealed).collect();
	let sight = cx.sight_of_runtime(&doc.connection).await?;
	let withheld = sight.withheld();
	let stored = doc.batch.clone().filter(|_| positions::waits(doc.position()));
	let stored = stored.filter(|b| b.scopes == doc.connection.scopes && b.withheld == withheld);
	if let Some(batch) = stored {
		doc.next_attempt_ms = now + ATTEMPT_MS;
		cx.tx.put(&doc).await?;
		cx.commit().await?;
		return Ok(Next::Send(Ready { url, batch, runtime: runtime_id, secrets }));
	}
	let workspace = &doc.connection.workspace_id;
	let position = String::from(doc.connection.acknowledged);
	let after = Query::default().is("workspace", workspace.as_str()).after(Some(within(workspace, position)));
	let events: Vec<EventDoc> = cx.tx.find(after.limit(AT_ONCE)).await?;
	let room = Room { count: max_batch.map_or(AT_ONCE, |n| n as usize), bytes: BATCH_BYTES };
	let closing = doc.closing.map(Sequence::get);
	// The brackets around the bodies, which have a comma each.
	let mut taken = Taken { through: doc.connection.acknowledged.get(), count: 0, bytes: 2 };
	let (mut bodies, mut through, mut oldest) = (Vec::new(), None, None);
	for event in events {
		let sequence = event.event.sequence;
		let shown = sight.of(&event);
		let body = shown.as_ref().map(serde_json::to_string).transpose().map_err(Fault::internal)?;
		let size = body.as_ref().map(|body| body.len() + 1);
		let Some(more) = positions::look(taken, sequence.get(), size, room, closing) else { break };
		(taken, through) = (more, Some(sequence));
		if let (Some(event), Some(body)) = (shown, body) {
			bodies.push(body);
			oldest.get_or_insert(event.time.0);
		}
	}
	let Some(through) = through else {
		let done = doc.batch.take().is_some();
		if done || doc.next_attempt_ms > 0 {
			doc.next_attempt_ms = 0;
			cx.tx.put(&doc).await?;
			cx.commit().await?;
		}
		return Ok(Next::Nothing);
	};
	if bodies.is_empty() {
		doc.reach(through);
		cx.tx.put(&doc).await?;
		cx.commit().await?;
		return Ok(Next::Skipped);
	}
	let id: DeliveryId = cx.id();
	let (scopes, body) = (doc.connection.scopes.clone(), format!("[{}]", bodies.join(",")));
	let batch = Batch { id, through, scopes, withheld, body };
	if let Some(oldest) = oldest.filter(|_| doc.failures == 0) {
		let waited = Duration::from_millis(now.abs_diff(oldest.as_millisecond()));
		metrics::histogram!("guild_commit_to_send_seconds").record(waited);
	}
	doc.batch = Some(batch.clone());
	doc.next_attempt_ms = now + ATTEMPT_MS;
	cx.tx.put(&doc).await?;
	cx.commit().await?;
	Ok(Next::Send(Ready { url, batch, runtime: runtime_id, secrets }))
}

/// Records how an attempt ended, unless something newer replaced the batch meanwhile.
async fn settle(
	app: &Shared,
	key: &str,
	id: &DeliveryId,
	accepted: bool,
	retry_after: Option<u64>,
) -> Result<bool, Fault> {
	for _ in 0..10 {
		let mut cx = Cx::begin(app, None).await?;
		let Some(mut doc) = cx.tx.get::<ConnectionDoc>(key).await? else { return Ok(false) };
		let Some(batch) = doc.batch.clone().filter(|b| b.id == *id) else {
			if doc.batch.is_none() && doc.next_attempt_ms > 0 {
				// The position moved during this attempt, and now the next one may start.
				doc.next_attempt_ms = 0;
				cx.tx.put(&doc).await?;
				cx.commit().await?;
			}
			return Ok(true);
		};
		if accepted {
			doc.reach(batch.through);
			doc.connection.last_acknowledged_at = Some(cx.time());
			doc.connection.last_seen_at = Some(cx.time());
			doc.connection.delivery_state = DeliveryState::Healthy;
			(doc.failures, doc.failing_since_ms, doc.next_attempt_ms) = (0, None, 0);
		} else {
			let since = *doc.failing_since_ms.get_or_insert(cx.now_ms());
			doc.failures += 1;
			let wait = retry_after.map_or_else(|| delay_ms(doc.failures), |s| s.min(LONGEST_RETRY_AFTER) as i64 * 1000);
			doc.next_attempt_ms = cx.now_ms() + wait;
			doc.connection.delivery_state = DeliveryState::Retrying;
			// A runtime that was disconnected gets no more attempts. Any other one is suspended.
			let given_up = cx.now_ms() - since >= SUSPEND_AFTER_MS;
			if given_up && doc.closing.take().is_some() {
				doc.batch = None;
			} else if given_up {
				doc.connection.delivery_state = DeliveryState::Suspended;
				doc.connection.revision = next(doc.connection.revision);
				cx.load_workspace(doc.connection.workspace_id.as_str()).await?;
				cx.connection_changed(&doc).await?;
			}
		}
		cx.tx.put(&doc).await?;
		match cx.commit().await {
			Err(Fault::Conflict) => tokio::time::sleep(Duration::from_millis(20)).await,
			other => return other.map(|()| accepted),
		}
	}
	Err(Fault::Conflict)
}

/// 1, 2, 4 and so on up to 128 seconds, then 300, each with up to a fifth added.
fn delay_ms(failures: u32) -> i64 {
	let seconds = if failures > 8 { 300 } else { 1 << (failures.max(1) - 1) };
	seconds * 1000 + seconds * 200 * i64::from(random::<1>()[0]) / 255
}

fn client(policy: PushPolicy) -> Client {
	let client = Client::builder().redirect(redirect::Policy::none()).timeout(PUSH_TIMEOUT).no_proxy();
	let client = client.dns_resolver(Arc::new(Checked(policy)));
	client.build().expect("the client settings are fixed")
}

/// Gives the connection only addresses that it checked, so a name cannot change between the check and
/// the use.
struct Checked(PushPolicy);

impl Resolve for Checked {
	fn resolve(&self, name: Name) -> Resolving {
		let local = self.0 == PushPolicy::Local && name.as_str() == "localhost";
		Box::pin(async move {
			let found: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
			if found.is_empty() || !found.iter().all(|a| if local { a.ip().is_loopback() } else { is_public(a.ip()) }) {
				return Err("the name resolves to an address that is not allowed".into());
			}
			Ok(Box::new(found.into_iter()) as Addrs)
		})
	}
}

fn is_public(ip: IpAddr) -> bool {
	match ip {
		IpAddr::V4(ip) => {
			let [a, b, c, _] = ip.octets();
			!(ip.is_private()
				|| ip.is_loopback()
				|| ip.is_link_local()
				|| ip.is_documentation()
				|| a == 0
				|| a >= 224
				|| a == 100 && (64..128).contains(&b)
				|| a == 192 && b == 0 && c == 0
				|| a == 192 && b == 88 && c == 99
				|| a == 198 && (18..20).contains(&b))
		}
		// Global unicast, without the blocks that wrap an IPv4 address or are for examples.
		IpAddr::V6(ip) => {
			let [a, b, ..] = ip.segments();
			a & 0xe000 == 0x2000 && a != 0x2002 && !(a == 0x2001 && (b < 0x200 || b == 0xdb8)) && a != 0x3fff
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn only_public_addresses_pass() {
		for ip in ["8.8.8.8", "1.1.1.1", "2606:4700::1111"] {
			assert!(is_public(ip.parse().unwrap()), "{ip}");
		}
		let refused = [
			"127.0.0.1",
			"10.0.0.1",
			"172.16.0.1",
			"192.168.1.1",
			"169.254.169.254",
			"100.64.0.1",
			"0.0.0.0",
			"192.0.0.8",
			"198.18.0.1",
			"203.0.113.5",
			"224.0.0.1",
			"255.255.255.255",
			"::1",
			"::",
			"fe80::1",
			"fd00::1",
			"::ffff:127.0.0.1",
			"::ffff:8.8.8.8",
			"64:ff9b::7f00:1",
			"2002:7f00:1::",
			"2001:db8::1",
			"ff02::1",
		];
		for ip in refused {
			assert!(!is_public(ip.parse().unwrap()), "{ip}");
		}
	}

	/// Answers every connection with this, and counts them.
	async fn listen(answer: String) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
		use tokio::io::{AsyncReadExt, AsyncWriteExt};
		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let (port, count) = (listener.local_addr().unwrap().port(), Arc::<std::sync::atomic::AtomicUsize>::default());
		let counted = count.clone();
		tokio::spawn(async move {
			while let Ok((mut stream, _)) = listener.accept().await {
				counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
				let _ = stream.read(&mut [0; 4096]).await;
				let _ = stream.write_all(answer.as_bytes()).await;
			}
		});
		(port, count)
	}

	/// The name is fine when the runtime is created, and leads here when the push is sent.
	#[tokio::test]
	async fn a_name_that_leads_to_this_machine_gets_no_connection() {
		let (port, count) = listen("HTTP/1.1 204 No Content\r\n\r\n".into()).await;
		let send = async |policy| client(policy).post(format!("http://localhost:{port}/")).body("x").send().await;
		let refused = send(PushPolicy::Public).await.unwrap_err();
		assert!(format!("{refused:?}").contains("not allowed"), "{refused:?}");
		assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 0);
		assert_eq!(send(PushPolicy::Local).await.unwrap().status(), 204, "the test itself works");
	}

	#[tokio::test]
	async fn a_redirect_is_not_followed() {
		let (elsewhere, count) = listen("HTTP/1.1 204 No Content\r\n\r\n".into()).await;
		for status in [301, 302, 303, 307, 308] {
			let there = format!("http://127.0.0.1:{elsewhere}/");
			let (port, _) =
				listen(format!("HTTP/1.1 {status} Go\r\nlocation: {there}\r\ncontent-length: 0\r\n\r\n")).await;
			let sent = client(PushPolicy::Local).post(format!("http://127.0.0.1:{port}/")).body("x").send().await;
			assert_eq!(sent.unwrap().status(), status);
		}
		assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 0);
	}

	#[test]
	fn waits_grow_to_five_minutes() {
		for (failures, seconds) in [(1, 1), (2, 2), (8, 128), (9, 300), (50, 300)] {
			let wait = delay_ms(failures);
			assert!((seconds * 1000..=seconds * 1200).contains(&wait), "{failures}: {wait}");
		}
	}
}
