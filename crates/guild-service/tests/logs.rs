//! What an agent did during a run, stored and followed line by line.

mod support;

use std::time::{Duration, Instant};

use guild_client::{
	Client, Error, Held, LogEntries,
	contract::{
		common::Timestamp,
		error::ErrorCode,
		org::{PutMember, Role},
		runtime::Delivery,
		work::*,
	},
};
use support::*;

fn at(guild: &Guild, replica: usize, token: &str) -> Client {
	client(&guild.replicas[replica].url, token)
}

async fn open(guild: &Guild, agents: usize) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::open_as(callers, Delivery::Stream, agents, 5).await
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn line(number: u64) -> LogEntry {
	LogEntry {
		number,
		at: Timestamp(jiff::Timestamp::now()),
		kind: LogKind::ToolCall,
		text: format!("line {number}"),
		tool: Some("shell".into()),
	}
}

fn lines(numbers: impl IntoIterator<Item = u64>) -> AppendLog {
	AppendLog { entries: numbers.into_iter().map(line).collect() }
}

fn numbers(entries: &[LogEntry]) -> Vec<u64> {
	assert!(entries.iter().all(|entry| entry.text == format!("line {}", entry.number)));
	entries.iter().map(|entry| entry.number).collect()
}

fn after(after: u64, limit: Option<u32>) -> LogQuery {
	LogQuery { after: Some(after), limit }
}

fn submit() -> Submit {
	let result = Submission { summary: "Done".into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

async fn take(office: &Office, agent: usize) -> Outcome<(Client, Held)> {
	let item = office.assign(agent).await?;
	let worker = office.worker(agent);
	let run = worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await?;
	Ok((worker, Held::from(&run)))
}

/// The next entry, or None at the end of the stream.
async fn heard(stream: &mut LogEntries, seconds: u64) -> Outcome<Option<LogEntry>> {
	let wait = async {
		loop {
			match stream.next().await? {
				Some(None) => {}
				Some(entry) => return Outcome::Ok(entry),
				None => return Ok(None),
			}
		}
	};
	tokio::time::timeout(Duration::from_secs(seconds), wait).await.map_err(|_| "the stream is silent")?
}

#[tokio::test(flavor = "multi_thread")]
async fn a_log_is_stored_once_and_in_order() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 2).await?;
	let id = &office.workspace.id;
	let (worker, held) = take(&office, 0).await?;
	let append =
		async |entries: AppendLog| Ok::<_, Error>(worker.append_run_log(&held, &entries).await?.stored_through);
	let empty = office.person.list_run_log(id, &held.run_id, &LogQuery::default()).await?;
	assert_eq!(empty, LogSlice { items: vec![], through: 0, more: false });

	assert_eq!(append(lines([2, 3])).await?, 0, "the first one is missing");
	assert_eq!(append(lines([3, 1, 2])).await?, 3, "the order in a request does not matter");
	assert_eq!(append(lines([1, 2, 3])).await?, 3, "a repeat stores nothing");
	assert_eq!(append(lines([3, 4, 5, 7])).await?, 5, "nothing goes in after a gap");
	assert_eq!(append(lines(6..=105)).await?, 105);
	assert_eq!(append(lines(106..=250)).await.map_err(|e| e.code()), Err(Some(ErrorCode::InvalidRequest)));
	for number in 106..=130 {
		assert_eq!(append(lines([number])).await?, number);
	}

	// Every start and every size gives the same log.
	for (from, limit) in [(0, 1), (0, 7), (1, 100), (4, 100), (5, 100), (6, 99), (104, 3), (105, 20), (129, 5)] {
		let (mut position, mut read) = (from, vec![]);
		loop {
			let slice =
				at(&guild, 1, "dev-person-alice").list_run_log(id, &held.run_id, &after(position, Some(limit))).await?;
			assert!(slice.items.len() <= limit as usize && slice.through > position);
			position = slice.through;
			read.extend(numbers(&slice.items));
			if !slice.more {
				break;
			}
		}
		assert_eq!(read, (from + 1..=130).collect::<Vec<_>>(), "from {from}, {limit} at once");
	}
	let beyond = office.person.list_run_log(id, &held.run_id, &after(500, None)).await?;
	assert_eq!(beyond, LogSlice { items: vec![], through: 500, more: false });

	// Another agent of the same runtime does not hold it, and may not see it.
	let other = office.worker(1);
	assert_eq!(code(other.append_run_log(&held, &lines([131])).await), Some(ErrorCode::NotFound));
	assert_eq!(code(other.list_run_log(id, &held.run_id, &after(0, None)).await), Some(ErrorCode::NotFound));
	assert_eq!(code(other.stream_run_log(id, &held.run_id, 0).await), Some(ErrorCode::NotFound));
	let stranger = at(&guild, 0, "dev-person-mallory");
	assert_eq!(code(stranger.list_run_log(id, &held.run_id, &after(0, None)).await), Some(ErrorCode::NotFound));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_senders_of_one_log_store_each_line_once() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let (_, held) = take(&office, 0).await?;
	let agent = &office.agents[0].id;
	let senders = (0..6).map(|n| {
		let worker = at(&guild, n % 2, "dev-service-svc").as_agent(agent);
		let held = held.clone();
		tokio::spawn(async move {
			for first in (1..=60).step_by(3) {
				while worker
					.append_run_log(&held, &lines(first..first + 5))
					.await
					.map_or(true, |p| p.stored_through < first)
				{
					tokio::time::sleep(Duration::from_millis(5)).await;
				}
			}
		})
	});
	for sender in senders.collect::<Vec<_>>() {
		tokio::time::timeout(Duration::from_secs(60), sender).await??;
	}
	let log = office.person.list_run_log(&office.workspace.id, &held.run_id, &after(0, Some(500))).await?;
	assert_eq!(numbers(&log.items), (1..=62).collect::<Vec<_>>());
	let stored = guild.all("logs").await?;
	let count: usize = stored.iter().map(|part| part["entries"].as_array().map_or(0, Vec::len)).sum();
	assert_eq!(count, 62, "a line is stored twice");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_follows_the_log_until_the_run_ends() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	let (worker, held) = take(&office, 0).await?;
	worker.append_run_log(&held, &lines(1..=3)).await?;
	// The worker talks to one replica, and the person to the other.
	let person = at(&guild, 1, "dev-person-alice");
	let mut stream = person.stream_run_log(id, &held.run_id, 0).await?;
	for number in 1..=3 {
		assert_eq!(heard(&mut stream, 20).await?.ok_or("it closed")?.number, number);
	}
	let mut slowest = Duration::ZERO;
	for number in 4..=23 {
		let started = Instant::now();
		worker.append_run_log(&held, &lines([number])).await?;
		assert_eq!(heard(&mut stream, 20).await?.ok_or("it closed")?.number, number);
		slowest = slowest.max(started.elapsed());
	}
	assert!(slowest < Duration::from_secs(1), "a line took {slowest:?}");

	// After a break it goes on where it was.
	let mut second = person.stream_run_log(id, &held.run_id, 21).await?;
	assert_eq!(heard(&mut second, 20).await?.ok_or("it closed")?.number, 22);
	assert_eq!(heard(&mut second, 20).await?.ok_or("it closed")?.number, 23);
	worker.append_run_log(&held, &lines(24..=120)).await?;
	worker.append_run_log(&held, &lines(121..=200)).await?;
	worker.submit_run(&held, &submit(), &random()).await?;
	for open in [&mut stream, &mut second] {
		let mut rest = vec![];
		while let Some(entry) = heard(open, 10).await? {
			rest.push(entry);
		}
		assert_eq!(numbers(&rest), (24..=200).collect::<Vec<_>>(), "it ended before the last line");
	}

	// The last lines may come late, and then the log is closed.
	assert_eq!(worker.append_run_log(&held, &lines([201])).await?.stored_through, 201);
	let mut late = person.stream_run_log(id, &held.run_id, 200).await?;
	assert_eq!(heard(&mut late, 20).await?.ok_or("it closed")?.number, 201);
	assert_eq!(heard(&mut late, 10).await?, None);
	// More than one read brings, although the run is over.
	let mut whole = person.stream_run_log(id, &held.run_id, 0).await?;
	let mut all = vec![];
	while let Some(entry) = heard(&mut whole, 10).await? {
		all.push(entry);
	}
	assert_eq!(numbers(&all), (1..=201).collect::<Vec<_>>());
	let before = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(61);
	guild
		.edit("runs", &format!("{id}/{}", held.run_id), |run| run["run"]["ended_at"] = before.to_string().into())
		.await?;
	let refused = worker.append_run_log(&held, &lines([202])).await.unwrap_err();
	assert_eq!((refused.code(), refused.ends_run()), (Some(ErrorCode::StaleFence), true));
	assert_eq!(office.person.list_run_log(id, &held.run_id, &after(200, None)).await?.through, 201);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_log_that_is_full_does_not_stop_the_work() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	for (field, almost) in [("through", 9_998), ("bytes", 9_999_980)] {
		let (worker, held) = take(&office, 0).await?;
		worker.append_run_log(&held, &lines([1])).await?;
		guild.edit("log_ends", &format!("{id}/{}", held.run_id), |end| end[field] = almost.into()).await?;
		let next = if field == "through" { almost + 1 } else { 2 };
		assert_eq!(worker.append_run_log(&held, &lines([next])).await?.stored_through, next);
		let refused = worker.append_run_log(&held, &lines([next + 1, next + 2])).await.unwrap_err();
		assert_eq!((refused.code(), refused.ends_run()), (Some(ErrorCode::InvalidState), false), "{field}");
		worker.submit_run(&held, &submit(), &random()).await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_loses_access_hears_no_more_of_the_log() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, 1).await?;
	let id = &office.workspace.id;
	office.person.put_member(id, "bob", &PutMember { role: Role::Viewer, display_name: "Bob".into() }).await?;
	let (worker, held) = take(&office, 0).await?;
	worker.append_run_log(&held, &lines([1])).await?;
	let mut stream = at(&guild, 1, "dev-person-bob").stream_run_log(id, &held.run_id, 0).await?;
	assert_eq!(heard(&mut stream, 20).await?.ok_or("it closed")?.number, 1);
	office.person.remove_member(id, "bob").await?;
	worker.append_run_log(&held, &lines([2])).await?;
	assert_eq!(heard(&mut stream, 30).await?, None);
	guild.clean().await
}
