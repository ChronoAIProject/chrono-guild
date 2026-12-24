use std::{
	sync::{Arc, LazyLock, Mutex},
	time::{Duration, Instant},
};

use redis::{FromRedisValue, aio::MultiplexedConnection};

use crate::Valkey;

/// How long a server may hold up its answer until its copies have the write.
const ACKNOWLEDGED_WITHIN: Duration = Duration::from_millis(200);
/// How long one command may take with that.
const LIMIT: Duration = Duration::from_millis(600);
/// A connection on which every answer was late for this long is of no use any more. One late answer says
/// nothing about the server, and a replica that gives up its connection needs MongoDB to speak again. It is
/// longer than two rounds of a replica that only repeats its word.
const LONGEST_LATE: Duration = Duration::from_secs(15);
/// A run that arrives later than this is not kept.
const LATEST: Duration = Duration::from_secs(5);
/// The list and the runs outlive every outage in which they count.
const KEPT: Duration = Duration::from_secs(3 * 3600);

/// The server's time in milliseconds, and what every script starts with.
const NOW: &str = r"
	local time = redis.call('TIME')
	local now = tonumber(time[1]) * 1000 + math.floor(tonumber(time[2]) / 1000)
";

/// Puts a list with this number in place of an older one. Nobody on it has said anything yet. Returns when
/// that was, which tells it from the same list before Valkey was emptied.
const LIST: &str = r"
	local old = tonumber(redis.call('HGET', KEYS[1], 'number') or '0')
	local new = tonumber(ARGV[1])
	redis.call('SET', KEYS[2], '1', 'PX', 1000)
	if old > new then return '' end
	if old < new then
		redis.call('DEL', KEYS[1])
		redis.call('HSET', KEYS[1], 'number', ARGV[1], 'put', time[1] .. '.' .. time[2])
		for i = 3, #ARGV do redis.call('HSET', KEYS[1], 'of:' .. ARGV[i], '') end
	end
	redis.call('PEXPIRE', KEYS[1], ARGV[2])
	return redis.call('HGET', KEYS[1], 'put')
";

/// Notes until when this replica stands by its word that MongoDB is away. Nothing means that it is not. The
/// time counts from when it spoke, so a word that arrives late has already ended.
const SAY: &str = r"
	redis.call('SET', KEYS[2], '1', 'PX', 1000)
	if redis.call('HGET', KEYS[1], 'put') ~= ARGV[1] then return 0 end
	if redis.call('HEXISTS', KEYS[1], 'of:' .. ARGV[2]) == 0 then return 0 end
	redis.call('HSET', KEYS[1], 'of:' .. ARGV[2], ARGV[3])
	redis.call('PEXPIRE', KEYS[1], ARGV[4])
	return 1
";

/// Marks runs as ended, for ever. It also takes back what this replica said.
const END: &str = r"
	redis.call('SET', KEYS[2], '1', 'PX', 1000)
	if redis.call('HEXISTS', KEYS[1], 'of:' .. ARGV[1]) == 1 then
		redis.call('HSET', KEYS[1], 'of:' .. ARGV[1], '')
	end
	for i = 3, #KEYS do
		redis.call('DEL', KEYS[i])
		redis.call('HSET', KEYS[i], 'ended', '1')
		redis.call('PEXPIRE', KEYS[i], ARGV[2])
	end
	return 1
";

/// Stores what a commit in MongoDB has just shown about a run. An empty caller keeps the one before.
const KEEP: &str = r"
	if now > tonumber(ARGV[2]) then return 0 end
	if redis.call('HGET', KEYS[1], 'put') ~= ARGV[1] then return 0 end
	if redis.call('HEXISTS', KEYS[2], 'ended') == 1 then return 0 end
	if ARGV[3] == '' and redis.call('HEXISTS', KEYS[2], 'caller') == 0 then return 0 end
	redis.call('HDEL', KEYS[2], 'confirmed')
	redis.call('HSET', KEYS[2], 'list', ARGV[1], 'fence', ARGV[4], 'lease', ARGV[5])
	if ARGV[7] ~= '' then redis.call('HSET', KEYS[2], 'note', ARGV[7]) end
	if ARGV[3] ~= '' then redis.call('HSET', KEYS[2], 'caller', ARGV[3]) end
	redis.call('PEXPIRE', KEYS[2], ARGV[6])
	return 1
";

/// Whether everyone on the list, and this replica is one of them, says now that MongoDB is away.
const ALL_AWAY: &str = r"
	local list = redis.call('HGETALL', KEYS[1])
	local put, me, away = nil, false, true
	for i = 1, #list, 2 do
		if list[i] == 'put' then
			put = list[i + 1]
		elseif list[i] ~= 'number' then
			if list[i] == 'of:' .. ARGV[1] then me = true end
			if (tonumber(list[i + 1]) or 0) <= now then away = false end
		end
	end
	away = away and me and put ~= nil
";

/// Goes on with a run while everyone says that MongoDB is away. Returns the seconds of its lease, or 0, and
/// the note that was kept with it.
const CONFIRM: &str = r"
	if not away then return { 0, '' } end
	local run = redis.call('HMGET', KEYS[2], 'list', 'caller', 'fence', 'lease', 'ended', 'note')
	if run[5] or run[1] ~= put or run[2] ~= ARGV[2] or run[3] ~= ARGV[3] then return { 0, '' } end
	redis.call('HSET', KEYS[2], 'confirmed', now)
	return { tonumber(run[4]), run[6] or '' }
";

static LISTED: LazyLock<String> = LazyLock::new(|| [NOW, LIST].concat());
static SAID: LazyLock<String> = LazyLock::new(|| [NOW, SAY].concat());
static KEPT_RUN: LazyLock<String> = LazyLock::new(|| [NOW, KEEP].concat());
static AGREED: LazyLock<String> = LazyLock::new(|| [NOW, ALL_AWAY, "return away and 1 or 0"].concat());
static CONFIRMED: LazyLock<String> = LazyLock::new(|| [NOW, ALL_AWAY, CONFIRM].concat());

/// One connection to one server process. It is never made again behind the caller's back, because another
/// server can have older data. After an error it is of no use any more, unless only the answer was late.
#[derive(Clone)]
pub struct Session {
	valkey: Valkey,
	connection: MultiplexedConnection,
	/// How many copies the server has. A write counts only when all of them have it.
	copies: u32,
	replica: String,
	/// The server's clock at some moment, and when its answer came. So it is never later than the clock.
	clock: Arc<Mutex<(u64, tokio::time::Instant)>>,
	/// When the first question was asked whose answer was late, if none came in time since then.
	late_since: Arc<Mutex<Option<tokio::time::Instant>>>,
}

/// A list of replicas as one server has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List {
	pub number: u64,
	put: String,
}

/// Why a write does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
	/// The server has it and some of its copies do not, or the server refused it, or the answer was late.
	Refused,
	/// The connection is of no use any more.
	Session,
}

/// A run as MongoDB has it after a commit.
#[derive(Clone, Debug)]
pub struct Kept {
	pub run: String,
	pub fence: u64,
	pub lease_seconds: u32,
	/// Names who may go on with it. None keeps the one from before.
	pub caller: Option<String>,
	/// Comes back with each confirmation. An empty one keeps the one from before.
	pub note: String,
}

impl Session {
	pub async fn open(valkey: &Valkey, copies: u32, replica: &str) -> Result<Self, Lost> {
		let connect = async {
			let mut connection = valkey.0.client.get_multiplexed_async_connection().await?;
			let (seconds, micros): (u64, u64) = redis::cmd("TIME").query_async(&mut connection).await?;
			redis::RedisResult::Ok((connection, seconds * 1000 + micros / 1000))
		};
		let opened = tokio::time::timeout(Duration::from_secs(2), connect).await;
		let (connection, now) = opened.map_err(|_| Lost::Session)?.map_err(|_| Lost::Session)?;
		let clock = Arc::new(Mutex::new((now, tokio::time::Instant::now())));
		let late_since = Default::default();
		Ok(Self { valkey: valkey.clone(), connection, copies, replica: replica.to_owned(), clock, late_since })
	}

	/// Waits for an answer, and not for long.
	async fn hear<T>(&self, asked: impl Future<Output = redis::RedisResult<T>>) -> Result<T, Lost> {
		let began = tokio::time::Instant::now();
		let answer = tokio::time::timeout(LIMIT, asked).await;
		let mut late_since = self.late_since.lock().expect("no holder panics");
		match answer {
			Ok(Ok(answer)) => {
				*late_since = None;
				Ok(answer)
			}
			Ok(Err(error)) if !error.is_timeout() => Err(Lost::Session),
			_ if late_since.get_or_insert(began).elapsed() > LONGEST_LATE => Err(Lost::Session),
			_ => Err(Lost::Refused),
		}
	}

	/// The server's time at this moment.
	fn server_at(&self, moment: tokio::time::Instant) -> u64 {
		let (then, came) = *self.clock.lock().expect("no holder panics");
		then + moment.saturating_duration_since(came).as_millis() as u64
	}

	fn list(&self) -> String {
		self.valkey.key("agreement", "agreement", "list")
	}

	fn run(&self, run: &str) -> String {
		self.valkey.key("agreement", "agreement", &format!("run:{run}"))
	}

	/// Something that a script can always write, so that there is a write to wait for.
	fn beat(&self) -> String {
		self.valkey.key("agreement", "agreement", "beat")
	}

	/// Runs a script. With `counts`, the answer comes only once every copy of the server has the write.
	async fn ask<T: FromRedisValue>(
		&self,
		script: &str,
		keys: &[String],
		arguments: &[String],
		counts: bool,
	) -> Result<T, Lost> {
		let mut call = redis::pipe();
		call.cmd("EVAL").arg(script).arg(keys.len()).arg(keys).arg(arguments);
		if counts {
			call.cmd("WAIT").arg(self.copies).arg(ACKNOWLEDGED_WITHIN.as_millis() as u64);
		} else {
			call.cmd("ECHO").arg(self.copies);
		}
		let mut connection = self.connection.clone();
		let (answer, have) = self.hear(call.query_async::<(T, u32)>(&mut connection)).await?;
		if have >= self.copies { Ok(answer) } else { Err(Lost::Refused) }
	}

	/// Puts this list in place of any older one, on the server and all its copies.
	pub async fn put_list(&self, number: u64, members: &[&str]) -> Result<List, Lost> {
		let mut arguments = vec![number.to_string(), KEPT.as_millis().to_string()];
		arguments.extend(members.iter().map(|member| (*member).to_owned()));
		let put = self.ask::<String>(&LISTED, &[self.list(), self.beat()], &arguments, true).await?;
		if put.is_empty() { Err(Lost::Refused) } else { Ok(List { number, put }) }
	}

	/// Whether the server still has this list. If not, it has lost everything or has a newer one.
	/// It also asks for the time. Two clocks move apart over the weeks that a connection can last.
	pub async fn has_list(&self, list: &List) -> Result<bool, Lost> {
		let mut connection = self.connection.clone();
		let mut ask = redis::pipe();
		ask.cmd("TIME").cmd("HGET").arg(self.list()).arg("put");
		let ((seconds, micros), found) =
			self.hear(ask.query_async::<((u64, u64), Option<String>)>(&mut connection)).await?;
		*self.clock.lock().expect("no holder panics") = (seconds * 1000 + micros / 1000, tokio::time::Instant::now());
		Ok(found.as_ref() == Some(&list.put))
	}

	/// Says that MongoDB is away, for this long from the moment when that was so.
	pub async fn say_away(&self, list: &List, at: Instant, lasts: Duration) -> Result<(), Lost> {
		let ends = self.server_at(at.into()) + lasts.as_millis() as u64;
		accepted(self.say(list, ends.to_string()).await?)
	}

	/// Takes back what this replica said. If the list is another one by now, it says nothing there.
	pub async fn take_back(&self, list: &List) -> Result<(), Lost> {
		self.say(list, String::new()).await.map(drop)
	}

	async fn say(&self, list: &List, ends: String) -> Result<u8, Lost> {
		let arguments = [list.put.clone(), self.replica.clone(), ends, KEPT.as_millis().to_string()];
		self.ask(&SAID, &[self.list(), self.beat()], &arguments, true).await
	}

	/// Nobody goes on with these runs from now on. It also takes back what this replica said.
	pub async fn end(&self, runs: &[String]) -> Result<(), Lost> {
		let mut keys = vec![self.list(), self.beat()];
		keys.extend(runs.iter().map(|run| self.run(run)));
		self.ask::<u8>(END, &keys, &[self.replica.clone(), KEPT.as_millis().to_string()], true).await.map(drop)
	}

	/// `list` is the one that this replica knew before the transaction began.
	pub async fn keep(&self, list: &List, kept: &Kept) -> Result<(), Lost> {
		let arguments = [
			list.put.clone(),
			(self.server_at(tokio::time::Instant::now()) + LATEST.as_millis() as u64).to_string(),
			kept.caller.clone().unwrap_or_default(),
			kept.fence.to_string(),
			kept.lease_seconds.to_string(),
			KEPT.as_millis().to_string(),
			kept.note.clone(),
		];
		accepted(self.ask::<u8>(&KEPT_RUN, &[self.list(), self.run(&kept.run)], &arguments, false).await?)
	}

	/// The seconds of the lease and the note, if this caller may go on with the run although MongoDB is away.
	pub async fn confirm(&self, run: &str, caller: &str, fence: u64) -> Result<(u32, String), Lost> {
		let arguments = [self.replica.clone(), caller.to_owned(), fence.to_string()];
		let keys = [self.list(), self.run(run)];
		let (lease, note) = self.ask::<(u32, String)>(&CONFIRMED, &keys, &arguments, true).await?;
		if lease == 0 { Err(Lost::Refused) } else { Ok((lease, note)) }
	}

	pub async fn all_away(&self) -> Result<bool, Lost> {
		let agreed = self.ask::<u8>(&AGREED, &[self.list()], std::slice::from_ref(&self.replica), false).await?;
		Ok(agreed == 1)
	}

	/// Whether someone went on with the run since it was last kept. None if nobody knows.
	pub async fn was_confirmed(&self, run: &str) -> Option<bool> {
		let mut connection = self.connection.clone();
		let mut ask = redis::cmd("HMGET");
		ask.arg(self.run(run)).arg("list").arg("confirmed");
		let asked = ask.query_async::<(Option<String>, Option<u64>)>(&mut connection);
		let (list, confirmed) = tokio::time::timeout(LIMIT, asked).await.ok()?.ok()?;
		list.map(|_| confirmed.is_some())
	}
}

fn accepted(answer: u8) -> Result<(), Lost> {
	if answer == 1 { Ok(()) } else { Err(Lost::Refused) }
}
