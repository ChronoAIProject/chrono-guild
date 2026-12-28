//! The clock of the stand-in, which a test moves forward to see what happens later. Only data in memory has such a clock.

use axum::{body::Bytes, extract::State, response::Response};
use guild_contract::{common::Timestamp, error::ErrorCode};
use serde::{Deserialize, Serialize};

use crate::{
	app::Shared,
	cx::Reply,
	docs::{ConnectionDoc, OutageDoc, StreamDoc},
	fault::{Fault, refuse},
	http::answer,
	store::Query,
};

/// As long as the longest period of a limit.
const MOST_SECONDS: u32 = 2_678_400;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Forward {
	forward_seconds: u32,
}

#[derive(Serialize)]
struct Moved {
	now: Timestamp,
}

pub async fn forward(State(app): State<Shared>, body: Bytes) -> Response {
	answer(moved(&app, &body).await)
}

async fn moved(app: &Shared, body: &[u8]) -> Result<Reply, Fault> {
	let wanted = serde_json::from_slice(body).ok().map(|Forward { forward_seconds }| forward_seconds);
	let Some(seconds) = wanted.filter(|seconds| (1..=MOST_SECONDS).contains(seconds)) else {
		let detail = format!("The body is not {{\"forward_seconds\": n}} with a number from 1 to {MOST_SECONDS}.");
		return Err(refuse(ErrorCode::InvalidRequest, detail));
	};
	let by_ms = i64::from(seconds) * 1000;
	// Nobody else reads or writes until the commit.
	let mut tx = app.store.begin().await?;
	if !tx.forward(by_ms) {
		return Err(refuse(ErrorCode::InvalidState, "Only a stand-in without a database has a clock that moves."));
	}
	if let Some(mut doc) = tx.get::<OutageDoc>(OutageDoc::KEY).await? {
		doc.outages.moved(by_ms);
		tx.put(&doc).await?;
	}
	let later = |at: Timestamp| Timestamp(at.0 + jiff::SignedDuration::from_millis(by_ms));
	// Whoever has a stream open was there all the time.
	for mut stream in tx.find::<StreamDoc>(Query::default()).await? {
		if !app.feeds.is_open(stream.runtime_id.as_str()) {
			continue;
		}
		let connections = Query::default().is("stream", stream.runtime_id.as_str());
		for mut doc in tx.find::<ConnectionDoc>(connections).await? {
			doc.connection.last_seen_at = doc.connection.last_seen_at.map(later);
			tx.put(&doc).await?;
		}
		stream.confirmed_at = stream.confirmed_at.map(later);
		tx.put(&stream).await?;
	}
	tx.commit().await?;
	app.due.look_at_all();
	Reply::json(200, &Moved { now: Timestamp(app.store.now()) })
}
