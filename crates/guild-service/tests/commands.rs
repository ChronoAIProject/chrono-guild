//! How often one write asks the database. The commands of a transaction go one after the other, so each of
//! them makes the caller wait for the way to the database and back.

mod support;

use guild_client::{
	Held,
	contract::{runtime::Delivery, work::*},
};
use support::*;

/// What the transaction asked for that stored the answer to the last request.
fn asked(line: &Line) -> Outcome<Vec<String>> {
	let heard = line.heard();
	let answered = heard.iter().rfind(|asked| asked.what.starts_with("bulkWrite") && asked.names("replays"));
	let own = answered.and_then(|asked| asked.transaction.as_ref()).ok_or("no request stored its answer")?;
	Ok(heard.iter().filter(|asked| asked.transaction.as_ref() == Some(own)).map(|asked| asked.what.clone()).collect())
}

/// The work that happens most: it starts, an agent claims it, and the agent hands in its result.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_asks_the_database_only_as_often_as_it_must() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let url = format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port);
	let guild = Guild::with(1, vec![("GUILD_MONGODB_URL", url)]).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 9).await?;
	let (id, worker) = (&office.workspace.id, office.worker(0));
	let result = Submission { summary: "Done".into(), output: None };
	let result = Submit { result, artifacts: vec![], model: None, usage: None, continuation: None };
	let mut rounds = vec![];
	// A write that has to run again first locks what it lost before. One of these has nothing in its way.
	for _ in 0..3 {
		line.heard();
		let item = office.assign(0).await?;
		let create = asked(&line)?;
		let run = worker.claim_work_item(id, &item.id, &claim(None), &random()).await?;
		let claim = asked(&line)?;
		worker.submit_run(&Held::from(&run), &result, &random()).await?;
		rounds.push([create, claim, asked(&line)?]);
	}
	for (n, (name, most)) in [("create", 11), ("claim", 16), ("submit", 14)].into_iter().enumerate() {
		let least = rounds.iter().map(|round| &round[n]).min_by_key(|asked| asked.len()).ok_or("no round")?;
		assert_eq!(least.len(), most, "a {name} asks for {least:#?}");
	}
	guild.clean().await
}
