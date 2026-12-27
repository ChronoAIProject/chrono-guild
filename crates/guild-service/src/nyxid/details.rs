//! Reads `authorization_details` in NyxID's answer about a token, because `nyxid-client` has no field for it yet. Once
//! its `confirm` returns them, [`super::NyxId::ask`] takes them from there and this file goes away.

use std::time::Duration;

use nyxid_client::{AccessToken, Client, Error, NoAnswer, Refusal, Secret};
use reqwest::{StatusCode, redirect::Policy};
use serde::Deserialize;
use serde_json::{Map, Value};

const LONGEST: usize = 64 * 1024;

pub struct Details {
	client: reqwest::Client,
	address: String,
}

#[derive(Deserialize)]
struct Said {
	active: bool,
	authorization_details: Option<Value>,
}

impl Details {
	/// `url` is where NyxID answers.
	pub fn new(url: &str, longest: Duration) -> reqwest::Result<Self> {
		let client = reqwest::Client::builder().user_agent(concat!("guild/", env!("CARGO_PKG_VERSION")));
		let client = client.redirect(Policy::none()).no_proxy().timeout(longest).build()?;
		Ok(Self { client, address: format!("{url}/oauth/introspect") })
	}

	/// Empty for an ordinary token.
	pub async fn of(&self, token: &AccessToken, guild: &Client) -> Result<Vec<Map<String, Value>>, Error> {
		let form = [
			("client_id", guild.id.as_str()),
			("client_secret", guild.secret.as_ref().map_or("", Secret::expose)),
			("token", token.token().expose()),
			("token_type_hint", "access_token"),
		];
		let lost = |error: reqwest::Error| if error.is_timeout() { NoAnswer::TooSlow } else { NoAnswer::Lost };
		let mut answer = self.client.post(&self.address).form(&form).send().await.map_err(lost)?;
		match answer.status() {
			StatusCode::OK => {}
			StatusCode::UNAUTHORIZED => return Err(Error::Misconfigured),
			status => return Err(NoAnswer::Status(status).into()),
		}
		let mut body = Vec::new();
		while let Some(part) = answer.chunk().await.map_err(lost)? {
			body.extend_from_slice(&part);
			if body.len() > LONGEST {
				return Err(NoAnswer::Status(StatusCode::OK).into());
			}
		}
		let said: Said = serde_json::from_slice(&body).map_err(|_| NoAnswer::Status(StatusCode::OK))?;
		match said.authorization_details {
			_ if !said.active => Err(Refusal::Inactive.into()),
			None => Ok(vec![]),
			Some(details) => serde_json::from_value(details).map_err(|_| Refusal::Malformed.into()),
		}
	}
}
