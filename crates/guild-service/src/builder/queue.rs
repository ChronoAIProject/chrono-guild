use std::{collections::BTreeMap, time::Duration};

use base64::{Engine as _, prelude::BASE64_URL_SAFE_NO_PAD};
use guild_contract::builder::{Request, ResultLine};
use tokio::time::{Instant, sleep, timeout_at};

use super::Client;
use crate::{
	app::Shared,
	background::{drained, in_time, interval, report},
	boxed::boxed,
	cx::Cx,
	docs::{BuildClaim, BuildPause, BuildTurnDoc, BuilderDoc, ContractDoc, ContractVersionDoc, WorkspaceDoc, within},
	erasure::by,
	fault::Fault,
	store::{Query, Tx, Waiting},
	vault::random,
};

const ACCEPT_MS: i64 = 15_000;
const BUILD_MS: i64 = 120_000;
const POLL: Duration = Duration::from_secs(1);

pub(crate) async fn work(app: Shared) {
	let Some(client) = &app.builder else { return };
	tokio::join!(dispatch(&app, client), measure(&app));
}

async fn measure(app: &Shared) {
	let mut draining = app.draining.subscribe();
	let mut tick = interval(Duration::from_secs(2));
	loop {
		tokio::select! {
			() = drained(&mut draining) => break,
			_ = tick.tick() => {}
		}
		let read = async {
			let mut look = app.store.look().await?;
			let builder = look.get::<BuilderDoc>(BuilderDoc::KEY).await?.unwrap_or_default();
			let groups = look.waiting(builder.claim.as_ref().map(|c| c.version.as_str())).await?;
			let count: i64 = groups.iter().map(|g| g.count).sum();
			let now = jiff::Timestamp::now().as_millisecond();
			let oldest = groups.iter().map(|g| g.saved_ms).min().unwrap_or(now);
			metrics::gauge!("guild_contract_builds_waiting").set(count as f64);
			metrics::gauge!("guild_contract_builds_oldest_seconds").set((now - oldest).max(0) as f64 / 1000.);
			Ok(())
		};
		report("count waiting builds", in_time(read).await);
	}
}

enum Next {
	Idle,
	Expired(String),
	Send(Request, Instant),
}

enum End {
	Shutdown,
	Expired,
	Lost,
	Answer(ResultLine),
}

async fn dispatch(app: &Shared, client: &Client) {
	let mut draining = app.draining.subscribe();
	while !*draining.borrow() {
		let (attempt, end) = match in_time(claim(app)).await {
			Ok(Next::Send(request, deadline)) => {
				let end = tokio::select! {
					biased;
					() = drained(&mut draining) => End::Shutdown,
					line = exchange(app, client, &request, deadline) => line.map_or(End::Lost, End::Answer),
				};
				(request.attempt_id, end)
			}
			Ok(Next::Expired(id)) => (id, End::Expired),
			other => {
				report("claim workflow build", other.map(|_| ()));
				tokio::select! {
					() = drained(&mut draining) => break,
					() = sleep(POLL) => continue,
				}
			}
		};
		let finish = async {
			loop {
				match boxed(|| complete(app, &attempt, &end)).await {
					Err(Fault::Conflict) => sleep(Duration::from_millis(20)).await,
					done => return done,
				}
			}
		};
		report("finish workflow build", in_time(finish).await);
	}
}

async fn exchange(app: &Shared, client: &Client, request: &Request, deadline: Instant) -> Option<ResultLine> {
	let reply = timeout_at(deadline, client.send(request)).await.ok()??;
	let accepted = Instant::now();
	let id = &request.attempt_id;
	let accept = async {
		loop {
			let mut tx = app.store.begin().await?;
			let Some((mut builder, now)) = tx.get_dated::<BuilderDoc>(BuilderDoc::KEY).await? else { return Ok(false) };
			let Some(claim) = &mut builder.claim else { return Ok(false) };
			if claim.attempt_id != *id || claim.until_ms <= now || claim.image_id.is_some() {
				return Ok(false);
			}
			claim.image_id = Some(reply.image.clone());
			claim.until_ms = now + BUILD_MS - accepted.elapsed().as_millis() as i64;
			builder.pause = None;
			tx.put(&builder).await?;
			match tx.commit().await {
				Err(Fault::Conflict) => sleep(Duration::from_millis(20)).await,
				done => return done.map(|()| true),
			}
		}
	};
	if !in_time(accept).await.ok()? {
		return None;
	}
	timeout_at(accepted + Duration::from_millis(BUILD_MS as u64), reply.result()).await.ok()?
}

async fn claim(app: &Shared) -> Result<Next, Fault> {
	let mut tx = app.store.begin().await?;
	let (mut builder, now) = tx.get_dated::<BuilderDoc>(BuilderDoc::KEY).await?.unwrap_or_default();
	if let Some(claim) = builder.claim {
		return Ok(if claim.until_ms <= now { Next::Expired(claim.attempt_id) } else { Next::Idle });
	}
	if builder.pause.as_ref().is_some_and(|pause| now < pause.until_ms) {
		return Ok(Next::Idle);
	}
	let Some(head) = next(&mut tx).await? else { return Ok(Next::Idle) };
	let Some(version) = tx.get::<ContractVersionDoc>(&head.version).await?.filter(ContractVersionDoc::waiting) else {
		return Ok(Next::Idle);
	};
	let Some(files) = version.version.source else { return Ok(Next::Idle) };
	let deadline = Instant::now() + Duration::from_millis(ACCEPT_MS as u64);
	let Some((workspace, now)) = tx.get_dated::<WorkspaceDoc>(head.workspace.as_str()).await? else {
		return Ok(Next::Idle);
	};
	// A concurrent archive or transfer must win or lose together with the turn.
	tx.hold(&workspace).await?;
	let owner = workspace.workspace.owner;
	let mut turns = tx.get::<BuildTurnDoc>(&BuildTurnDoc::key_for(&owner)).await?.unwrap_or_else(|| BuildTurnDoc {
		owner,
		last_turn: 0,
		workspaces: BTreeMap::new(),
	});
	turns.last_turn = now;
	turns.workspaces.insert(head.workspace, now);
	tx.put(&turns).await?;
	let attempt_id = BASE64_URL_SAFE_NO_PAD.encode(random::<16>());
	builder.claim = Some(BuildClaim {
		attempt_id: attempt_id.clone(),
		version: head.version,
		until_ms: now + ACCEPT_MS,
		image_id: None,
	});
	tx.put(&builder).await?;
	tx.commit().await?;
	Ok(Next::Send(Request { attempt_id, outline: files.outline, source: files.rust }, deadline))
}

async fn next(tx: &mut Tx) -> Result<Option<Waiting>, Fault> {
	let waiting = tx.waiting(None).await?;
	if waiting.is_empty() {
		return Ok(None);
	}
	let spaces = Query::default().among(waiting.iter().map(|g| g.workspace.to_string()).collect());
	// Only active workspaces have an owner search field.
	let owners = tx.fields_of::<WorkspaceDoc>(spaces, "owner").await?;
	let owners: BTreeMap<_, _> =
		owners.into_iter().filter_map(|(key, mut values)| Some((key, by(&values.pop()?)))).collect();
	let turns = tx
		.glance(owners.values().cloned(), 1 << 20, |doc: BuildTurnDoc| (BuildTurnDoc::key_for(&doc.owner), doc))
		.await?;
	let turns: BTreeMap<_, _> = turns.into_iter().collect();
	Ok(waiting
		.into_iter()
		.filter_map(|g| {
			let owner = owners.get(g.workspace.as_str())?;
			let turn = turns.get(owner);
			let last = turn.map_or(0, |d| d.last_turn);
			let workspace = turn.and_then(|d| d.workspaces.get(&g.workspace)).copied().unwrap_or(0);
			Some(((last, workspace, g.saved_ms), g))
		})
		.min_by_key(|(order, _)| *order)
		.map(|(_, g)| g))
}

async fn complete(app: &Shared, attempt: &str, end: &End) -> Result<(), Fault> {
	let mut cx = Cx::begin(app, None).await?;
	let Some((mut builder, now)) = cx.tx.get_dated::<BuilderDoc>(BuilderDoc::KEY).await? else { return Ok(()) };
	let Some(claim) = builder.claim.take().filter(|c| c.attempt_id == attempt) else { return Ok(()) };
	// Acceptance can extend the same attempt between the expiry scan and this transaction.
	if matches!(end, End::Expired) && now < claim.until_ms {
		return Ok(());
	}
	if matches!(end, End::Shutdown) {
		cx.tx.put(&builder).await?;
		return cx.commit().await;
	}
	if claim.image_id.is_none() {
		let delay_ms = builder.pause.map_or(1000, |p| (p.delay_ms * 2).min(300_000));
		builder.pause = Some(BuildPause { until_ms: now + delay_ms, delay_ms });
	}
	cx.tx.put(&builder).await?;
	let Some(mut doc) = cx.tx.get::<ContractVersionDoc>(&claim.version).await?.filter(ContractVersionDoc::waiting)
	else {
		return cx.commit().await;
	};
	let Some(mut contract) = cx.tx.get::<ContractDoc>(&within(&doc.workspace_id, &doc.contract_id)).await? else {
		return cx.commit().await;
	};
	// Workspace erasure removes the workspace before it sweeps the versions.
	if cx.tx.get::<WorkspaceDoc>(doc.workspace_id.as_str()).await?.is_none() {
		return cx.commit().await;
	}
	cx.load_workspace(doc.workspace_id.as_str()).await?;
	let outcome = if let Some(image) = claim.image_id {
		let result = match end {
			End::Answer(line)
				if now < claim.until_ms && line.attempt_id == attempt && line.image_id.eq_ignore_ascii_case(&image) =>
			{
				Some(line)
			}
			_ => None,
		};
		doc.record(image, result)
	} else {
		let at = jiff::Timestamp::from_millisecond(builder.pause.unwrap().until_ms).map_err(Fault::internal)?;
		doc.wait(format!("Waiting for the builder. Guild will try again at {at}."));
		"waiting"
	};
	cx.tx.put(&doc).await?;
	contract.save(&mut cx, &["build"]).await?;
	cx.commit().await?;
	if doc.stopped == Some(true) {
		tracing::warn!(attempt_id = attempt, "workflow build stopped after three attempts");
	}
	if outcome != "waiting" {
		let elapsed = (BUILD_MS + now - claim.until_ms).clamp(0, BUILD_MS);
		metrics::counter!("guild_contract_builds_total", "outcome" => outcome).increment(1);
		metrics::histogram!("guild_contract_build_seconds").record(elapsed as f64 / 1000.);
	}
	Ok(())
}
