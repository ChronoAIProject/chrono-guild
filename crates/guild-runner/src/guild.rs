//! Calls to Guild with a token that is still good.

use std::{
	process::Stdio,
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use guild_client::{Client, Credential, Error, contract::error::ErrorCode};
use tokio::{process::Command, sync::Mutex};

use crate::{secrets, settings::Failure};

/// For a token that does not say when it ends.
const UNKNOWN_END: u64 = 300;
/// A token is replaced this long before its end.
const EARLY: u64 = 60;

pub struct Guild {
	client: Client,
	command: Vec<String>,
	/// The token, and the second since 1970 in which another one is needed.
	token: Mutex<Option<(String, u64)>>,
}

/// Nobody knows whether the call had an effect. The same call with the same key finds out.
#[derive(Debug)]
pub struct NoAnswer(Failure);

impl std::fmt::Display for NoAnswer {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "Guild did not answer in time: {}", self.0)
	}
}

impl std::error::Error for NoAnswer {}

impl Guild {
	pub fn new(url: &str, command: Vec<String>) -> Result<Self, Failure> {
		let http = reqwest::Client::builder().timeout(Duration::from_secs(20)).build()?;
		Ok(Self { client: Client::new(http, url, None), command, token: Mutex::default() })
	}

	pub async fn client(&self) -> Result<Client, Failure> {
		let mut token = self.token.lock().await;
		if token.as_ref().is_none_or(|(_, until)| *until <= now()) {
			let fresh = self.ask().await?;
			secrets::remember(&fresh);
			let until = end(&fresh).map_or(now() + UNKNOWN_END, |end| end.saturating_sub(EARLY).max(now() + 5));
			*token = Some((fresh, until));
		}
		let (token, _) = token.as_ref().expect("it was just set");
		Ok(self.client.with(Credential::Bearer(token.clone())))
	}

	async fn ask(&self) -> Result<String, Failure> {
		let mut command = Command::new(&self.command[0]);
		command.args(&self.command[1..]).stdin(Stdio::null()).stderr(Stdio::inherit()).kill_on_drop(true);
		let output = tokio::time::timeout(Duration::from_secs(30), command.output());
		let output = output.await.map_err(|_| "token_command took longer than 30 seconds")??;
		let token = String::from_utf8(output.stdout).map_err(|_| "token_command did not print text")?;
		match token.trim() {
			token if output.status.success() && !token.is_empty() => Ok(token.into()),
			_ => Err(format!("token_command printed no token and ended with {}", output.status).into()),
		}
	}

	/// The wait before another try. None if a repeat cannot help.
	pub async fn again(&self, error: &Error) -> Option<Duration> {
		if error.code() == Some(ErrorCode::Unauthenticated) {
			// It may have been withdrawn before its end. The next call asks for another one.
			self.token.lock().await.take();
			return Some(Duration::from_secs(5));
		}
		error.repeat().map(|wait| wait.max(Duration::from_secs(1)))
	}

	/// Repeats a call until Guild has answered it. The call must send the same key each time.
	pub async fn settle<T, F>(&self, patience: Duration, mut call: impl FnMut(Client) -> F) -> Result<T, Failure>
	where
		F: Future<Output = Result<T, Error>>,
	{
		let begun = tokio::time::Instant::now();
		let mut wait = Duration::from_secs(1);
		loop {
			let error: Failure = match self.client().await {
				Ok(client) => match call(client).await {
					Ok(answer) => return Ok(answer),
					Err(error) => match self.again(&error).await {
						Some(least) => {
							wait = wait.max(least);
							error.into()
						}
						None => return Err(error.into()),
					},
				},
				Err(error) => error,
			};
			if begun.elapsed() + wait > patience {
				return Err(NoAnswer(error).into());
			}
			tokio::time::sleep(wait).await;
			wait = (wait * 2).min(Duration::from_secs(20));
		}
	}
}

fn now() -> u64 {
	SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// `exp` of a JWT. Nobody checks the signature here, because only Guild must believe the token.
fn end(token: &str) -> Option<u64> {
	let claims = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
	serde_json::from_slice::<serde_json::Value>(&claims).ok()?["exp"].as_u64()
}

pub fn random() -> String {
	let mut bytes = [0; 16];
	getrandom::fill(&mut bytes).expect("the system has random numbers");
	URL_SAFE_NO_PAD.encode(bytes)
}
