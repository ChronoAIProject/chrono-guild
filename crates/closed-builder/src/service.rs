use std::{
	convert::Infallible,
	env,
	sync::{
		Arc, Mutex,
		atomic::{AtomicBool, Ordering},
	},
	time::{Duration, Instant},
};

use axum::{
	Json, Router,
	body::{Body, Bytes},
	extract::{DefaultBodyLimit, FromRequest, State},
	http::{StatusCode, header},
	response::Response,
	routing::{get, post},
};
use futures_util::{StreamExt, stream};
use guild_contract::builder::{Accepted, Outcome, Request};
use hyper_util::{
	rt::{TokioIo, TokioTimer},
	service::TowerToHyperService,
};
use tokio::{
	net::TcpListener,
	signal::unix::{SignalKind, signal},
	sync::Semaphore,
	time::{sleep, timeout},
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

use crate::{
	Result,
	build::{self, IMAGE},
};

fn tls() -> Result<TlsAcceptor> {
	let provider = Arc::new(aws_lc_rs::default_provider());
	let mut roots = RootCertStore::empty();
	for ca in CertificateDer::pem_file_iter("/certs/ca.pem")? {
		roots.add(ca?)?;
	}
	let clients = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build()?;
	let certs = CertificateDer::pem_file_iter("/certs/server.pem")?.collect::<std::result::Result<Vec<_>, _>>()?;
	let pem = env::var("BUILDER_KEY").map_err(|_| "BUILDER_KEY must contain a PEM private key")?;
	let key = PrivateKeyDer::from_pem_slice(pem.as_bytes()).map_err(|_| "invalid BUILDER_KEY")?;
	let config = ServerConfig::builder_with_provider(provider)
		.with_safe_default_protocol_versions()?
		.with_client_cert_verifier(clients)
		.with_single_cert(certs, key)?;
	Ok(TlsAcceptor::from(Arc::new(config)))
}

#[derive(Default)]
struct Metrics {
	counts: std::collections::BTreeMap<&'static str, u64>,
	elapsed: Duration,
	peak: u64,
}

struct Service {
	ready: AtomicBool,
	slot: Arc<Semaphore>,
	metrics: Mutex<Metrics>,
}

async fn metrics(State(service): State<Arc<Service>>) -> String {
	let m = service.metrics.lock().unwrap();
	let mut text = format!(
		"guild_builder_seconds_total {}\nguild_builder_peak_memory_bytes {}\n",
		m.elapsed.as_secs_f64(),
		m.peak
	);
	for outcome in ["built", "refused", "too_long", "too_much_memory", "tool_fault"] {
		let count = m.counts.get(outcome).copied().unwrap_or_default();
		text.push_str(&format!("guild_builder_builds_total{{outcome=\"{outcome}\"}} {count}\n"));
	}
	text
}

async fn start(
	State(service): State<Arc<Service>>,
	request: axum::extract::Request,
) -> std::result::Result<Response, StatusCode> {
	let permit = service.slot.clone().try_acquire_owned().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
	let Json(input) = timeout(Duration::from_secs(5), Json::<Request>::from_request(request, &service))
		.await
		.map_err(|_| StatusCode::REQUEST_TIMEOUT)?
		.map_err(|e| e.status())?;
	if input.attempt_id.is_empty()
		|| input.attempt_id.len() > 128
		|| !input.attempt_id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
	{
		return Err(StatusCode::BAD_REQUEST);
	}
	let accepted = Accepted { accepted: true, attempt_id: input.attempt_id.clone(), image_id: IMAGE.into() };
	let first = serde_json::to_string(&accepted).unwrap() + "\n";
	let start = Instant::now();
	let stream = stream::once(async move { Ok::<_, Infallible>(Bytes::from(first)) }).chain(stream::once(async move {
		let _slot = permit;
		let (line, usage) = build::run(input, start).await;
		let outcome = build::outcome(&line.result);
		let elapsed = start.elapsed();
		let mut metrics = service.metrics.lock().unwrap();
		*metrics.counts.entry(outcome).or_default() += 1;
		metrics.elapsed += elapsed;
		metrics.peak = metrics.peak.max(usage.memory);
		eprintln!(
			"attempt_id={} outcome={outcome} ms={} memory_bytes={}",
			line.attempt_id,
			elapsed.as_millis(),
			usage.memory
		);
		Ok(Bytes::from(serde_json::to_string(&line).unwrap() + "\n"))
	}));
	Ok(Response::builder()
		.header(header::CONTENT_TYPE, "application/x-ndjson")
		.body(Body::from_stream(stream))
		.unwrap())
}

pub async fn serve() -> Result<()> {
	let mut terminate = signal(SignalKind::terminate())?;
	if IMAGE.len() != 40 || !IMAGE.bytes().all(|b| b.is_ascii_hexdigit()) {
		return Err("build the image with a full GUILD_COMMIT".into());
	}
	let score = std::fs::read_to_string("/proc/self/oom_score_adj")?;
	let score = score.trim();
	let warning = if score == "-1000" {
		""
	} else {
		" A build that exhausts container memory can also stop the service. The service then restarts."
	};
	eprintln!("builder oom_score_adj={score}{warning}");
	if !std::process::Command::new("/builder").arg("check-filter").env_clear().status()?.success() {
		return Err("memory kill preference, seccomp or process limits unavailable".into());
	}
	let tls = tls()?;
	let state = Arc::new(Service {
		ready: AtomicBool::new(false),
		slot: Arc::new(Semaphore::new(1)),
		metrics: Mutex::default(),
	});
	let admin = Router::new()
		.route("/alive", get(|| async { StatusCode::OK }))
		.route(
			"/ready",
			get(|State(s): State<Arc<Service>>| async move {
				if s.ready.load(Ordering::Acquire) { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE }
			}),
		)
		.route("/metrics", get(metrics))
		.with_state(state.clone());
	let port = TcpListener::bind("0.0.0.0:9090").await?;
	let admin = axum::serve(port, admin);
	tokio::select! {
		biased;
		_ = terminate.recv() => Ok(()),
		result = admin.into_future() => Ok(result?),
		result = builds(tls, state) => result,
	}
}

async fn builds(tls: TlsAcceptor, state: Arc<Service>) -> Result<()> {
	let (line, _) = build::run(build::example("/examples/small")?, Instant::now()).await;
	if !matches!(line.result, Outcome::Built { .. }) {
		return Err("startup build failed, check seccomp, resource limits and the pinned tools".into());
	}
	let app = Router::new()
		.route("/v1/builds", post(start))
		.layer(DefaultBodyLimit::max(600 << 10))
		.with_state(state.clone());
	let listener = TcpListener::bind("0.0.0.0:8443").await?;
	state.ready.store(true, Ordering::Release);
	loop {
		let (socket, _) = match listener.accept().await {
			Ok(connection) => connection,
			Err(error) => {
				eprintln!("cannot accept builder connection: {error}");
				sleep(Duration::from_millis(100)).await;
				continue;
			}
		};
		let accept = tls.accept(socket);
		let app = app.clone();
		tokio::spawn(async move {
			if let Ok(Ok(socket)) = timeout(Duration::from_secs(5), accept).await {
				let _ = hyper::server::conn::http1::Builder::new()
					.timer(TokioTimer::new())
					.header_read_timeout(Duration::from_secs(5))
					.keep_alive(false)
					.serve_connection(TokioIo::new(socket), TowerToHyperService::new(app))
					.await;
			}
		});
	}
}
