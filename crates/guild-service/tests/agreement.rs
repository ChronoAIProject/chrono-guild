//! Runs go on while MongoDB is away, and never after someone has ended them. Decision 10, part 2.

mod support;

use std::{
	collections::BTreeMap,
	sync::{
		Arc, Mutex,
		atomic::{AtomicUsize, Ordering},
	},
	time::{Duration, Instant},
};

use guild_client::{
	Client, Error, Held, Kept,
	contract::{common::*, error::ErrorCode, org::StopWorkspace, runtime::Delivery, work::*},
};
use serde_json::{Value, json};
use support::{nyxid::NyxId, *};
use tokio::task::{JoinHandle, JoinSet};

const LEASE: u32 = 60;

/// Each replica has its own way to MongoDB and to Valkey.
struct Setup {
	valkeys: Valkeys,
	guild: Guild,
	database: Vec<Line>,
	cache: Vec<Line>,
	office: Office,
	/// How many copies Guild believes that Valkey has.
	copies: usize,
}

impl Setup {
	async fn new(replicas: usize, valkeys: Valkeys, copies: usize) -> Outcome<Self> {
		let mut guild = Guild::start(0).await?;
		let (mut database, mut cache) = (vec![], vec![]);
		for _ in 0..replicas {
			add(&mut guild, &mut database, &mut cache, valkeys.ports[0], copies).await?;
		}
		let office = Office::open(&guild, &Receiver::start().await?, 2, 30).await?;
		// Each replica reads every 2 seconds who else is there.
		seconds(5).await;
		Ok(Self { valkeys, guild, database, cache, office, copies })
	}

	/// One Valkey with one copy.
	async fn usual(replicas: usize) -> Outcome<Self> {
		Self::new(replicas, Valkeys::start(2, 1).await?, 1).await
	}

	async fn add(&mut self, server: usize) -> Outcome {
		let server = self.valkeys.ports[server];
		add(&mut self.guild, &mut self.database, &mut self.cache, server, self.copies).await
	}

	/// A new replica that has the database and does not reach Valkey.
	async fn add_cut_off(&mut self) -> Outcome {
		let to_cache = Line::to(self.valkeys.ports[0]).await?;
		to_cache.set(false);
		self.guild.settings.insert(0, ("GUILD_VALKEY_URL", Valkeys::url(&to_cache)));
		self.guild.settings.retain({
			let mut first = true;
			move |(name, _)| *name != "GUILD_VALKEY_URL" || std::mem::take(&mut first)
		});
		self.guild.add().await?;
		self.database.push(Line::to(mongodb_port()).await?);
		self.cache.push(to_cache);
		Ok(())
	}

	/// The runtime at one replica, with little patience.
	fn worker(&self, replica: usize, agent: usize) -> Client {
		impatient(&self.guild.replicas[replica].url, "dev-service-svc").as_agent(&self.office.agents[agent].id)
	}

	/// The replicas that have not crashed.
	fn alive(&self) -> Vec<usize> {
		(0..self.guild.replicas.len()).filter(|n| !self.guild.replicas[*n].crashed()).collect()
	}

	async fn start(&self) -> Outcome<Held> {
		let item = self.office.assign(0).await?;
		let (worker, id) = (self.office.worker(0), &self.office.workspace.id);
		Ok(Held::from(&worker.claim_work_item(id, &item.id, &claim(Some(LEASE)), &random()).await?))
	}

	fn watch(&self, run: &Held) -> Watch {
		Watch::on((0..self.guild.replicas.len()).map(|n| self.worker(n, 0)).collect(), run)
	}

	fn everyone_loses_the_database(&self) {
		self.database.iter().for_each(|line| line.hold(Stall::Everything));
	}

	fn the_database_is_back(&self) {
		self.database.iter().for_each(|line| line.hold(Stall::Nothing));
	}

	/// Until this replica has said that the run goes on although MongoDB is away.
	async fn away(&self, watch: &Watch, replicas: &[usize]) -> Outcome {
		let begun = Instant::now();
		until("the run goes on without MongoDB", 30, async || {
			Ok(replicas.iter().all(|n| watch.went_on(*n, begun) > 0).then_some(()))
		})
		.await
	}

	/// Ends the run at one replica. Returns when it was over for certain.
	async fn submit(&self, replica: usize, run: &Held) -> Outcome<Instant> {
		let (worker, key) = (self.worker(replica, 0), random());
		until("the result is stored", 45, async || match worker.submit_run(run, &result(), &key).await {
			Ok(_) => Ok(Some(Instant::now())),
			Err(error) if error.repeat().is_some() => Ok(None),
			Err(error) => Err(error.into()),
		})
		.await
	}

	async fn stored(&self, run: &Held) -> Outcome<Value> {
		let found = self.guild.all("runs").await?.into_iter().find(|doc| doc["run"]["id"] == run.run_id.as_str());
		Ok(found.ok_or("the run is stored")?)
	}
}

async fn add(
	guild: &mut Guild,
	database: &mut Vec<Line>,
	cache: &mut Vec<Line>,
	server: u16,
	copies: usize,
) -> Outcome {
	let (to_database, to_cache) = (Line::to(mongodb_port()).await?, Line::to(server).await?);
	guild.settings = [
		("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", to_database.port)),
		("GUILD_VALKEY_URL", Valkeys::url(&to_cache)),
		("GUILD_VALKEY_COPIES", copies.to_string()),
	]
	.into_iter()
	.chain(
		guild.settings.drain(..).filter(|(name, _)| !name.starts_with("GUILD_VALKEY") && *name != "GUILD_MONGODB_URL"),
	)
	.collect();
	guild.add().await?;
	guild.settings.retain(|(name, _)| *name != "GUILD_MONGODB_URL");
	database.push(to_database);
	cache.push(to_cache);
	Ok(())
}

fn impatient(url: &str, token: &str) -> Client {
	let http = reqwest::Client::builder().timeout(Duration::from_millis(1500)).build().unwrap();
	Client::new(http, url, Some(guild_client::Credential::Bearer(token.into())))
}

fn result() -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

#[derive(Clone, Debug, PartialEq)]
enum Answer {
	Stored,
	GoesOn,
	Refused(ErrorCode),
	/// The worker tries again and believes nothing new.
	Unclear,
}

async fn beat(worker: &Client, run: &Held) -> Answer {
	match worker.keep_run(run, &Heartbeat::default()).await {
		Ok(Kept::Stored(stored)) if stored.state == RunState::Active => Answer::Stored,
		Ok(Kept::Stored(_)) => Answer::Refused(ErrorCode::StaleFence),
		Ok(Kept::Unstored(said)) => {
			assert_eq!((&said.run_id, said.fence, said.state), (&run.run_id, run.fence, RunState::Active));
			Answer::GoesOn
		}
		Err(error) if error.repeat().is_some() => Answer::Unclear,
		Err(error) => Answer::Refused(code(&error).unwrap_or_else(|| panic!("{error}"))),
	}
}

fn code(error: &Error) -> Option<ErrorCode> {
	error.code()
}

/// The replica, when the heartbeat was sent, how long the answer took, and the answer.
type Heard = (usize, Instant, Duration, Answer);

/// Asks each replica all the time whether a run goes on.
struct Watch {
	heard: Arc<Mutex<Vec<Heard>>>,
	tasks: Vec<JoinHandle<()>>,
}

impl Watch {
	fn on(workers: Vec<Client>, run: &Held) -> Self {
		let heard = Arc::<Mutex<Vec<_>>>::default();
		let ask = |(n, worker): (usize, Client)| {
			let (heard, run) = (heard.clone(), run.clone());
			tokio::spawn(async move {
				loop {
					let sent = Instant::now();
					let answer = beat(&worker, &run).await;
					heard.lock().unwrap().push((n, sent, sent.elapsed(), answer));
					tokio::time::sleep(Duration::from_millis(40)).await;
				}
			})
		};
		let tasks = workers.into_iter().enumerate().map(ask).collect();
		Self { heard, tasks }
	}

	/// The answers of one replica to what was sent after this moment.
	fn after(&self, replica: usize, moment: Instant) -> Vec<(Duration, Answer)> {
		let heard = self.heard.lock().unwrap();
		let after = heard.iter().filter(|(n, sent, ..)| *n == replica && *sent > moment);
		after.map(|(_, _, took, answer)| (*took, answer.clone())).collect()
	}

	fn went_on(&self, replica: usize, moment: Instant) -> usize {
		self.after(replica, moment).iter().filter(|(_, answer)| *answer == Answer::GoesOn).count()
	}

	/// How often anyone said after this moment that the run goes on, without MongoDB.
	fn wrong(&self, moment: Instant) -> usize {
		(0..self.tasks.len()).map(|n| self.went_on(n, moment)).sum()
	}
}

impl Drop for Watch {
	fn drop(&mut self) {
		self.tasks.iter().for_each(JoinHandle::abort);
	}
}

async fn seconds(seconds: u64) {
	tokio::time::sleep(Duration::from_secs(seconds)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_goes_on_only_when_everyone_has_lost_the_database() -> Outcome {
	let setup = Setup::usual(2).await?;
	let run = setup.start().await?;
	let watch = setup.watch(&run);
	seconds(1).await;
	let begun = Instant::now();
	setup.database[0].hold(Stall::Everything);
	until("the first one is not ready", 25, async || {
		Ok((setup.guild.replicas[0].readiness().await?.0 == 503).then_some(()))
	})
	.await?;
	tokio::time::sleep(Duration::from_secs(20).saturating_sub(begun.elapsed())).await;
	assert_eq!(watch.wrong(begun), 0, "one replica still has the database");
	assert_eq!(setup.guild.replicas[1].readiness().await?.0, 200);
	assert_eq!(watch.after(1, begun).last().unwrap().1, Answer::Stored);

	setup.database[1].hold(Stall::Everything);
	setup.away(&watch, &[0, 1]).await?;
	for replica in &setup.guild.replicas {
		assert_eq!(replica.readiness().await?, (200, r#"{"status":"degraded"}"#.into()));
	}
	// Only the holder, with the right fence, and only if it accepts that nothing is stored.
	let worker = setup.worker(0, 0);
	assert_eq!(beat(&worker, &run).await, Answer::GoesOn);
	let unstored = worker.heartbeat_run(&run, &Heartbeat::default()).await.unwrap_err();
	assert!(unstored.repeat().is_some(), "{unstored}");
	assert_eq!(beat(&setup.worker(0, 1), &run).await, Answer::Unclear);
	assert_eq!(beat(&worker, &Held { fence: Fence(run.fence.0 + 1), ..run.clone() }).await, Answer::Unclear);
	let other = impatient(&setup.guild.replicas[0].url, "dev-person-alice").as_agent(&setup.office.agents[0].id);
	assert_eq!(beat(&other, &run).await, Answer::Unclear);

	setup.the_database_is_back();
	let back = Instant::now();
	until("a heartbeat is stored", 20, async || {
		Ok((0..2).all(|n| watch.after(n, back).iter().any(|(_, answer)| *answer == Answer::Stored)).then_some(()))
	})
	.await?;
	seconds(2).await;
	assert_eq!(setup.stored(&run).await?["run"]["state"], "active");
	check_records(&setup.guild).await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_goes_on_only_with_the_word_of_everyone() -> Outcome {
	let mut setup = Setup::usual(3).await?;
	let run = setup.start().await?;
	let watch = setup.watch(&run);
	setup.everyone_loses_the_database();
	setup.away(&watch, &[0, 1, 2]).await?;
	setup.guild.replicas[1].kill().await;
	let killed = Instant::now();
	seconds(18).await;
	let silent = Instant::now();
	seconds(4).await;
	assert_eq!(watch.wrong(silent), 0, "the dead one says nothing any more");
	assert!(watch.went_on(0, killed) > 0, "its last word did not count");

	setup.the_database_is_back();
	let members = async || {
		let found = setup.guild.all("agreement").await?;
		Outcome::Ok(found[0]["members"]["members"].as_object().unwrap().len())
	};
	until("the dead one is off the list", 90, async || Ok((members().await? == 2).then_some(()))).await?;
	seconds(3).await;
	setup.everyone_loses_the_database();
	setup.away(&watch, &[0, 2]).await?;
	setup.the_database_is_back();
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn one_that_stops_takes_its_word_back() -> Outcome {
	let mut setup = Setup::usual(2).await?;
	let run = setup.start().await?;
	let watch = setup.watch(&run);
	setup.everyone_loses_the_database();
	setup.away(&watch, &[0, 1]).await?;
	// One copy is slow at first, so the first tries do not count.
	setup.valkeys.freeze(1, true).await?;
	setup.guild.replicas[1].stop().await?;
	seconds(2).await;
	setup.valkeys.freeze(1, false).await?;
	// Its last word would count for at least 10 seconds after the signal.
	seconds(3).await;
	let left = Instant::now();
	seconds(4).await;
	assert_eq!(watch.wrong(left), 0, "one that stops still agrees");
	until("it has stopped", 30, async || Ok(setup.guild.replicas[1].ended().then_some(()))).await?;
	setup.the_database_is_back();
	setup.guild.clean().await
}

/// One replica gets the database back and ends the run. The other one hears nothing of it from MongoDB.
async fn ended_by_one(with_valkey: bool) -> Outcome {
	let setup = Setup::usual(2).await?;
	let (run, other) = (setup.start().await?, setup.start().await?);
	let (watch, beside) = (setup.watch(&run), setup.watch(&other));
	setup.everyone_loses_the_database();
	setup.away(&watch, &[0, 1]).await?;
	let before = Instant::now();
	setup.cache[1].set(with_valkey);
	setup.database[1].hold(Stall::Nothing);
	let ended = setup.submit(1, &run).await?;
	println!("the run ended {:?} after the database came back to one", before.elapsed());
	seconds(8).await;
	assert_eq!(watch.wrong(ended), 0, "a run went on after it had ended");
	assert_eq!(setup.stored(&run).await?["run"]["state"], "submitted");

	// In the next outage, Valkey can still have what it had about that run.
	setup.cache[1].set(true);
	setup.the_database_is_back();
	seconds(8).await;
	let again = Instant::now();
	setup.everyone_loses_the_database();
	setup.away(&beside, &[0, 1]).await?;
	seconds(2).await;
	assert_eq!(watch.wrong(again), 0, "a run went on in a later outage");
	setup.the_database_is_back();
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn no_run_goes_on_after_a_replica_with_valkey_has_ended_it() -> Outcome {
	ended_by_one(true).await
}

#[tokio::test(flavor = "multi_thread")]
async fn no_run_goes_on_after_a_replica_without_valkey_has_ended_it() -> Outcome {
	ended_by_one(false).await
}

/// The others do not know of the new replica, and it cannot tell them.
#[tokio::test(flavor = "multi_thread")]
async fn one_that_joins_without_valkey_ends_no_run() -> Outcome {
	let mut setup = Setup::usual(2).await?;
	let run = setup.start().await?;
	let watch = setup.watch(&run);
	setup.everyone_loses_the_database();
	setup.away(&watch, &[0, 1]).await?;
	setup.add_cut_off().await?;
	let (worker, key) = (setup.worker(2, 0), random());
	let joined = Instant::now();
	while joined.elapsed() < Duration::from_secs(8) {
		let refused =
			worker.submit_run(&run, &result(), &key).await.expect_err("it ended a run that goes on elsewhere");
		assert!(refused.repeat().is_some(), "{refused}");
		tokio::time::sleep(Duration::from_millis(200)).await;
	}
	assert!(watch.went_on(0, joined) > 0, "the others stopped too");
	setup.cache[2].set(true);
	let ended = setup.submit(2, &run).await?;
	seconds(4).await;
	assert_eq!(watch.wrong(ended), 0, "a run went on after it had ended");
	setup.the_database_is_back();
	setup.guild.clean().await
}

/// Valkey fails over while some still talk to the old server. A replica joins through the new one and ends
/// the run. Returns how often the old ones said after that that it goes on, and what a late result gets.
async fn failed_over(staying: usize, believed: usize) -> Outcome<(usize, Option<ErrorCode>)> {
	// The first server, the copy that takes over, those that stay with the first, and new copies.
	let valkeys = Valkeys::start(2 + staying + believed, 1 + staying).await?;
	let mut setup = Setup::new(2, valkeys, believed).await?;
	let run = setup.start().await?;
	let watch = setup.watch(&run);
	setup.everyone_loses_the_database();
	setup.away(&watch, &[0, 1]).await?;
	setup.valkeys.promote(1).await?;
	for copy in 0..believed {
		setup.valkeys.follow(2 + staying + copy, 1).await?;
	}
	setup.valkeys.wait_for_copies(1, believed).await?;
	setup.add(1).await?;
	let joined = Instant::now();
	let ended = setup.submit(2, &run).await?;
	println!("it ended the run {:?} after it joined", joined.elapsed());
	seconds(6).await;
	let wrong = watch.wrong(ended);
	let before = setup.guild.all("work_items").await?;
	let late = setup.worker(2, 0).submit_run(&run, &result(), &random()).await;
	assert_eq!(setup.guild.all("work_items").await?, before, "a late result changed something");
	setup.the_database_is_back();
	setup.guild.clean().await?;
	Ok((wrong, late.err().as_ref().and_then(code)))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_valkey_server_with_one_copy_supports_nothing() -> Outcome {
	assert_eq!(failed_over(0, 1).await?.0, 0);
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_valkey_server_with_two_copies_supports_nothing() -> Outcome {
	assert_eq!(failed_over(1, 2).await?.0, 0);
	Ok(())
}

/// The operator told Guild of fewer copies than there are, so the rule of the two tests above is off. This
/// shows that they test something, and that the fence still stops a late result.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_number_of_copies_loses_the_rule_and_the_fence_holds() -> Outcome {
	let (wrong, late) = failed_over(1, 1).await?;
	assert!(wrong > 0, "the old server supported nothing, so the test above shows nothing");
	assert_eq!(late, Some(ErrorCode::StaleFence));
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn without_every_acknowledgement_nothing_goes_on() -> Outcome {
	let setup = Setup::usual(2).await?;
	let run = setup.start().await?;
	let watch = setup.watch(&run);
	setup.everyone_loses_the_database();
	setup.away(&watch, &[0, 1]).await?;
	setup.valkeys.freeze(1, true).await?;
	let frozen = Instant::now();
	seconds(8).await;
	assert_eq!(watch.wrong(frozen), 0, "a silent copy confirmed something");
	// One answer can meet a busy moment. If they waited for the copy, all would be slow.
	let mut took: Vec<_> = (0..2).flat_map(|n| watch.after(n, frozen)).map(|(took, _)| took).collect();
	took.sort();
	assert!(took[took.len() / 2] < Duration::from_millis(1200), "most answers took {took:?}");
	setup.valkeys.freeze(1, false).await?;
	setup.away(&watch, &[0, 1]).await?;
	setup.the_database_is_back();
	setup.guild.clean().await
}

/// No replica gets a new list from MongoDB now, so none may give up its connection for a slow answer. The
/// second replica gets no heartbeats, so it asks Valkey only when it repeats its word.
#[tokio::test(flavor = "multi_thread")]
async fn slow_answers_of_valkey_pause_work_only_while_they_last() -> Outcome {
	let setup = Setup::usual(2).await?;
	let run = setup.start().await?;
	let watch = Watch::on(vec![setup.worker(0, 0)], &run);
	setup.everyone_loses_the_database();
	setup.away(&watch, &[0]).await?;
	setup.cache.iter().for_each(|line| line.slow(Duration::from_millis(400)));
	seconds(1).await;
	let slow = Instant::now();
	// Both repeat their word in this time.
	seconds(7).await;
	assert_eq!(watch.wrong(slow), 0, "the answers were not slow enough to test anything");
	setup.cache.iter().for_each(|line| line.slow(Duration::ZERO));
	// Whatever they said before has ended by then.
	seconds(18).await;
	setup.away(&watch, &[0]).await?;
	setup.the_database_is_back();
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_copy_work_pauses_and_everything_else_works() -> Outcome {
	let setup = Setup::new(2, Valkeys::start(1, 0).await?, 1).await?;
	let (run, other) = (setup.start().await?, setup.start().await?);
	setup.submit(0, &other).await?;
	setup.submit(1, &setup.start().await?).await?;
	let watch = setup.watch(&run);
	setup.everyone_loses_the_database();
	seconds(20).await;
	assert_eq!(watch.wrong(Instant::now() - Duration::from_secs(20)), 0, "no copy confirmed it");
	for replica in &setup.guild.replicas {
		assert_eq!(replica.readiness().await?.0, 503);
	}
	setup.the_database_is_back();
	setup.submit(1, &run).await?;
	setup.guild.clean().await
}

/// Valkey is emptied, and in a second run it comes back with old data, all while MongoDB is away.
#[tokio::test(flavor = "multi_thread")]
async fn a_valkey_that_lost_something_supports_nothing_until_mongodb_is_back() -> Outcome {
	let setup = Setup::usual(2).await?;
	let run = setup.start().await?;
	let watch = setup.watch(&run);
	// After the crash, it must work again for the second outage.
	for old_data in [true, false] {
		seconds(8).await;
		setup.everyone_loses_the_database();
		setup.away(&watch, &[0, 1]).await?;
		if old_data {
			setup.valkeys.cli(0, &["save"]).await?;
			setup.valkeys.crash(0).await?;
			setup.valkeys.wait_for_copies(0, 1).await?;
		} else {
			setup.valkeys.cli(0, &["flushall"]).await?;
		}
		let lost = Instant::now();
		seconds(8).await;
		assert_eq!(watch.wrong(lost), 0, "a run went on without what Valkey had. Old data: {old_data}");
		setup.the_database_is_back();
		let back = Instant::now();
		until("a heartbeat is stored", 20, async || {
			Ok(watch.after(0, back).iter().any(|(_, answer)| *answer == Answer::Stored).then_some(()))
		})
		.await?;
		if old_data {
			// What a replica said before the crash counts for up to 17 s, and until then it says nothing new.
			tokio::time::sleep(Duration::from_secs(25).saturating_sub(lost.elapsed())).await;
		}
	}
	assert_eq!(setup.stored(&run).await?["run"]["state"], "active");
	setup.guild.clean().await
}

/// One replica's words are held up on their way to Valkey for so long that they do not count any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_word_that_arrives_late_counts_for_nothing() -> Outcome {
	let setup = Setup::usual(2).await?;
	let run = setup.start().await?;
	let watch = setup.watch(&run);
	setup.everyone_loses_the_database();
	setup.away(&watch, &[0, 1]).await?;
	setup.cache[0].hold(Stall::Everything);
	seconds(30).await;
	let released = Instant::now();
	setup.cache[0].hold(Stall::Nothing);
	seconds(6).await;
	assert_eq!(watch.wrong(released), 0, "a word from 25 s ago counted");
	setup.the_database_is_back();
	setup.guild.clean().await
}

/// MongoDB goes away while results are on their way, so that nobody knows which ones it has stored.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_with_an_unknown_end_does_not_go_on() -> Outcome {
	let setup = Setup::usual(2).await?;
	let mut runs = vec![];
	for _ in 0..24 {
		runs.push(setup.start().await?);
	}
	seconds(1).await;
	let (untouched, ending) = runs.split_at(4);
	let (mut sent, answered) = (JoinSet::new(), Arc::new(AtomicUsize::new(0)));
	for (n, run) in ending.iter().enumerate() {
		let (worker, run, answered) = (setup.worker(n % 2, 0), run.clone(), answered.clone());
		sent.spawn(async move {
			tokio::time::sleep(Duration::from_millis(15 * n as u64)).await;
			if worker.submit_run(&run, &result(), &random()).await.is_ok() {
				answered.fetch_add(1, Ordering::Relaxed);
			}
		});
	}
	while answered.load(Ordering::Relaxed) < 6 {
		tokio::time::sleep(Duration::from_millis(1)).await;
	}
	setup.everyone_loses_the_database();
	sent.join_all().await;
	let stored = answered.load(Ordering::Relaxed);
	let watches: Vec<Watch> = runs.iter().map(|run| setup.watch(run)).collect();
	let begun = Instant::now();
	setup.away(&watches[0], &[0, 1]).await?;
	seconds(6).await;
	let ended = setup.guild.all("runs").await?;
	let ended =
		|run: &Held| ended.iter().any(|doc| doc["run"]["id"] == run.run_id.as_str() && doc["run"]["state"] != "active");
	let count = ending.iter().filter(|run| ended(run)).count();
	println!("{stored} results were answered, {count} of {} runs had ended", ending.len());
	assert!(count >= stored);
	assert!((1..ending.len()).contains(&count), "the database went away too early or too late: {count}");
	for (run, watch) in runs.iter().zip(&watches) {
		assert!(!ended(run) || watch.wrong(begun) == 0, "a run went on after it had ended");
	}
	assert!(watches[..untouched.len()].iter().all(|watch| watch.wrong(begun) > 0), "another run did not go on");
	setup.the_database_is_back();
	setup.guild.clean().await
}

/// Both runs had one more lease for an earlier outage. Only the one with a heartbeat gets another.
#[tokio::test(flavor = "multi_thread")]
async fn a_heartbeat_without_the_database_counts_after_the_outage() -> Outcome {
	let setup = Setup::usual(2).await?;
	let item = async || {
		let (worker, id) = (setup.office.worker(0), &setup.office.workspace.id);
		let item = setup.office.assign(0).await?;
		Outcome::Ok(Held::from(&worker.claim_work_item(id, &item.id, &claim(Some(30)), &random()).await?))
	};
	let (live, dead) = (item().await?, item().await?);
	assert_eq!(beat(&setup.worker(0, 0), &live).await, Answer::Stored);
	seconds(1).await;
	for run in [&live, &dead] {
		setup
			.guild
			.edit("runs", &format!("{}/{}", run.workspace_id, run.run_id), |doc| {
				doc["extra_lease_for"] = json!("an earlier one")
			})
			.await?;
	}
	setup.everyone_loses_the_database();
	seconds(20).await;
	let watch = setup.watch(&live);
	setup.away(&watch, &[0, 1]).await?;
	seconds(12).await;
	drop(watch);
	setup.the_database_is_back();
	let state = async |run: &Held| Outcome::Ok(setup.stored(run).await?["run"]["state"].as_str().unwrap().to_owned());
	until("the silent one ends", 20, async || Ok((state(&dead).await? == "expired").then_some(()))).await?;
	seconds(3).await;
	assert_eq!(state(&live).await?, "active");
	until("the other one ends too", 40, async || Ok((state(&live).await? == "expired").then_some(()))).await?;
	setup.guild.clean().await
}

/// The database goes away right after a stop, before the run has sent its next heartbeat.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_of_a_stopped_workspace_does_not_go_on() -> Outcome {
	let setup = Setup::usual(2).await?;
	let other = Office::open(&setup.guild, &Receiver::start().await?, 1, 30).await?;
	let item = other.assign(0).await?;
	let urls: Vec<String> = setup.guild.replicas.iter().map(|replica| replica.url.clone()).collect();
	let theirs = |url: &String| impatient(url, "dev-service-svc").as_agent(&other.agents[0].id);
	let claimed =
		theirs(&urls[0]).claim_work_item(&other.workspace.id, &item.id, &claim(Some(LEASE)), &random()).await?;
	let (stopped, goes_on) = (setup.start().await?, Held::from(&claimed));
	let watch = Watch::on(urls.iter().map(theirs).collect(), &goes_on);
	assert_eq!(beat(&setup.worker(0, 0), &stopped).await, Answer::Stored);
	seconds(2).await;

	let stop = StopWorkspace { reason: "a test".into() };
	client(&urls[0], "dev-person-root").stop_workspace(&setup.office.workspace.id, &stop).await?;
	setup.everyone_loses_the_database();
	let watch_stopped = setup.watch(&stopped);
	setup.away(&watch, &[0, 1]).await?;
	let begun = Instant::now();
	seconds(10).await;
	assert!(watch.went_on(0, begun) > 0 && watch.went_on(1, begun) > 0, "nobody could go on at all");
	assert_eq!([0, 1].map(|n| watch_stopped.after(n, begun).len() > 1), [true, true]);
	assert_eq!([0, 1].map(|n| watch_stopped.went_on(n, begun)), [0, 0]);

	setup.the_database_is_back();
	let revoked = async || Ok((setup.stored(&stopped).await?["run"]["state"] == "revoked").then_some(()));
	until("the run ends", 30, revoked).await?;
	assert_eq!(setup.stored(&goes_on).await?["run"]["state"], "active");
	setup.guild.clean().await
}

/// NyxID withdraws the caller while MongoDB is away.
async fn withdrawn(with_event: bool, within: u64) -> Outcome {
	let nyxid = NyxId::start().await?;
	let valkeys = Valkeys::start(2, 1).await?;
	let mut guild = Guild::serve(&nyxid).await?;
	let (mut database, mut cache) = (vec![], vec![]);
	for _ in 0..2 {
		add(&mut guild, &mut database, &mut cache, valkeys.ports[0], 1).await?;
	}
	let token = nyxid.access_for("runner", "svc");
	let callers = [client(&guild.url, &nyxid.person("alice")), client(&guild.url, &token)];
	let delivery = Delivery::Push { url: "https://receiver.invalid/events".into(), max_batch: None };
	let office = Office::open_as(callers, delivery, 2, 5).await?;
	let setup = Setup { valkeys, guild, database, cache, office, copies: 1 };
	seconds(5).await;
	let run = setup.start().await?;
	let workers =
		setup.guild.replicas.iter().map(|replica| impatient(&replica.url, &token).as_agent(&setup.office.agents[0].id));
	let watch = Watch::on(workers.collect(), &run);
	seconds(2).await;
	setup.everyone_loses_the_database();
	setup.away(&watch, &[0, 1]).await?;
	nyxid.revoke("svc");
	let withdrawn = Instant::now();
	if with_event {
		let told = nyxid.tell(&setup.guild.replicas[0].url, "user.disabled", json!({ "user_id": "svc" })).await?;
		assert_eq!(told, 503, "NyxID must send it again when MongoDB is back");
	}
	seconds(within).await;
	let limit = withdrawn + Duration::from_secs(within);
	seconds(5).await;
	assert_eq!(watch.wrong(limit), 0, "it went on for longer than {within} s after the withdrawal");
	assert!(matches!(watch.after(0, limit)[0].1, Answer::Refused(ErrorCode::Unauthenticated)));
	setup.the_database_is_back();
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawn_caller_stops_in_five_seconds_with_the_event() -> Outcome {
	withdrawn(true, 5).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawn_caller_stops_in_thirty_seconds_without_the_event() -> Outcome {
	withdrawn(false, 30).await
}

/// When a worker believed that it may act on a work item.
#[derive(Debug)]
struct Belief {
	fence: u64,
	from: Instant,
	until: Instant,
	/// When it sent the last request that Guild confirmed.
	confirmed: Instant,
}

/// A person gave the work item to the other agent.
#[derive(Debug)]
struct Reassigned {
	sent: Instant,
	answered: Instant,
}

#[derive(Default)]
struct Beliefs {
	of: Mutex<BTreeMap<String, Vec<Belief>>>,
	reassigned: Mutex<BTreeMap<String, Vec<Reassigned>>>,
	/// Heartbeats that were confirmed without the database.
	unstored: AtomicUsize,
}

/// Works like rule W9 says. It asks a random replica each time, and sometimes it dies.
async fn work(setup: Arc<Setup>, agent: usize, item: WorkItem, beliefs: Arc<Beliefs>, ends: Instant) {
	const SHORT: u32 = 30;
	let id = &setup.office.workspace.id;
	let any = || {
		let alive = setup.alive();
		setup.worker(alive[pick(alive.len())], agent)
	};
	while Instant::now() < ends {
		let sent = Instant::now();
		let Ok(briefing) = any().claim_work_item(id, &item.id, &claim(Some(SHORT)), &random()).await else {
			tokio::time::sleep(Duration::from_millis(500)).await;
			continue;
		};
		let (run, lease) = (Held::from(&briefing), Duration::from_secs(SHORT.into()));
		let (from, dies) = (Instant::now(), Duration::from_secs(5 + pick(60) as u64));
		let (mut until, mut confirmed) = (sent + lease, sent);
		let note = |until: Instant, confirmed: Instant| {
			let mut beliefs = beliefs.of.lock().unwrap();
			let all = beliefs.entry(item.id.to_string()).or_default();
			match all.iter_mut().find(|belief| belief.fence == run.fence.0) {
				Some(belief) => (belief.until, belief.confirmed) = (until, confirmed),
				None => all.push(Belief { fence: run.fence.0, from, until, confirmed }),
			}
		};
		note(until, confirmed);
		while from.elapsed() < dies && Instant::now() < ends {
			let sent = Instant::now();
			match beat(&any(), &run).await {
				answer @ (Answer::Stored | Answer::GoesOn) => {
					(until, confirmed) = (until.max(sent + lease), sent);
					beliefs.unstored.fetch_add(usize::from(answer == Answer::GoesOn), Ordering::Relaxed);
				}
				Answer::Refused(_) => {
					note(until.min(Instant::now()), confirmed);
					break;
				}
				Answer::Unclear => {}
			}
			note(until, confirmed);
			tokio::time::sleep(Duration::from_millis(300)).await;
		}
	}
}

/// A person moves work between the two agents. The answer may be lost, so they ask until they have one.
async fn reassign(setup: Arc<Setup>, items: Vec<WorkItem>, beliefs: Arc<Beliefs>, ends: Instant) {
	let mut holders = vec![0; items.len()];
	while Instant::now() < ends {
		tokio::time::sleep(Duration::from_millis(500 + pick(2500) as u64)).await;
		let (n, key, sent) = (pick(items.len()), random(), Instant::now());
		let to = 1 - holders[n];
		let body = Assign { assignee: Some(Assignee::Agent(setup.office.agents[to].id.clone())), note: String::new() };
		while Instant::now() < ends {
			let alive = setup.alive();
			let person = impatient(&setup.guild.replicas[alive[pick(alive.len())]].url, "dev-person-alice");
			match person.assign_work_item(&setup.office.workspace.id, &items[n].id, &body, &key).await {
				Ok(_) => {
					holders[n] = to;
					let mut all = beliefs.reassigned.lock().unwrap();
					let moved = Reassigned { sent, answered: Instant::now() };
					all.entry(items[n].id.to_string()).or_default().push(moved);
					break;
				}
				Err(error) if error.repeat().is_some() => tokio::time::sleep(Duration::from_millis(200)).await,
				Err(error) => panic!("{error}"),
			}
		}
	}
}

/// Workers come and go, a person moves their work, and a replica crashes, while the lines of the
/// replicas are cut at random.
/// The first one reads that there is a newer list, and does not get further, because a copy of Valkey is slow.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_knows_of_a_newer_list_never_speaks_for_an_older_one() -> Outcome {
	let mut setup = Setup::usual(1).await?;
	let run = setup.start().await?;
	let watch = setup.watch(&run);
	setup.everyone_loses_the_database();
	setup.away(&watch, &[0]).await?;
	setup.add_cut_off().await?;
	setup.away(&watch, &[0]).await?;
	setup.valkeys.freeze(1, true).await?;
	seconds(1).await;
	setup.database[0].hold(Stall::Nothing);
	seconds(5).await;
	setup.database[0].hold(Stall::Everything);
	setup.valkeys.freeze(1, false).await?;
	let known = Instant::now();
	seconds(22).await;
	assert_eq!(watch.wrong(known), 0, "it goes on for a list without the second one");

	setup.the_database_is_back();
	let back = Instant::now();
	until("a heartbeat is stored", 20, async || {
		Ok(watch.after(0, back).iter().any(|(_, answer)| *answer == Answer::Stored).then_some(()))
	})
	.await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_storm_leads_to_no_two_holders() -> Outcome {
	let setup = Arc::new(Setup::usual(4).await?);
	let (beliefs, begun) = (Arc::<Beliefs>::default(), Instant::now());
	let ends = begun + Duration::from_secs(150);
	let (mut workers, mut items) = (JoinSet::new(), vec![]);
	for _ in 0..8 {
		let item = setup.office.assign(0).await?;
		// Two processes of each agent want the same work.
		for n in 0..4 {
			workers.spawn(work(setup.clone(), n % 2, item.clone(), beliefs.clone(), ends));
		}
		items.push(item);
	}
	// The others stay with their holders, so that runs also go on for long.
	workers.spawn(reassign(setup.clone(), items[..4].to_vec(), beliefs.clone(), ends));
	while Instant::now() < ends - Duration::from_secs(25) {
		// Mostly everyone, so that runs go on, and one of them comes back first.
		let alive = setup.alive();
		let first = alive[pick(alive.len())];
		let unstored = || beliefs.unstored.load(Ordering::Relaxed);
		let (before, cut) = (unstored(), Instant::now());
		let everyone = before == 0 || pick(5) > 0;
		for (n, line) in setup.database.iter().enumerate() {
			line.hold(if n != first || everyone { Stall::Everything } else { Stall::Nothing });
		}
		if before == 0 {
			// Whether a run goes on in the rounds after this one is up to chance.
			until("a run goes on without the database", 40, async || Ok((unstored() > 0).then_some(()))).await?;
		}
		let least = Duration::from_millis(14_000 + pick(8000) as u64);
		tokio::time::sleep(least.saturating_sub(cut.elapsed())).await;
		println!(
			"after {:?}: {} replicas, everyone cut off: {everyone}, for {:?}, {} heartbeats without the database",
			begun.elapsed(),
			alive.len(),
			cut.elapsed(),
			unstored() - before
		);
		if alive.len() == 4 && begun.elapsed() > Duration::from_secs(50) {
			setup.guild.replicas[alive[pick(4)]].crash().await?;
		}
		if pick(2) == 0 {
			setup.cache[first].set(false);
		}
		if pick(4) == 0 {
			setup.cache[pick(4)].hold(Stall::Everything);
		}
		setup.database[first].hold(Stall::Nothing);
		tokio::time::sleep(Duration::from_millis(pick(8000) as u64)).await;
		setup.the_database_is_back();
		setup.cache.iter().for_each(|line| (line.set(true), line.hold(Stall::Nothing)).0);
		tokio::time::sleep(Duration::from_millis(6000 + pick(4000) as u64)).await;
	}
	workers.join_all().await;
	assert_eq!(setup.alive().len(), 3, "no replica crashed");
	let unstored = beliefs.unstored.load(Ordering::Relaxed);
	let mut reassigned = std::mem::take(&mut *beliefs.reassigned.lock().unwrap());
	let beliefs = std::mem::take(&mut *beliefs.of.lock().unwrap());
	let (holders, moves) =
		(beliefs.values().map(Vec::len).sum::<usize>(), reassigned.values().map(Vec::len).sum::<usize>());
	println!(
		"{holders} holders of {} work items, {moves} times reassigned, {unstored} heartbeats without the database",
		beliefs.len()
	);
	assert!(holders > beliefs.len(), "nobody ever took over");
	assert!(moves > 0, "nobody moved any work");
	assert!(unstored > 0, "no run went on without the database");
	for (item, mut all) in beliefs {
		all.sort_by_key(|belief| belief.fence);
		let moves = reassigned.remove(&item).unwrap_or_default();
		for belief in &all {
			let late = moves.iter().find(|moved| belief.from < moved.sent && belief.confirmed > moved.answered);
			assert!(late.is_none(), "{item} was taken away, and its holder still heard yes: {belief:?} {late:?}");
		}
		for pair in all.windows(2) {
			// The next one may start before the lease is over only if a person took the work away.
			let taken = moves.iter().any(|moved| pair[0].from < moved.answered && moved.sent < pair[1].from);
			let early = pair[0].until.saturating_duration_since(pair[1].from);
			assert!(early.is_zero() || taken, "two workers held {item} for {early:?}: {pair:?}");
			assert!(pair[0].confirmed < pair[1].from, "{item} was confirmed to two workers: {pair:?}");
		}
	}
	check_records(&setup.guild).await?;
	let Ok(setup) = Arc::try_unwrap(setup) else { return Err("a worker is still there".into()) };
	setup.guild.clean().await
}
