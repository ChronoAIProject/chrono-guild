use std::{
	collections::{BTreeSet, HashMap},
	sync::{Arc, atomic::AtomicBool},
	time::Instant,
};

use guild_contract::{
	common::Extensions, error::ErrorCode, openapi, operation::OPERATIONS, runtime::Delivery, signing::Secret,
};
use guild_valkey::{Limiter, Shards, Valkey};
use jsonschema::Validator;
use serde_json::{Value, json};
use tokio::sync::watch;
use url::{Host, Url};
use zeroize::Zeroizing;

use crate::{
	auth::Identity,
	board::Board,
	due::Due,
	fault::{Fault, MOST_SAID, refuse},
	feeds::Feeds,
	gate::Gate,
	key_uses::KeyUses,
	keys::{Keys, Sealed},
	limits::{self, Limits},
	store::Store,
	streams::Places,
	turns::Turns,
	unread::Unread,
	vault::{random, signing_secret},
	wakes::Wakes,
};

pub struct App {
	pub store: Store,
	pub identity: Identity,
	/// None if this deployment serves no web board.
	pub board: Option<Board>,
	pub keys: Keys,
	/// Service accounts that may ask where a person can work.
	pub directory_accounts: BTreeSet<String>,
	/// Subjects of services that a connection can name to report what runs cost.
	pub spend_reporters: BTreeSet<String>,
	pub runtime_apps: BTreeSet<String>,
	pub work_stats: bool,
	pub contracts: bool,
	pub builder: Option<crate::builder::Client>,
	pub reviewed_contracts: bool,
	/// Shared with NyxID. Without it, no NyxID event is accepted.
	pub identity_secret: Option<String>,
	/// Where the address of a caller stands in `X-Forwarded-For`, counted from the end. 0 is the connection's own.
	pub address_position: Option<usize>,
	pub push: PushPolicy,
	/// Every new runtime gets this secret, so that a receiver can be set up before the mock starts.
	pub fixed_signing_secret: Option<String>,
	pub checks: Checks,
	pub valkey: Option<Valkey>,
	pub limits: Limits,
	pub limiter: Limiter,
	pub shards: Shards,
	pub wakes: Wakes,
	/// When to look for timed work.
	pub due: Due,
	pub feeds: Feeds,
	pub places: Places,
	pub unread: Unread,
	pub key_uses: KeyUses,
	/// The deadline for HTTP answers, set at the signal to stop.
	pub answers_by: watch::Sender<Option<Instant>>,
	/// After the stop delay, streams end and background work goes to other replicas.
	pub draining: watch::Sender<bool>,
	/// What `/readyz` said last about NyxID: another replica reaches it and this one does not.
	pub left_to_others: AtomicBool,
	pub turns: Turns,
	pub gate: Gate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PushPolicy {
	/// HTTPS to public addresses.
	Public,
	/// Also plain HTTP to this machine. For the local mock and for tests.
	Local,
}

impl PushPolicy {
	pub fn check(self, delivery: &Delivery) -> Result<(), Fault> {
		let Delivery::Push { url, .. } = delivery else { return Ok(()) };
		let refuse = |why: &str| Err(Fault::field("/delivery/url", why));
		let Ok(url) = Url::parse(url) else { return refuse("is not a URL") };
		if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
			return refuse("must not contain credentials or a fragment");
		}
		let local = match url.host() {
			Some(Host::Domain(name)) => name == "localhost",
			Some(Host::Ipv4(ip)) => ip.is_loopback(),
			Some(Host::Ipv6(ip)) => ip.is_loopback(),
			None => false,
		};
		if self == Self::Local && local && matches!(url.scheme(), "http" | "https") {
			return Ok(());
		}
		if url.scheme() != "https" || !matches!(url.port_or_known_default(), Some(443 | 8443)) {
			return refuse("must be HTTPS on port 443 or 8443");
		}
		match url.host() {
			Some(Host::Domain(_)) => Ok(()),
			_ => refuse("must name a host, not an address"),
		}
	}
}

impl App {
	pub fn new(store: Store, identity: Identity, keys: Keys, push: PushPolicy) -> Self {
		Self {
			gate: Gate::new(store.connections()),
			store,
			identity,
			board: None,
			keys,
			directory_accounts: BTreeSet::new(),
			spend_reporters: BTreeSet::new(),
			runtime_apps: BTreeSet::new(),
			work_stats: false,
			contracts: false,
			builder: None,
			reviewed_contracts: false,
			identity_secret: None,
			address_position: None,
			push,
			fixed_signing_secret: None,
			checks: Checks::from_contract(),
			valkey: None,
			limits: limits::DEFAULTS,
			limiter: Limiter::new(None, 1),
			shards: Shards::new(None, String::new()),
			wakes: Wakes::default(),
			due: Due::default(),
			feeds: Feeds::default(),
			places: Places::default(),
			unread: Unread::new(limits::DEFAULTS.unread_mib),
			key_uses: KeyUses::default(),
			answers_by: watch::Sender::new(None),
			draining: watch::Sender::new(false),
			left_to_others: AtomicBool::new(false),
			turns: Turns::default(),
		}
	}

	pub fn limit(&mut self, limits: Limits) {
		self.unread = Unread::new(limits.unread_mib);
		self.limits = limits;
	}

	/// `replicas` is the most that this deployment ever runs.
	pub fn share(&mut self, valkey: Option<Valkey>, replicas: u32) {
		let replica = replica_id();
		self.limiter = Limiter::new(valkey.clone(), replicas);
		self.shards = Shards::new(valkey.clone(), replica);
		self.valkey = valkey;
	}

	pub fn new_signing_secret(&self) -> String {
		self.fixed_signing_secret.clone().unwrap_or_else(signing_secret)
	}

	pub async fn secret<D: Sealed>(&self, record: &str, sealed: &str) -> Result<Secret, Fault> {
		Secret::parse(&self.secret_text::<D>(record, sealed).await?).map_err(Fault::internal)
	}

	/// As the other side got it.
	pub async fn secret_text<D: Sealed>(&self, record: &str, sealed: &str) -> Result<Zeroizing<String>, Fault> {
		Ok(Zeroizing::new(self.keys.open::<D>(&self.store, record, sealed).await?))
	}
}

fn replica_id() -> String {
	random::<8>().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The published schemas, ready to check requests. A bound that the document states is a bound that
/// the service enforces.
pub struct Checks {
	document: Value,
	fields: HashMap<&'static str, Value>,
	bodies: HashMap<&'static str, Validator>,
	queries: HashMap<&'static str, Validator>,
	outline: Validator,
}

impl Checks {
	fn from_contract() -> Self {
		let document = openapi::document();
		let compile = |schema: Value| {
			let mut root = schema;
			root["components"] = document["components"].clone();
			jsonschema::options().build(&root).unwrap_or_else(|error| panic!("the contract has a bad schema: {error}"))
		};
		let mut checks = Self {
			document: document.clone(),
			fields: HashMap::new(),
			bodies: HashMap::new(),
			queries: HashMap::new(),
			outline: compile(document["components"]["schemas"]["Outline"].clone()),
		};
		for operation in OPERATIONS {
			let method = format!("{:?}", operation.method).to_lowercase();
			let published = &document["paths"][operation.path][&method];
			if operation.body.is_some() {
				let schema = published["requestBody"]["content"]["application/json"]["schema"].clone();
				checks.fields.insert(operation.id, schema.clone());
				checks.bodies.insert(operation.id, compile(schema));
			}
			if operation.query.is_some() {
				let parameters = published["parameters"].as_array().into_iter().flatten();
				let properties: serde_json::Map<_, _> = parameters
					.filter(|p| p["in"] == "query")
					.filter_map(|p| Some((p["name"].as_str()?.to_owned(), p["schema"].clone())))
					.collect();
				checks.queries.insert(operation.id, compile(json!({ "type": "object", "properties": properties })));
			}
		}
		checks
	}

	pub fn body(&self, operation: &str, body: &Value) -> Result<(), Fault> {
		if let Some(field) = self.fields.get(operation).and_then(|schema| self.unknown(&[schema], body, "")) {
			return Err(Fault::field(field, "is not a field of this request"));
		}
		small_extensions(body)?;
		check(self.bodies.get(operation), body)
	}

	pub fn valid_outline(&self, value: &Value) -> bool {
		let schema = &self.document["components"]["schemas"]["Outline"];
		self.outline.is_valid(value) && self.unknown(&[schema], value, "").is_none()
	}

	fn target(&self, schema: &Value) -> Option<&Value> {
		schema["$ref"].as_str().and_then(|path| self.document.pointer(path.trim_start_matches('#')))
	}

	/// Whether the value's tag, if the variant has one, names this variant.
	fn may_be(&self, variant: &Value, value: &Value) -> bool {
		let variant = self.target(variant).unwrap_or(variant);
		let mut fields = variant["properties"].as_object().into_iter().flatten();
		fields.all(|(name, field)| field.get("const").is_none_or(|tag| value[name] == *tag))
	}

	/// Finds a field that the schema does not name. The schemas themselves allow more fields, because
	/// clients must accept them in responses.
	fn unknown(&self, schemas: &[&Value], value: &Value, at: &str) -> Option<String> {
		let mut parts = Vec::new();
		let mut open: Vec<&Value> = schemas.to_vec();
		while let Some(schema) = open.pop() {
			open.extend(self.target(schema));
			open.extend(["allOf", "anyOf"].iter().filter_map(|key| schema[*key].as_array()).flatten());
			let variants = schema["oneOf"].as_array().into_iter().flatten();
			open.extend(variants.filter(|variant| self.may_be(variant, value)));
			parts.push(schema);
		}
		match value {
			Value::Object(fields) => {
				let named: Vec<&Value> = parts.iter().map(|p| &p["properties"]).filter(|p| p.is_object()).collect();
				let additional: Vec<_> =
					parts.iter().map(|p| &p["additionalProperties"]).filter(|p| p.is_object()).collect();
				if (named.is_empty() && additional.is_empty())
					|| parts.iter().any(|p| p["additionalProperties"] == true)
				{
					return None;
				}
				fields.iter().find_map(|(name, value)| {
					let at = format!("{at}/{}", name.replace('~', "~0").replace('/', "~1"));
					let inner: Vec<&Value> = named.iter().filter_map(|p| p.get(name)).collect();
					let schemas = if inner.is_empty() { &additional } else { &inner };
					if schemas.is_empty() { Some(at) } else { self.unknown(schemas, value, &at) }
				})
			}
			Value::Array(items) => {
				let inner: Vec<&Value> = parts.iter().filter_map(|p| p.get("items")).collect();
				let mut items = items.iter().enumerate();
				items.find_map(|(i, item)| self.unknown(&inner, item, &format!("{at}/{i}")))
			}
			_ => None,
		}
	}

	pub fn query(&self, operation: &str, query: &Value) -> Result<(), Fault> {
		check(self.queries.get(operation), query)
	}
}

const MAX_EXTENSIONS_BYTES: usize = 16_384;

fn small(extensions: &Value) -> Result<(), Fault> {
	if extensions.to_string().len() > MAX_EXTENSIONS_BYTES {
		return Err(refuse(ErrorCode::PayloadTooLarge, "`extensions` is over 16 KiB."));
	}
	Ok(())
}

/// A change can be small and still be too much together with what was there.
pub fn fits(extensions: &Extensions) -> Result<(), Fault> {
	small(&json!(extensions))?;
	let few = extensions.0.len() <= Extensions::MOST;
	few.then_some(()).ok_or_else(|| Fault::field("/extensions", "would have more than 32 keys"))
}

/// In every part of a request. `input` and `output` are free data with a limit of their own.
fn small_extensions(value: &Value) -> Result<(), Fault> {
	let parts: Vec<&Value> = match value {
		Value::Object(fields) => {
			fields.get("extensions").map_or(Ok(()), small)?;
			let free = ["extensions", "input", "output"];
			fields.iter().filter(|(name, _)| !free.contains(&name.as_str())).map(|(_, part)| part).collect()
		}
		Value::Array(parts) => parts.iter().collect(),
		_ => return Ok(()),
	};
	parts.into_iter().try_for_each(small_extensions)
}

fn check(validator: Option<&Validator>, value: &Value) -> Result<(), Fault> {
	let Some(error) = validator.and_then(|v| v.iter_errors(value).next()) else { return Ok(()) };
	let said = error.to_string();
	// Without the value it still names the rule. The caller knows what they sent.
	let said = if said.len() > MOST_SAID { error.masked().to_string() } else { said };
	Err(Fault::field(error.instance_path().to_string(), said))
}

pub type Shared = Arc<App>;

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_push_goes_only_to_a_named_host_over_https() {
		let fits = |url: &str| PushPolicy::Public.check(&Delivery::Push { url: url.into(), max_batch: None }).is_ok();
		for url in ["https://example.com/events", "https://example.com:8443/", "https://EXAMPLE.com:443/a?b=c"] {
			assert!(fits(url), "{url}");
		}
		let refused = [
			"http://example.com/",
			"ftp://example.com/",
			"https://example.com:22/",
			"https://example.com:80/",
			"https://1.1.1.1/",
			"https://127.0.0.1/",
			"https://2130706433/",
			"https://0x7f.1/",
			"https://[::1]/",
			"https://[2606:4700::1111]/",
			"https://user:secret@example.com/",
			"https://user@example.com/",
			"https://example.com/#part",
			"http://localhost:8080/",
			"file:///etc/passwd",
			"//example.com",
			"",
		];
		for url in refused {
			assert!(!fits(url), "{url}");
		}
	}
}
