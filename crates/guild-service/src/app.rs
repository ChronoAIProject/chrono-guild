use std::{
	collections::{BTreeSet, HashMap},
	sync::Arc,
};

use guild_contract::{openapi, operation::OPERATIONS, runtime::Delivery, signing::Secret};
use guild_valkey::{Limiter, Rate, Shards, Valkey};
use jsonschema::Validator;
use serde_json::{Value, json};
use tokio::sync::watch;
use url::{Host, Url};
use zeroize::Zeroizing;

use crate::{
	agreement::Agreement,
	auth::Identity,
	board::Board,
	fault::Fault,
	feeds::Feeds,
	keys::{Keys, Sealed},
	store::Store,
	streams::Places,
	turns::Turns,
	vault::{random, signing_secret},
	wakes::Wakes,
};

/// 60 a minute for each webhook trigger, and as many at once.
const HOOKS: Rate = Rate { per_second: 1, burst: 60 };

pub struct App {
	pub store: Store,
	pub identity: Identity,
	/// None if this deployment serves no web board.
	pub board: Option<Board>,
	pub keys: Keys,
	/// Service accounts that may ask where a person can work.
	pub directory_accounts: BTreeSet<String>,
	/// Shared with NyxID. Without it, no NyxID event is accepted.
	pub identity_secret: Option<String>,
	pub push: PushPolicy,
	/// Every new runtime gets this secret, so that a receiver can be set up before the mock starts.
	pub fixed_signing_secret: Option<String>,
	pub checks: Checks,
	pub valkey: Option<Valkey>,
	pub limiter: Limiter,
	/// For each webhook trigger.
	pub hooks: Limiter,
	pub shards: Shards,
	pub agreement: Agreement,
	pub wakes: Wakes,
	pub feeds: Feeds,
	pub places: Places,
	pub draining: watch::Sender<bool>,
	pub turns: Turns,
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
			store,
			identity,
			board: None,
			keys,
			directory_accounts: BTreeSet::new(),
			identity_secret: None,
			push,
			fixed_signing_secret: None,
			checks: Checks::from_contract(),
			valkey: None,
			limiter: Limiter::new(None, Rate { per_second: 50, burst: 200 }, 1),
			hooks: Limiter::new(None, HOOKS, 1),
			shards: Shards::new(None, String::new()),
			agreement: Agreement::new(None, 0, replica_id()),
			wakes: Wakes::default(),
			feeds: Feeds::default(),
			places: Places::default(),
			draining: watch::Sender::new(false),
			turns: Turns::default(),
		}
	}

	/// `replicas` is the most that this deployment ever runs. `copies` is how many copies the Valkey server
	/// has.
	pub fn share(&mut self, valkey: Option<Valkey>, rate: Rate, replicas: u32, copies: u32) {
		let replica = replica_id();
		self.agreement = Agreement::new(valkey.clone(), copies, replica.clone());
		self.limiter = Limiter::new(valkey.clone(), rate, replicas);
		self.hooks = Limiter::new(valkey.clone(), HOOKS, replicas);
		self.shards = Shards::new(valkey.clone(), replica);
		self.valkey = valkey;
	}

	pub fn new_signing_secret(&self) -> String {
		self.fixed_signing_secret.clone().unwrap_or_else(signing_secret)
	}

	pub async fn secret<D: Sealed>(&self, record: &str, sealed: &str) -> Result<Secret, Fault> {
		let text = Zeroizing::new(self.keys.open::<D>(&self.store, record, sealed).await?);
		Secret::parse(&text).map_err(Fault::internal)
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
		check(self.bodies.get(operation), body)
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
				let takes_any = |p: &&Value| !matches!(p["additionalProperties"], Value::Null | Value::Bool(false));
				if named.is_empty() || parts.iter().any(takes_any) {
					return None;
				}
				fields.iter().find_map(|(name, value)| {
					let at = format!("{at}/{}", name.replace('~', "~0").replace('/', "~1"));
					let inner: Vec<&Value> = named.iter().filter_map(|p| p.get(name)).collect();
					if inner.is_empty() { Some(at) } else { self.unknown(&inner, value, &at) }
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

fn check(validator: Option<&Validator>, value: &Value) -> Result<(), Fault> {
	let Some(error) = validator.and_then(|v| v.iter_errors(value).next()) else { return Ok(()) };
	Err(Fault::field(error.instance_path().to_string(), error.to_string()))
}

pub type Shared = Arc<App>;
