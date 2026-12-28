use guild_valkey::{Settings, Valkey};

pub mod late;

pub const AUTHORITY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/dev-tls/ca.crt");

pub fn port() -> u16 {
	std::env::var("GUILD_TEST_VALKEY_PORT").map_or(28201, |port| port.parse().unwrap())
}

/// Apart from every other test.
pub fn environment() -> String {
	format!("test-{}-{:?}", std::process::id(), std::time::SystemTime::now())
}

pub fn connect(environment: &str) -> Valkey {
	connect_to(format!("rediss://localhost:{}", port()), environment)
}

pub fn connect_to(address: String, environment: &str) -> Valkey {
	Valkey::new(Settings {
		address,
		user: Some("guild".into()),
		password: Some("development".into()),
		authority: Some(std::fs::read_to_string(AUTHORITY).unwrap()),
		environment: environment.into(),
	})
	.unwrap()
}
