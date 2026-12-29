//! Calls to Guild with a token that is still good.

use std::{
	process::Stdio,
	time::{Duration, SystemTime, UNIX_EPOCH},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use guild_client::{
	Client, Credential, Error,
	contract::{common::Page, error::ErrorCode},
};
use tokio::{process::Command, sync::Mutex};

use crate::{
	secrets,
	settings::{Failure, Settings},
	sign_in::SignIn,
};

/// For a token that does not say when it ends.
const UNKNOWN_END: u64 = 300;
/// A token is replaced this long before its end.
const EARLY: u64 = 60;

pub struct Guild {
	client: Client,
	source: Source,
	/// The token, and the second since 1970 in which another one is needed.
	token: Mutex<Option<(String, u64)>>,
}

enum Source {
	Command(Vec<String>),
	SignIn(SignIn),
}

/// Nobody knows whether the call had an effect. The same call with the same key finds out.
#[derive(Debug)]
pub struct NoAnswer(Failure);

impl std::fmt::Display for NoAnswer {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "there is no answer from Guild yet: {}", self.0)
	}
}

impl std::error::Error for NoAnswer {}

pub async fn within<T>(limit: Duration, call: impl Future<Output = Result<T, Failure>>) -> Result<T, Failure> {
	tokio::time::timeout(limit, call).await.map_err(|error| NoAnswer(error.into()))?
}

impl Guild {
	pub fn new(settings: &Settings) -> Result<Self, Failure> {
		let http = reqwest::Client::builder().timeout(Duration::from_secs(20)).build()?;
		let source = match &settings.nyxid {
			Some(_) => Source::SignIn(SignIn::new(settings)?),
			None => Source::Command(settings.token_command.clone()),
		};
		Ok(Self { client: Client::new(http, &settings.url, None), source, token: Mutex::default() })
	}

	pub async fn client(&self) -> Result<Client, Failure> {
		let mut token = self.token.lock().await;
		if let Source::SignIn(sign_in) = &self.source
			&& !sign_in.is_there()
		{
			// Somebody signed out, and the token would count for some minutes more.
			token.take();
		}
		if token.as_ref().is_none_or(|(_, until)| *until <= now()) {
			let fresh = match &self.source {
				Source::Command(command) => ask(command).await?,
				Source::SignIn(sign_in) => sign_in.token().await?,
			};
			secrets::remember(&fresh);
			let until = end(&fresh).map_or(now() + UNKNOWN_END, |end| end.saturating_sub(EARLY).max(now() + 5));
			*token = Some((fresh, until));
		}
		let (token, _) = token.as_ref().expect("it was just set");
		Ok(self.client.with(Credential::Bearer(token.clone())))
	}

	/// Call it before the process ends.
	pub async fn rest(&self) {
		if let Source::SignIn(sign_in) = &self.source {
			sign_in.rest().await;
		}
	}

	/// The wait before another try. None if a repeat cannot help.
	pub async fn again(&self, error: &Error) -> Option<Duration> {
		if error.signed_out() {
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

impl Guild {
	/// Reads a list to its end. The call gets the cursor of each page.
	pub async fn every<T, F>(
		&self,
		patience: Duration,
		call: impl Fn(Client, Option<String>) -> F,
	) -> Result<Vec<T>, Failure>
	where
		F: Future<Output = Result<Page<T>, Error>>,
	{
		let (mut all, mut cursor) = (vec![], None);
		loop {
			let page = self.settle(patience, |client| call(client, cursor.clone())).await?;
			all.extend(page.items);
			cursor = page.next_cursor;
			if cursor.is_none() {
				return Ok(all);
			}
		}
	}
}

async fn ask(command: &[String]) -> Result<String, Failure> {
	let mut process = Command::new(&command[0]);
	process.args(&command[1..]).stdin(Stdio::null()).stderr(Stdio::inherit()).kill_on_drop(true);
	let output = tokio::time::timeout(Duration::from_secs(30), process.output());
	let output = output.await.map_err(|_| "token_command took longer than 30 seconds")??;
	let token = String::from_utf8(output.stdout).map_err(|_| "token_command did not print text")?;
	match token.trim() {
		token if output.status.success() && !token.is_empty() => Ok(token.into()),
		_ => Err(format!("token_command printed no token and ended with {}", output.status).into()),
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

/// An older Guild says this to a field that it does not know.
pub fn is_refused(error: &Failure) -> bool {
	error.downcast_ref().and_then(Error::code) == Some(ErrorCode::InvalidRequest)
}

pub fn random() -> String {
	let mut bytes = [0; 16];
	getrandom::fill(&mut bytes).expect("the system has random numbers");
	URL_SAFE_NO_PAD.encode(bytes)
}
