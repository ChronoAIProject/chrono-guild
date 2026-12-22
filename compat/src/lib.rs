#![cfg(test)]

use guild_client::{
	contract::{ask::AskBody, event::Event, request::Received, signing::Secret, work::RunState},
	receive, Client, Credential, PushError,
};
use serde_json::{json, Value};

#[test]
fn the_products_own_http_client_fits() {
	let http = reqwest::Client::builder().build().unwrap();
	Client::new(http, "https://guild.example.com", Some(Credential::Bearer("token".into())));
}

/// The two versions of these crates live side by side.
#[test]
fn older_crypto_crates_still_build() {
	use hmac::{Hmac, Mac};
	Hmac::<sha2::Sha256>::new_from_slice(b"key").unwrap().update(b"text");
}

/// A dependency that turned on `preserve_order` would change what a product hashes or signs.
#[test]
fn json_objects_stay_sorted() {
	let object: Value = serde_json::from_str(r#"{"b":1,"a":2}"#).unwrap();
	assert_eq!(object.to_string(), r#"{"a":2,"b":1}"#);
}

#[test]
fn every_signing_vector_gives_the_listed_result() {
	let vectors: Value = serde_json::from_str(include_str!("../../spec/signing/vectors.json")).unwrap();
	for case in vectors["cases"].as_array().unwrap() {
		let text = |name: &str| case[name].as_str().unwrap();
		let secrets: Vec<_> = case["secrets"].as_array().unwrap().iter().map(|s| Secret::parse(s.as_str().unwrap()).unwrap()).collect();
		let mut headers = reqwest::header::HeaderMap::new();
		for (header, field) in [
			("webhook-id", "webhook_id"),
			("webhook-timestamp", "webhook_timestamp"),
			("webhook-signature", "webhook_signature"),
		] {
			headers.insert(header, text(field).parse().unwrap());
		}
		let outcome = receive(&secrets, &headers, text("body").as_bytes(), case["now"].as_i64().unwrap());
		let valid = !matches!(outcome, Err(PushError::Signature(_)));
		assert_eq!(valid, text("result") == "valid", "{}", text("name"));
	}
}

/// Guild may add values and event types without a new version of the contract.
#[test]
fn a_newer_guild_does_not_break_an_older_client() {
	assert_eq!(serde_json::from_value::<RunState>(json!("teleported")).unwrap(), RunState::Unknown);
	let ask = json!({ "kind": "vote", "between": ["a", "b"] });
	assert!(matches!(serde_json::from_value::<AskBody>(ask).unwrap(), AskBody::Unknown));
	let batch = json!([{ "type": "work_item.applauded", "data": {} }]);
	let batch: Vec<Received<Event>> = serde_json::from_value(batch).unwrap();
	assert!(matches!(batch[..], [Received::Unknown(_)]));
}
