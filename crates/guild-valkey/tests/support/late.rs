//! A way to Valkey on which some commands are late.

use std::{
	sync::{
		Arc,
		atomic::{AtomicU64, AtomicUsize, Ordering},
	},
	time::Duration,
};

use guild_valkey::Valkey;
use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use tokio::{
	io::{AsyncReadExt, AsyncWriteExt, copy, split},
	net::{TcpListener, TcpStream},
};

use super::{AUTHORITY, connect_to, port};

pub struct Late {
	/// The replica's side of it.
	pub valkey: Valkey,
	/// How many commands with the word came.
	came: Arc<AtomicUsize>,
	late_ms: Arc<AtomicU64>,
}

impl Late {
	pub fn came(&self) -> usize {
		self.came.load(Ordering::Relaxed)
	}

	/// They arrive this much later from now on.
	pub fn slow(&self, by: Duration) {
		self.late_ms.store(by.as_millis() as u64, Ordering::Relaxed);
	}
}

/// Every command that contains this word arrives late.
pub async fn late(word: &'static str, by: Duration, environment: &str) -> Late {
	let mut roots = rustls::RootCertStore::empty();
	roots.add(CertificateDer::from_pem_file(AUTHORITY).unwrap()).unwrap();
	let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
	let config = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap();
	let config = config.with_root_certificates(roots).with_no_client_auth();
	let secure = tokio_rustls::TlsConnector::from(Arc::new(config));
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let address = format!("redis://{}", listener.local_addr().unwrap());
	let (came, late_ms) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicU64::new(by.as_millis() as u64)));
	let (counted, by) = (came.clone(), late_ms.clone());
	tokio::spawn(async move {
		while let Ok((here, _)) = listener.accept().await {
			let (secure, came, by) = (secure.clone(), counted.clone(), by.clone());
			tokio::spawn(async move {
				let there = TcpStream::connect(("127.0.0.1", port())).await.unwrap();
				let there = secure.connect(ServerName::try_from("localhost").unwrap(), there).await.unwrap();
				let ((mut from_here, mut to_here), (mut from_there, mut to_there)) = (split(here), split(there));
				let back = tokio::spawn(async move { copy(&mut from_there, &mut to_here).await });
				let mut bytes = vec![0; 1 << 16];
				while let Ok(count @ 1..) = from_here.read(&mut bytes).await {
					let with_it = bytes[..count].windows(word.len()).filter(|part| *part == word.as_bytes()).count();
					if with_it > 0 {
						came.fetch_add(with_it, Ordering::Relaxed);
						tokio::time::sleep(Duration::from_millis(by.load(Ordering::Relaxed))).await;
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
	Late { valkey, came, late_ms }
}
