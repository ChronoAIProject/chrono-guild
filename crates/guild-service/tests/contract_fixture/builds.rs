use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::{
	Json, Router,
	body::Body,
	http::StatusCode,
	response::{IntoResponse, Response},
	routing::post,
};
use futures_util::{StreamExt, stream};
use guild_contract::{
	builder::{Accepted, Outcome as Build, Record, Refusal, Request, ResultLine},
	erasure::{CreateErasure, ErasureState},
	org::{Lifecycle, Owner, PutMember, Role, UpdateWorkspace},
};
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use mongodb::bson::{Document, doc};
use tokio::{
	net::TcpListener,
	sync::{mpsc, oneshot},
	time::timeout,
};
use tokio_rustls::{
	TlsAcceptor,
	rustls::{
		RootCertStore, ServerConfig,
		crypto::aws_lc_rs,
		pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
		server::WebPkiClientVerifier,
	},
};

use super::*;

const IMAGE: &str = "0123456789abcdef0123456789abcdef01234567";

struct Attempt {
	input: Request,
	reply: oneshot::Sender<Response>,
}

struct Pending {
	input: Request,
	answer: oneshot::Sender<ResultLine>,
}

impl Attempt {
	fn accept(self) -> Pending {
		let first = Accepted { accepted: true, attempt_id: self.input.attempt_id.clone(), image_id: IMAGE.into() };
		let (answer, result) = oneshot::channel::<ResultLine>();
		let lines = stream::once(async move { Ok::<_, Infallible>(serde_json::to_string(&first).unwrap() + "\n") })
			.chain(stream::once(async move {
				Ok(result.await.map(|line| serde_json::to_string(&line).unwrap() + "\n").unwrap_or_default())
			}));
		self.reply.send(Body::from_stream(lines).into_response()).unwrap();
		Pending { input: self.input, answer }
	}
}

impl Pending {
	fn finish(self, result: Build) {
		let message =
			matches!(result, Build::TooLong).then(|| "The build reached 90 seconds. Split long proofs.".into());
		let line = ResultLine { attempt_id: self.input.attempt_id, image_id: IMAGE.into(), message, result };
		let _ = self.answer.send(line);
	}

	fn build(self) {
		let hash = guild_service::vault::sha256(&[self.input.outline.as_bytes(), self.input.source.as_bytes()]);
		let record = serde_json::from_value(json!({
			"outline_sha256": body_digest(self.input.outline.as_bytes()), "contract_sha256": body_digest(self.input.source.as_bytes()),
			"number": 1, "state":"built", "hash":hash, "outline":outline(), "promises":[], "proven":false, "examples":[],
			"published_by":{"type":"system"}, "published_at":"2020-01-01T00:00:00Z",
			"build":{"source_sha256":hash,"module_sha256":body_digest(GUEST), "compiler":"1","verus":"1","library":"1",
				"built_by":{"type":"system"},"built_at":"2020-01-01T00:00:00Z"}
		})).unwrap();
		self.finish(Build::Built { record, module: BASE64_STANDARD.encode(GUEST) });
	}
}

struct Builder {
	url: String,
	requests: mpsc::Receiver<Attempt>,
}

impl Builder {
	async fn listen() -> Outcome<Self> {
		let provider = Arc::new(aws_lc_rs::default_provider());
		let mut roots = RootCertStore::empty();
		roots.add(CertificateDer::from_pem_file(format!("{TLS}/ca.crt"))?)?;
		let clients = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build()?;
		let cert = CertificateDer::from_pem_file(format!("{TLS}/server.crt"))?;
		let key = PrivateKeyDer::from_pem_file(format!("{TLS}/server.key"))?;
		let config = ServerConfig::builder_with_provider(provider)
			.with_safe_default_protocol_versions()?
			.with_client_cert_verifier(clients)
			.with_single_cert(vec![cert], key)?;
		let tls = TlsAcceptor::from(Arc::new(config));
		let listener = TcpListener::bind("127.0.0.1:0").await?;
		let url = format!("https://{}", listener.local_addr()?);
		let (incoming, requests) = mpsc::channel(8);
		let router = Router::new().route(
			"/v1/builds",
			post(move |Json(input): Json<Request>| async move {
				let (reply, response) = oneshot::channel();
				let _ = incoming.send(Attempt { input, reply }).await;
				response.await.unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
			}),
		);
		tokio::spawn(async move {
			while let Ok((socket, _)) = listener.accept().await {
				let accept = tls.accept(socket);
				let service = TowerToHyperService::new(router.clone());
				tokio::spawn(async move {
					if let Ok(conn) = accept.await {
						let _ = hyper::server::conn::http1::Builder::new()
							.keep_alive(false)
							.serve_connection(TokioIo::new(conn), service)
							.await;
					}
				});
			}
		});
		Ok(Self { url, requests })
	}

	async fn enable(&self, guild: &mut Guild) -> Outcome {
		guild.settings.extend([
			("GUILD_CONTRACT_BUILDS", "true".into()),
			("GUILD_BUILDER_URL", self.url.clone()),
			("GUILD_BUILDER_CA", format!("{TLS}/ca.crt")),
			("GUILD_BUILDER_CERT", format!("{TLS}/server.crt")),
			("GUILD_BUILDER_KEY", format!("{TLS}/server.key")),
		]);
		guild.add().await
	}

	async fn next(&mut self) -> Outcome<Attempt> {
		Ok(timeout(Duration::from_secs(12), self.requests.recv()).await?.ok_or("builder closed")?)
	}
}

fn files(source: &str) -> CreateContract {
	CreateContract::Source { outline: outline().to_string(), source: source.into() }
}

async fn finished(person: &Client, id: &WorkspaceId, cid: &ContractId, n: u32) -> Outcome<ContractVersion> {
	until("build finished", 15, async || {
		let version = person.get_contract_version(id, cid, n).await?;
		Ok((version.state != VersionState::Submitted).then_some(version))
	})
	.await
}

#[tokio::test(flavor = "multi_thread")]
async fn builds_old_and_new_saves_on_either_server_without_replacing_the_publisher() -> Outcome {
	let (mut guild, o) = setup(1).await?;
	let (p, id) = (&o.person, &o.workspace.id);
	let cid = p.create_contract(id, &files("old"), &random()).await?.id;
	let table = guild.data().await?.collection::<Document>("contract_versions");
	guild
		.edit("contract_versions", &format!("{id}/{cid}/0000000001"), |d| {
			d.as_object_mut().unwrap().remove("built_in");
		})
		.await?;
	table.update_many(doc! {}, doc! {"$set":{"i.v":1}, "$unset":{"i.waiting":"", "i.saved_ms":""}}).await?;
	let mut builder = Builder::listen().await?;
	assert!(guild.all("builder").await?.is_empty());
	builder.enable(&mut guild).await?;
	until("the old submission is indexed", 35, async || {
		Ok((table.count_documents(doc! {"i.v":2}).await? == 1).then_some(()))
	})
	.await?;
	let old = builder.next().await?;
	assert_eq!(old.input.source, "old");
	let mut saved = vec![p.get_contract_version(id, &cid, 1).await?];
	for (replica, source) in guild.replicas.iter().zip(["off", "on"]) {
		let caller = client(&replica.url, "dev-person-alice");
		saved.push(caller.publish_contract_version(id, &cid, &files(source), &random()).await?);
	}
	old.accept().build();
	for source in ["off", "on"] {
		let a = builder.next().await?;
		assert_eq!(a.input.source, source);
		a.accept().build();
	}
	for prior in saved {
		let v = finished(p, id, &cid, prior.number).await?;
		assert_eq!((v.state, v.contract_id, v.number), (VersionState::Built, Some(cid.clone()), prior.number));
		assert_eq!((v.hash, v.published_at, v.published_by), (prior.hash, prior.published_at, prior.published_by));
		assert!(v.source.is_some() && v.approval.is_none());
	}
	let contract = p.get_contract(id, &cid).await?;
	assert_eq!(contract.newest_version, 3);
	assert_eq!(contract.revision.0, 6);
	guild.clean().await
}

async fn space(p: &Client, owner: Owner) -> Outcome<WorkspaceId> {
	let create = serde_json::from_value(json!({
		"owner":owner, "name":"Examples", "key_prefix": format!("W{}", &random().to_uppercase()[..8])
	}))?;
	Ok(p.create_workspace(&create, &random()).await?.id)
}

async fn turns(organization: bool) -> Outcome {
	let mut builder = Builder::listen().await?;
	let mut guild = Guild::with(0, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	builder.enable(&mut guild).await?;
	guild.add().await?;
	let first = client(&guild.url, "dev-person-alice");
	let other = client(&guild.url, if organization { "dev-person-alice" } else { "dev-person-bob" });
	let owner = |id: &str| if organization { Owner::Organization("org".into()) } else { Owner::Person(id.into()) };
	let a = space(&first, owner("alice")).await?;
	let b = space(&other, owner("bob")).await?;
	let cid = first.create_contract(&a, &files("first"), &random()).await?.id;
	let first_build = builder.next().await?.accept();
	for n in 2..=51 {
		first.publish_contract_version(&a, &cid, &files(&format!("number {n}")), &random()).await?;
	}
	other.create_contract(&b, &files("other"), &random()).await?;
	first_build.build();
	let second = builder.next().await?;
	assert_eq!(second.input.source, "other");
	second.accept().build();
	let third = builder.next().await?;
	assert_eq!(third.input.source, "number 2");
	third.accept().build();
	assert_eq!(finished(&first, &a, &cid, 2).await?.state, VersionState::Built);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_owner_goes_before_fifty_more_versions() -> Outcome {
	turns(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_organizations_other_workspace_goes_before_fifty_more_versions() -> Outcome {
	turns(true).await
}

#[tokio::test(flavor = "multi_thread")]
async fn archived_workspaces_wait_until_active() -> Outcome {
	let (mut guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let cid = p.create_contract(id, &files("archived"), &random()).await?.id;
	let state = |state| UpdateWorkspace { state: Some(state), ..Default::default() };
	let revision = p.get_workspace(id).await?.revision;
	let archived = p.update_workspace(id, revision, &state(Lifecycle::Archived), &random()).await?;
	let mut builder = Builder::listen().await?;
	builder.enable(&mut guild).await?;
	let b = space(p, Owner::Person("alice".into())).await?;
	p.create_contract(&b, &files("active"), &random()).await?;
	let first = builder.next().await?;
	assert_eq!(first.input.source, "active");
	first.accept().build();
	p.update_workspace(id, archived.revision, &state(Lifecycle::Active), &random()).await?;
	builder.next().await?.accept().build();
	assert_eq!(finished(p, id, &cid, 1).await?.state, VersionState::Built);
	guild.clean().await
}

async fn claim_state(guild: &Guild, accepted: bool) -> Outcome<Value> {
	until("claim of the right phase", 5, async || {
		let doc = guild.all("builder").await?.remove(0);
		Ok((doc["claim"].is_object() && doc["claim"]["image_id"].is_string() == accepted).then(|| doc["claim"].clone()))
	})
	.await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_claimants_send_one_request_and_wait_past_the_background_deadline() -> Outcome {
	let mut guild = Guild::with(0, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	let mut builder = Builder::listen().await?;
	builder.enable(&mut guild).await?;
	guild.add().await?;
	let p = &client(&guild.url, "dev-person-alice");
	let id = &space(p, Owner::Person("alice".into())).await?;
	let cid = p.create_contract(id, &files("slow"), &random()).await?.id;
	let a = builder.next().await?;
	let before = claim_state(&guild, false).await?;
	let pending = a.accept();
	let after = claim_state(&guild, true).await?;
	assert_eq!(before["attempt_id"], after["attempt_id"]);
	let delta = after["until_ms"].as_i64().unwrap() - before["until_ms"].as_i64().unwrap();
	assert!((105_000..110_000).contains(&delta));
	assert!(timeout(Duration::from_secs(13), builder.requests.recv()).await.is_err());
	pending.build();
	assert_eq!(finished(p, id, &cid, 1).await?.state, VersionState::Built);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn busy_builder_and_disconnect_do_not_use_tries_or_lose_later_saves() -> Outcome {
	let (mut guild, o) = setup(1).await?;
	let (id, p) = (&o.workspace.id, &o.person);
	let mut builder = Builder::listen().await?;
	builder.enable(&mut guild).await?;
	let cid = p.create_contract(id, &files("1"), &random()).await?.id;
	drop(builder.next().await?);
	for n in 2..=24 {
		p.publish_contract_version(id, &cid, &files(&n.to_string()), &random()).await?;
	}
	let waiting = p.get_contract_version(id, &cid, 1).await?;
	assert_eq!(waiting.state, VersionState::Submitted);
	assert!(waiting.problems[0].text.contains("builder"));
	let next = builder.next().await?;
	assert_eq!(next.input.source, "1");
	next.reply.send(Body::empty().into_response()).unwrap();
	for n in 1..=24 {
		let a = builder.next().await?;
		assert_eq!(a.input.source, n.to_string());
		a.accept().build();
	}
	finished(p, id, &cid, 24).await?;
	let versions = guild.all("contract_versions").await?;
	assert_eq!(versions.len(), 24);
	assert!(versions.iter().all(|doc| doc["tries"] == 1 && doc["version"]["state"] == "built"));
	guild.clean().await
}

async fn expire(guild: &Guild) -> Outcome {
	guild.edit("builder", "all", |doc| doc["claim"]["until_ms"] = json!(0)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn lost_servers_charge_only_accepted_attempts_and_a_normal_stop_returns_the_claim() -> Outcome {
	let (mut guild, o) = setup(1).await?;
	let (p, id) = (&o.person, &o.workspace.id);
	let mut builder = Builder::listen().await?;
	builder.enable(&mut guild).await?;
	let cid = p.create_contract(id, &files("lost"), &random()).await?.id;
	let _silent = builder.next().await?;
	guild.replicas[1].kill().await;
	expire(&guild).await?;
	guild.add().await?;
	let _lost = builder.next().await?.accept();
	claim_state(&guild, true).await?;
	guild.replicas[2].kill().await;
	expire(&guild).await?;
	guild.add().await?;
	let _stopped = builder.next().await?.accept();
	claim_state(&guild, true).await?;
	guild.replicas[3].stop().await?;
	until("orderly stop", 20, async || Ok(guild.replicas[3].ended().then_some(()))).await?;
	assert!(guild.all("builder").await?[0]["claim"].is_null());
	guild.add().await?;
	builder.next().await?.accept().build();
	assert_eq!(finished(p, id, &cid, 1).await?.state, VersionState::Built);
	assert_eq!(guild.all("contract_versions").await?[0]["tries"], 2);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn late_answers_cannot_win_before_or_after_a_new_attempt() -> Outcome {
	let (mut guild, o) = setup(1).await?;
	let (p, id) = (&o.person, &o.workspace.id);
	let mut builder = Builder::listen().await?;
	builder.enable(&mut guild).await?;
	let cid = p.create_contract(id, &files("late"), &random()).await?.id;
	let first = builder.next().await?.accept();
	claim_state(&guild, true).await?;
	expire(&guild).await?;
	first.build();
	let second = builder.next().await?.accept();
	claim_state(&guild, true).await?;
	guild.add().await?;
	expire(&guild).await?;
	let third = builder.next().await?.accept();
	assert_ne!(third.input.attempt_id, second.input.attempt_id);
	claim_state(&guild, true).await?;
	second.build();
	third.finish(Build::Refused { refusal: Refusal::Problems { problems: vec![problem("proof failed")] } });
	let v = finished(p, id, &cid, 1).await?;
	assert_eq!(v.state, VersionState::Refused);
	assert_eq!(v.problems, vec![problem("proof failed")]);
	assert_eq!(guild.all("contract_versions").await?[0]["tries"], 3);
	guild.clean().await
}

fn problem(text: &str) -> Problem {
	Problem { file: "contract.rs".into(), line: 7, column: 3, text: text.into() }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_accepted_image_and_submitted_files_can_supply_a_build() -> Outcome {
	let (mut guild, o) = setup(1).await?;
	let mut builder = Builder::listen().await?;
	builder.enable(&mut guild).await?;
	let (p, id) = (&o.person, &o.workspace.id);
	let cid = p.create_contract(id, &files("saved"), &random()).await?.id;
	let mut different = builder.next().await?.accept();
	different.input.source = "different".into();
	different.build();
	let wrong = builder.next().await?.accept();
	let line = ResultLine {
		attempt_id: wrong.input.attempt_id,
		image_id: "a".repeat(40),
		message: None,
		result: Build::Refused { refusal: Refusal::Problems { problems: vec![problem("other image")] } },
	};
	assert!(wrong.answer.send(line).is_ok());
	let next = builder.next().await?;
	assert_eq!(next.input.source, "saved");
	next.accept().build();
	let v = finished(p, id, &cid, 1).await?;
	assert_eq!(v.state, VersionState::Built);
	assert!(v.problems.is_empty());
	assert_eq!(guild.all("contract_versions").await?[0]["tries"], 3);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_refuse_after_two_tries_and_builder_failures_stop_after_three() -> Outcome {
	let (mut guild, o) = setup(1).await?;
	let (p, id) = (&o.person, &o.workspace.id);
	let mut builder = Builder::listen().await?;
	builder.enable(&mut guild).await?;
	guild.add().await?;
	let cid = p.create_contract(id, &files("slow"), &random()).await?.id;
	for (n, reason) in [(1, "90 seconds. Split long proofs"), (2, "memory")] {
		if n == 2 {
			p.publish_contract_version(id, &cid, &files("large"), &random()).await?;
		}
		for _ in 0..2 {
			builder.next().await?.accept().finish(if n == 1 { Build::TooLong } else { Build::TooMuchMemory });
		}
		let v = finished(p, id, &cid, n).await?;
		assert_eq!(v.state, VersionState::Refused);
		assert!(v.problems[0].text.contains(reason));
	}
	let secret = "private-program-marker";
	p.publish_contract_version(id, &cid, &files(secret), &random()).await?;
	builder.next().await?.accept().finish(Build::ToolFault);
	let lost = builder.next().await?.accept();
	claim_state(&guild, true).await?;
	drop(lost);
	let wrong = builder.next().await?.accept();
	let _ = wrong.answer.send(ResultLine {
		attempt_id: "earlier".into(),
		image_id: IMAGE.into(),
		message: None,
		result: Build::TooLong,
	});
	until("stopped", 10, async || {
		let docs = guild.all("contract_versions").await?;
		Ok((docs[2]["stopped"] == true).then_some(()))
	})
	.await?;
	let v = p.get_contract_version(id, &cid, 3).await?;
	assert_eq!(v.state, VersionState::Submitted);
	assert!(v.problems[0].text.contains("builder"));
	let versions = guild.all("contract_versions").await?;
	assert_eq!(versions[2]["build_status"]["state"], "stopped");
	assert_eq!(versions.iter().map(|d| d["tries"].as_u64().unwrap()).collect::<Vec<_>>(), [2, 2, 3]);
	let logs = guild.replicas.iter().map(|r| r.log.lock().unwrap().join(" ")).collect::<String>();
	assert!(logs.contains("stopped") && !logs.contains(secret));
	p.publish_contract_version(id, &cid, &files(secret), &random()).await?;
	builder.next().await?.accept().build();
	assert_eq!(finished(p, id, &cid, 4).await?.state, VersionState::Built);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn large_files_are_saved_and_proof_errors_keep_the_location() -> Outcome {
	let (mut guild, o) = setup(1).await?;
	let (p, id) = (&o.person, &o.workspace.id);
	let mut builder = Builder::listen().await?;
	builder.enable(&mut guild).await?;
	let program = "a".repeat(65537);
	let cid = p.create_contract(id, &files(&program), &random()).await?.id;
	let oversized = builder.next().await?;
	assert_eq!(oversized.input.source, program);
	oversized.accept().finish(Build::Refused {
		refusal: Refusal::Problems { problems: vec![problem("contract.rs exceeds 64 KiB")] },
	});
	let v = finished(p, id, &cid, 1).await?;
	assert_eq!(v.source.unwrap().rust, program);
	assert!(v.problems[0].text.contains("64 KiB"));
	p.publish_contract_version(id, &cid, &files("proof"), &random()).await?;
	let attempt = builder.next().await?.accept();
	let mut version = p.get_contract_version(id, &cid, 2).await?;
	let error = problem("The proof did not show that the second review follows the edit.");
	version.source = None;
	version.state = VersionState::Refused;
	version.problems = vec![error.clone()];
	let record = Record {
		outline_sha256: body_digest(attempt.input.outline.as_bytes()),
		contract_sha256: body_digest(b"proof"),
		version,
	};
	attempt.finish(Build::Refused { refusal: Refusal::Record(Box::new(record)) });
	let refused = finished(p, id, &cid, 2).await?;
	assert_eq!(refused.state, VersionState::Refused);
	assert_eq!(refused.problems, vec![error]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn erasure_during_a_build_wins_even_when_the_owner_changes() -> Outcome {
	for transfer in [false, true] {
		let (mut guild, o) = setup(1).await?;
		let (p, id) = (&o.person, &o.workspace.id);
		let mut builder = Builder::listen().await?;
		builder.enable(&mut guild).await?;
		let other = client(&guild.url, "dev-person-bob");
		p.put_member(id, "bob", &PutMember::new("Reviewer", Role::Admin)).await?;
		let (author, remaining, subject) = if transfer { (p, &other, "alice") } else { (&other, p, "bob") };
		let cid = author.create_contract(id, &files("erase"), &random()).await?.id;
		let a = builder.next().await?.accept();
		claim_state(&guild, true).await?;
		if !transfer {
			p.remove_member(id, subject).await?;
		}
		let root = client(&guild.url, "dev-person-root");
		let request = CreateErasure {
			workspace_id: id.clone(),
			member: subject.into(),
			erase_text: true,
			erase_workspace: false,
			new_owner: transfer.then(|| "bob".into()),
		};
		let job = root.create_erasure(&request, &random()).await?;
		guild.age_erasure(&job.id).await?;
		until("erasure", 90, async || Ok((root.get_erasure(&job.id).await?.state == ErasureState::Done).then_some(())))
			.await?;
		a.build();
		until("claim returned", 10, async || Ok(guild.all("builder").await?[0]["claim"].is_null().then_some(())))
			.await?;
		let v = remaining.get_contract_version(id, &cid, 1).await?;
		assert!(v.source.is_none() && v.build.is_none() && v.problems.is_empty());
		assert!(guild.all("contract_versions").await?[0]["module"].is_null());
		guild.clean().await?;
	}
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_the_workspace_during_a_build_releases_the_place() -> Outcome {
	let (mut guild, o) = setup(1).await?;
	let mut builder = Builder::listen().await?;
	builder.enable(&mut guild).await?;
	let id = &o.workspace.id;
	o.person.create_contract(id, &files("removed"), &random()).await?;
	let pending = builder.next().await?.accept();
	claim_state(&guild, true).await?;
	let root = client(&guild.url, "dev-person-root");
	let request = CreateErasure {
		workspace_id: id.clone(),
		member: "alice".into(),
		erase_text: false,
		erase_workspace: true,
		new_owner: None,
	};
	root.create_erasure(&request, &random()).await?;
	let other = space(&o.person, Owner::Person("alice".into())).await?;
	o.person.create_contract(&other, &files("next"), &random()).await?;
	pending.build();
	let a = builder.next().await?;
	assert_eq!(a.input.source, "next");
	a.accept().build();
	guild.clean().await
}

#[cfg(guild_builtin = "write-a-text")]
fn text_files() -> CreateContract {
	CreateContract::Source {
		outline: include_str!("../../../../contracts/built-in/write-a-text/outline.json").into(),
		source: include_str!("../../../../contracts/built-in/write-a-text/contract.rs").into(),
	}
}

#[cfg(guild_builtin = "write-a-text")]
#[tokio::test(flavor = "multi_thread")]
async fn authored_correction_refusal_third_rejection_and_replay_after_switching_off() -> Outcome {
	let (mut guild, o) = setup(1).await?;
	let mut builder = Builder::listen().await?;
	builder.enable(&mut guild).await?;
	let (p, id) = (&o.person, &o.workspace.id);
	let cid = p.create_contract(id, &text_files(), &random()).await?.id;
	let record = serde_json::from_str(include_str!("../../../../contracts/built-in/write-a-text/version.json"))?;
	let module = BASE64_STANDARD.encode(include_bytes!("../../../../contracts/built-in/write-a-text/contract.wasm"));
	builder.next().await?.accept().finish(Build::Built { record, module });
	let version = finished(p, id, &cid, 1).await?;
	assert_eq!(version.state, VersionState::Built);
	guild.replicas[1].kill().await;
	guild.replicas[0].kill().await;
	guild.settings.retain(|(name, _)| !name.starts_with("GUILD_BUILDER") && *name != "GUILD_CONTRACT_BUILDS");
	if let Ok(previous) = std::env::var("GUILD_TEST_BUILD_READER") {
		guild.program = Some(format!("{previous}/guild"));
	}
	guild.add().await?;
	run_text(&o, &cid, version).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn builder_settings_are_checked_before_listening_and_errors_do_not_echo_keys() -> Outcome {
	let guild = Guild::with(0, vec![("GUILD_CONTRACTS", "true".into())]).await?;
	for (setting, value) in [
		("GUILD_BUILDER_URL", "http://localhost:8443"),
		("GUILD_BUILDER_URL", "https://localhost/path"),
		("GUILD_BUILDER_CA", "missing"),
		("GUILD_BUILDER_CERT", "missing"),
		("GUILD_BUILDER_KEY", "private-key-marker"),
		("GUILD_BUILDER_KEY", &format!("{TLS}/ca.key")),
	] {
		let out = timeout(
			Duration::from_secs(5),
			guild
				.stored_command(&["mock"])
				.env("GUILD_MOCK_KEY", "test")
				.env("GUILD_CONTRACT_BUILDS", "true")
				.env("GUILD_BUILDER_URL", "https://localhost:8443")
				.env("GUILD_BUILDER_CA", format!("{TLS}/ca.crt"))
				.env("GUILD_BUILDER_CERT", format!("{TLS}/server.crt"))
				.env("GUILD_BUILDER_KEY", format!("{TLS}/server.key"))
				.env(setting, value)
				.kill_on_drop(true)
				.output(),
		)
		.await??;
		assert!(!out.status.success());
		let output = String::from_utf8(out.stderr)?;
		assert!(output.contains(setting) && !output.contains("private-key-marker"), "{setting}");
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn metrics_track_backlog_and_results_without_source() -> Outcome {
	let identity = nyxid::NyxId::start().await?;
	let mut guild = Guild::serve(&identity).await?;
	guild.settings.push(("GUILD_CONTRACTS", "true".into()));
	guild.add().await?;
	let mut builder = Builder::listen().await?;
	builder.enable(&mut guild).await?;
	let p = client(&guild.url, &identity.person("alice"));
	let id = space(&p, Owner::Person("alice".into())).await?;
	let source = "private-program-marker";
	let cid = p.create_contract(&id, &files(source), &random()).await?.id;
	let pending = builder.next().await?.accept();
	p.publish_contract_version(&id, &cid, &files(source), &random()).await?;
	let page = async || reqwest::get(&guild.replicas[1].metrics).await?.text().await;
	until("queue measurements", 10, async || {
		let text = page().await?;
		Ok((text.contains("guild_contract_builds_waiting 1")
			&& text.lines().any(|line| {
				line.strip_prefix("guild_contract_builds_oldest_seconds ")
					.is_some_and(|age| age.parse::<f64>().unwrap() > 0.)
			}))
		.then_some(()))
	})
	.await?;
	pending.build();
	builder.next().await?.accept().build();
	finished(&p, &id, &cid, 2).await?;
	until("outcome and duration", 10, async || {
		let text = page().await?;
		assert!(!text.contains(source));
		Ok((text.contains("guild_contract_builds_total{outcome=\"built\"} 2")
			&& text.contains("guild_contract_build_seconds_count 2")
			&& text.contains("guild_contract_builds_waiting 0"))
		.then_some(()))
	})
	.await?;
	guild.clean().await
}

#[cfg(guild_builtin = "write-a-text")]
#[tokio::test(flavor = "multi_thread")]
async fn slow_authored_work_in_many_workspaces_leaves_room_for_a_builtin() -> Outcome {
	let (guild, o) = setup(2).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let mut authored = vec![];
	for _ in 0..4 {
		let space = Office::open_as(callers.clone(), Delivery::Stream, 1, 1).await?;
		let (cid, approval) = build(&guild, &space, outline()).await?;
		o.person.approve_contract(&space.workspace.id, &cid, 1, &approval).await?;
		authored.push((space.workspace.id, cid));
	}
	let id = &o.workspace.id;
	let built_in = CreateContract::BuiltIn { built_in: "write-a-text".into() };
	let cid = o.person.create_contract(id, &built_in, &random()).await?.id;
	let version = o.person.get_contract_version(id, &cid, 1).await?;
	let slow = async {
		for _ in 0..3 {
			let runs = authored.iter().map(|(id, contract)| async {
				let input = start(-1);
				let key = random();
				let run = patiently(async || o.person.start_contract(id, contract, &input, &key).await).await?;
				assert_eq!(run.status, Status::Failed);
				Outcome::Ok(())
			});
			futures_util::future::try_join_all(runs).await?;
		}
		Outcome::Ok(())
	};
	tokio::try_join!(slow, run_text(&o, &cid, version))?;
	guild.clean().await
}
