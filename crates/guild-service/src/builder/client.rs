use std::{path::Path, sync::Arc};

use guild_contract::builder::{Accepted, Request, ResultLine};
use reqwest::{Response, StatusCode, Url, redirect};
use serde::de::DeserializeOwned;
use tokio_rustls::rustls::{
	ClientConfig, RootCertStore,
	crypto::aws_lc_rs,
	pki_types::{CertificateDer, PrivateKeyDer, UnixTime, pem::PemObject},
	server::WebPkiClientVerifier,
};

use super::image_id;

pub struct Client {
	url: Url,
	http: reqwest::Client,
}

impl Client {
	pub fn new(address: &str, ca: &Path, cert: &Path, key: &Path) -> Result<Self, &'static str> {
		let bad_url = "GUILD_BUILDER_URL must be an HTTPS origin without credentials, path, query or fragment.";
		let mut url = Url::parse(address).map_err(|_| bad_url)?;
		if url.scheme() != "https"
			|| !url.username().is_empty()
			|| url.password().is_some()
			|| url.path() != "/"
			|| url.query().is_some()
			|| url.fragment().is_some()
			|| url.port() == Some(0)
		{
			return Err(bad_url);
		}
		url.set_path("/v1/builds");
		let provider = Arc::new(aws_lc_rs::default_provider());
		let mut roots = RootCertStore::empty();
		let bad_ca = "GUILD_BUILDER_CA must name a file of PEM certificates.";
		for cert in CertificateDer::pem_file_iter(ca).map_err(|_| bad_ca)? {
			roots.add(cert.map_err(|_| bad_ca)?).map_err(|_| bad_ca)?;
		}
		let roots = Arc::new(roots);
		let verifier =
			WebPkiClientVerifier::builder_with_provider(roots.clone(), provider.clone()).build().map_err(|_| bad_ca)?;
		let bad_cert = "GUILD_BUILDER_CERT must contain a valid client certificate issued by GUILD_BUILDER_CA.";
		let chain = CertificateDer::pem_file_iter(cert)
			.map_err(|_| bad_cert)?
			.collect::<Result<Vec<_>, _>>()
			.map_err(|_| bad_cert)?;
		let (leaf, rest) = chain.split_first().ok_or(bad_cert)?;
		verifier.verify_client_cert(leaf, rest, UnixTime::now()).map_err(|_| bad_cert)?;
		let bad_key = "GUILD_BUILDER_KEY must name a PEM private key matching GUILD_BUILDER_CERT.";
		let key = PrivateKeyDer::from_pem_file(key).map_err(|_| bad_key)?;
		let tls = ClientConfig::builder_with_provider(provider)
			.with_safe_default_protocol_versions()
			.map_err(|_| "Cannot configure builder TLS.")?
			.with_root_certificates(roots)
			.with_client_auth_cert(chain, key)
			.map_err(|_| bad_key)?;
		let http = reqwest::Client::builder()
			.use_preconfigured_tls(tls)
			.no_proxy()
			.redirect(redirect::Policy::none())
			.http1_only()
			.build()
			.map_err(|_| "Cannot configure the builder client.")?;
		Ok(Self { url, http })
	}

	pub(super) async fn send(&self, request: &Request) -> Option<Reply> {
		let body = serde_json::to_vec(request).ok()?;
		let response =
			self.http.post(self.url.clone()).header("content-type", "application/json").body(body).send().await.ok()?;
		if response.status() != StatusCode::OK {
			return None;
		}
		let mut reply = Reply { response, bytes: vec![], image: String::new() };
		let accepted: Accepted = reply.line(1024).await?;
		if !accepted.accepted || accepted.attempt_id != request.attempt_id {
			return None;
		}
		reply.image = image_id(&accepted.image_id).ok()?;
		Some(reply)
	}
}

pub(super) struct Reply {
	response: Response,
	bytes: Vec<u8>,
	pub image: String,
}

impl Reply {
	async fn line<T: DeserializeOwned>(&mut self, limit: usize) -> Option<T> {
		let mut start = 0;
		loop {
			if let Some(n) = self.bytes[start..].iter().position(|&b| b == b'\n') {
				let end = start + n + 1;
				if end > limit {
					return None;
				}
				let line = serde_json::from_slice(&self.bytes[..end]).ok()?;
				self.bytes.drain(..end);
				return Some(line);
			}
			start = self.bytes.len();
			if start >= limit {
				return None;
			}
			let chunk = self.response.chunk().await.ok()??;
			self.bytes.extend_from_slice(&chunk);
		}
	}

	pub(super) async fn result(mut self, attempt: &str) -> Option<ResultLine> {
		const REPORT: usize = 256 << 10;
		const MODULE: usize = 1 << 20;
		let line: ResultLine = self.line(REPORT + MODULE.div_ceil(3) * 4).await?;
		(line.attempt_id == attempt && image_id(&line.image_id).ok()? == self.image).then_some(line)
	}
}
