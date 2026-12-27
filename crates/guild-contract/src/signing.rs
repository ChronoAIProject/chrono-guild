//! Standard Webhooks 1.0 symmetric signatures, used for push delivery and for inbound webhooks.

use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use zeroize::Zeroizing;

pub const ID_HEADER: &str = "webhook-id";
pub const TIMESTAMP_HEADER: &str = "webhook-timestamp";
pub const SIGNATURE_HEADER: &str = "webhook-signature";
pub const TOLERANCE_SECONDS: i64 = 300;

/// GitHub's own signature, over the body alone.
pub const GITHUB_HEADER: &str = "x-hub-signature-256";

const SECRET_PREFIX: &str = "whsec_";
const VERSION: &str = "v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SigningError {
	#[error("the secret is not `whsec_` followed by base64 of 24 to 64 bytes")]
	MalformedSecret,
	#[error("the timestamp is not a whole number of seconds")]
	MalformedTimestamp,
	#[error("the timestamp is more than five minutes from now")]
	OutsideTolerance,
	#[error("no signature matches")]
	NoMatch,
}

/// The key is overwritten when this is dropped. The text that it was parsed from belongs to the caller, and
/// the HMAC crate can leave a copy on the stack while it signs.
pub struct Secret(Zeroizing<Vec<u8>>);

impl std::fmt::Debug for Secret {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("Secret(..)")
	}
}

impl Secret {
	pub fn parse(text: &str) -> Result<Self, SigningError> {
		let encoded = text.strip_prefix(SECRET_PREFIX).ok_or(SigningError::MalformedSecret)?;
		// The buffer never grows, so no copy of the key is left behind.
		let mut bytes = Zeroizing::new(vec![0; base64::decoded_len_estimate(encoded.len())]);
		let length = STANDARD.decode_slice(encoded, &mut bytes).map_err(|_| SigningError::MalformedSecret)?;
		if !(24..=64).contains(&length) {
			return Err(SigningError::MalformedSecret);
		}
		bytes.truncate(length);
		Ok(Self(bytes))
	}

	fn mac(&self, id: &str, timestamp: i64, body: &[u8]) -> Hmac<Sha256> {
		let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC accepts a key of any length");
		mac.update(format!("{id}.{timestamp}.").as_bytes());
		mac.update(body);
		mac
	}

	pub fn sign(&self, id: &str, timestamp: i64, body: &[u8]) -> String {
		format!("{VERSION},{}", STANDARD.encode(self.mac(id, timestamp, body).finalize().into_bytes()))
	}
}

/// Any signature may match any secret, because during rotation a push carries two signatures and a hook
/// is checked against two secrets.
pub fn verify(
	secrets: &[Secret],
	id: &str,
	timestamp: &str,
	signatures: &str,
	body: &[u8],
	now: i64,
) -> Result<(), SigningError> {
	let sent: i64 = timestamp.parse().map_err(|_| SigningError::MalformedTimestamp)?;
	if sent.to_string() != timestamp {
		return Err(SigningError::MalformedTimestamp);
	}
	if now.abs_diff(sent) > TOLERANCE_SECONDS as u64 {
		return Err(SigningError::OutsideTolerance);
	}
	let matches = signatures
		.split(' ')
		.filter_map(|entry| entry.strip_prefix(VERSION)?.strip_prefix(','))
		.filter_map(|encoded| STANDARD.decode(encoded).ok())
		.any(|tag| secrets.iter().any(|secret| secret.mac(id, sent, body).verify_slice(&tag).is_ok()));
	if matches { Ok(()) } else { Err(SigningError::NoMatch) }
}

/// As GitHub signs a message. The key is the whole text of the secret, also the `whsec_`.
pub fn sign_for_github(secret: &str, body: &[u8]) -> String {
	let tag = github_mac(secret, body).finalize().into_bytes();
	tag.iter().fold("sha256=".to_owned(), |text, byte| text + &format!("{byte:02x}"))
}

/// Whether one of the secrets made this signature. It takes the same time for every wrong one.
pub fn is_from_github(secrets: &[Zeroizing<String>], signature: &str, body: &[u8]) -> bool {
	let Some(tag) = signature.strip_prefix("sha256=").and_then(bytes_of) else { return false };
	secrets.iter().any(|secret| github_mac(secret, body).verify_slice(&tag).is_ok())
}

fn github_mac(secret: &str, body: &[u8]) -> Hmac<Sha256> {
	let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts a key of any length");
	mac.update(body);
	mac
}

fn bytes_of(hex: &str) -> Option<Vec<u8>> {
	let digit = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
	let pairs = hex.as_bytes().chunks(2);
	pairs.map(|pair| if let [high, low] = pair { Some(digit(*high)? << 4 | digit(*low)?) } else { None }).collect()
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn debug_output_hides_the_key() {
		let secret = Secret::parse("whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw").unwrap();
		assert_eq!(format!("{secret:?}"), "Secret(..)");
	}

	#[test]
	fn the_key_and_the_hash_state_are_cleared_on_drop() {
		fn cleared(_: &impl zeroize::ZeroizeOnDrop) {}
		let secret = Secret::parse("whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw").unwrap();
		cleared(&secret.0);
		cleared(&Sha256::default());
	}

	/// The vector from the Standard Webhooks reference libraries, so agreement here is agreement with other implementations.
	#[test]
	fn matches_the_published_standard_webhooks_example() {
		let secret = Secret::parse("whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw").unwrap();
		let body = br#"{"test": 2432232314}"#;
		let signature = secret.sign("msg_p5jXN8AQM9LWM0D4loKWxJek", 1614265330, body);
		assert_eq!(signature, "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=");
	}
	/// The example in GitHub's guide to checking webhooks.
	#[test]
	fn matches_the_example_of_github() {
		let secret = |text: &str| Zeroizing::new(text.to_owned());
		let (good, body) = ("It's a Secret to Everybody", b"Hello, World!");
		let signature = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
		assert_eq!(sign_for_github(good, body), signature);
		assert!(is_from_github(&[secret("another"), secret(good)], signature, body));
		assert!(!is_from_github(&[secret("another")], signature, body) && !is_from_github(&[], signature, body));
		assert!(!is_from_github(&[secret(good)], signature, b"Hello, World?"));
		let bare = signature.strip_prefix("sha256=").unwrap();
		let long = format!("{signature}00");
		for bad in [bare, "sha256=", "", &signature[..signature.len() - 1], &signature[..signature.len() - 2], &long] {
			assert!(!is_from_github(&[secret(good)], bad, body), "{bad}");
		}
	}
}
