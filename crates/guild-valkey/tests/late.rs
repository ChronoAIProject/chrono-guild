//! Counts and signals share one connection. If only one of them is late, the other goes on. Needs the Valkey of
//! `compose.yaml`.

use std::{
	sync::{
		Arc,
		atomic::{AtomicUsize, Ordering},
	},
	time::{Duration, Instant},
};

use guild_valkey::{Count, Limiter, Rate, Shards, Valkey};
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use support::{AUTHORITY, connect, connect_to, environment, port};
use tokio::{
	io::{AsyncReadExt, AsyncWriteExt, copy, split},
	net::{TcpListener, TcpStream},
};

mod support;

/// A replica stops asking for 2 seconds. Whatever gets no answer for this long has stopped as well.
const LESS_THAN_A_PAUSE: Duration = Duration::from_millis(1500);

/// A way to Valkey on which every command that contains this word arrives late. Returns the replica's side of it
/// and how many such commands came.
async fn late(word: &'static str, by: Duration, environment: &str) -> (Valkey, Arc<AtomicUsize>) {
	let mut roots = rustls::RootCertStore::empty();
	roots.add(CertificateDer::from_pem_file(AUTHORITY).unwrap()).unwrap();
	let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
	let config = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
	let config = config.with_root_certificates(roots).with_no_client_auth();
	let secure = tokio_rustls::TlsConnector::from(Arc::new(config));
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = format!("redis://{}", listener.local_addr().unwrap());
	let came = Arc::new(AtomicUsize::new(0));
	let counted = came.clone();
	tokio::spawn(async move {
		while let Ok((here, _)) = listener.accept().await {
			let (secure, came) = (secure.clone(), counted.clone());
			tokio::spawn(async move {
				let there = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
				let there = secure.connect(ServerName::try_from("localhost").unwrap(), there).await.unwrap();
				let ((mut from_here, mut to_here), (mut from_there, mut to_there)) = (split(here), split(there));
				let back = tokio::spawn(async move { copy(&mut from_there, &mut to_here).await });
				let mut bytes = vec![0; 1 << 16];
				while let Ok(count @ 1..) = from_here.read(&mut bytes).await {
					if bytes[..count].windows(word.len()).any(|part| part == word.as_bytes()) {
						came.fetch_add(1, Ordering::Relaxed);
						tokio::time::sleep(by).await;
					}
					to_there.write_all(&bytes[..count]).await.unwrap();
					to_there.flush().await.unwrap();
				}
				back.abort();
			});
		}
	});
	let valkey = connect_to(address, environment);
	valkey.connect(Duration::from_secs(10)).await.unwrap();
	(valkey, came)
}

fn one<'a>(of: &'a [&'a str], burst: u32) -> [Count<'a>; 1] {
	[Count { name: "requests", of, rate: Rate { per_second: 1, burst } }]
}

#[tokio::test]
async fn late_counts_stop_no_signal() {
	let environment = environment();
	let (valkey, came) = late(":requests:", Duration::from_millis(60), &environment).await;
	let counts = Limiter::new(Some(valkey.clone()), 2);
	let signals = Shards::new(Some(valkey), "a".into());
	assert!(signals.tell_streams("wsp_1").await);
	for _ in 0..10 {
		counts.take(&one(&["alice"], 100)).await.unwrap();
	}
	let stopped = Instant::now();
	assert!(came.load(Ordering::Relaxed) < 10, "it goes on asking for counts");
	while !signals.tell_streams("wsp_1").await {
		assert!(stopped.elapsed() < LESS_THAN_A_PAUSE, "late counts stopped the signals");
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
}

#[tokio::test]
async fn late_signals_stop_no_count() {
	let environment = environment();
	let (valkey, came) = late(":streams", Duration::from_millis(120), &environment).await;
	let counts = Limiter::new(Some(valkey.clone()), 2);
	let of_another = Limiter::new(Some(connect(&environment)), 2);
	let signals = Shards::new(Some(valkey), "a".into());
	for _ in 0..10 {
		assert!(!signals.tell_streams("wsp_1").await);
	}
	let stopped = Instant::now();
	assert!(came.load(Ordering::Relaxed) < 10, "it goes on sending signals");
	// What this replica counts, the other one knows.
	for n in 0.. {
		let who = format!("person {n}");
		counts.take(&one(&[&who], 1)).await.unwrap();
		if of_another.take(&one(&[&who], 1)).await.is_err() {
			return;
		}
		assert!(stopped.elapsed() < LESS_THAN_A_PAUSE, "late signals stopped the counts");
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
}
