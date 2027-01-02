//! Who may call the deployed service. NyxID is a stand-in here, and everything else is real.

mod support;

use std::{
	sync::atomic::{AtomicUsize, Ordering},
	time::{Duration, Instant},
};

use guild_client::{
	Client, Credential,
	contract::{ask::StopReason, common::*, error::ErrorCode, ids::WorkspaceId, inbox::ReadinessStatus, org::*},
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use support::{
	nyxid::{ISSUER, NyxId},
	*,
};

fn wanted() -> CreateWorkspace {
	CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Person("alice".into()),
		name: "Test".into(),
		key_prefix: format!("T{}", &random().to_uppercase()[..8]),
		spend_unit: None,
		limits: WorkspaceLimits::default(),
		external_id: None,
		extensions: Default::default(),
	}
}

struct Setup {
	nyxid: NyxId,
	guild: Guild,
	workspace: WorkspaceId,
	/// Alice through the first replica and through the second.
	alice: [Client; 2],
	/// The second replica's way to Valkey.
	line: Line,
}

/// Alice through each replica, with a new sign-in.
fn signed_in(nyxid: &NyxId, guild: &Guild) -> [Client; 2] {
	let token = nyxid.person("alice");
	[0, 1].map(|n| client(&guild.replicas[n].url, &token))
}

impl Setup {
	async fn new() -> Outcome<Self> {
		let nyxid = NyxId::start().await?;
		let line = Line::to(valkey_port()).await?;
		let mut guild = Guild::serve(&nyxid).await?;
		guild.add().await?;
		guild.settings.push(("GUILD_VALKEY_URL", format!("rediss://localhost:{}", line.port)));
		guild.add().await?;
		let alice = signed_in(&nyxid, &guild);
		let workspace = alice[0].create_workspace(&wanted(), &random()).await?.id;
		Ok(Self { nyxid, guild, workspace, alice, line })
	}

	async fn read(&self, replica: usize) -> Result<(), Option<ErrorCode>> {
		self.alice[replica].get_workspace(&self.workspace).await.map(drop).map_err(|error| error.code())
	}

	/// How often Valkey did not answer the two replicas in time.
	async fn valkey_failed(&self) -> Outcome<u64> {
		let mut failed = 0;
		for replica in &self.guild.replicas {
			let metrics = reqwest::get(&replica.metrics).await?.text().await?;
			let count = metrics.lines().find_map(|line| line.strip_prefix("guild_valkey_errors_total "));
			failed += count.map_or(Ok(0), str::parse::<u64>)?;
		}
		Ok(failed)
	}

	/// Both replicas read once, so that both use what is remembered.
	async fn warm(&self) {
		assert_eq!((self.read(0).await, self.read(1).await), (Ok(()), Ok(())));
	}

	/// The seconds until every one of these replicas refuses Alice.
	async fn refused_after(&self, replicas: &[usize], limit: u64) -> Outcome<f64> {
		let started = Instant::now();
		until("Alice is refused", limit, async || {
			for replica in replicas {
				match self.read(*replica).await {
					Err(Some(ErrorCode::Unauthenticated)) => {}
					Ok(()) => return Ok(None),
					other => return Err(format!("{other:?}").into()),
				}
			}
			Ok(Some(()))
		})
		.await?;
		Ok(started.elapsed().as_secs_f64())
	}

	async fn send(&self, create: bool, headers: &[(&str, String)]) -> Outcome<(StatusCode, String)> {
		let (http, url) = (reqwest::Client::new(), &self.guild.url);
		let mut request = match create {
			true => {
				let body = serde_json::to_string(&wanted())?;
				let request = http.post(format!("{url}/v1/workspaces")).header("content-type", "application/json");
				request.header("idempotency-key", random()).body(body)
			}
			false => http.get(format!("{url}/v1/workspaces/{}", self.workspace)),
		};
		for (name, value) in headers {
			request = request.header(*name, value);
		}
		let response = request.send().await?;
		let status = response.status();
		let body: Value = serde_json::from_slice(&response.bytes().await?)?;
		Ok((status, body["code"].as_str().unwrap_or_default().to_owned()))
	}
}

fn bearer(token: String) -> (&'static str, String) {
	("authorization", format!("Bearer {token}"))
}

fn asserted(token: String) -> (&'static str, String) {
	("x-nyxid-identity-token", token)
}

#[tokio::test(flavor = "multi_thread")]
async fn only_tokens_meant_for_guild_count() -> Outcome {
	let setup = Setup::new().await?;
	let nyxid = &setup.nyxid;
	let with = |client: Option<&str>, changes: Value| {
		let mut claims = NyxId::claims(client, "alice");
		claims.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
		bearer(nyxid.sign(&claims))
	};
	let assertion = |changes: Value| {
		let mut claims = NyxId::assertion_claims("alice");
		claims.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
		asserted(nyxid.sign(&claims))
	};
	let stranger = NyxId::start().await?;
	let parts: Vec<String> = nyxid.person("alice").split('.').map(str::to_owned).collect();
	// {"alg":"none","typ":"JWT"}
	let unsigned = format!("eyJhbGciOiJub25lIiwidHlwIjoiSldUIn0.{}.", parts[1]);
	let altered = format!("{}.{}.{}", parts[0], nyxid.person("mallory").split('.').nth(1).unwrap(), parts[2]);
	let past = jiff::Timestamp::now().as_second() - 60;
	let refused = [
		("a development person", vec![bearer("dev-person-alice".into())]),
		("a development service", vec![bearer("dev-service-alice".into())]),
		("a development assertion", vec![asserted("dev-alice".into())]),
		("no token", vec![]),
		("a browser session of NyxID itself", vec![with(None, json!({ "sid": "s" }))]),
		("another app", vec![with(Some("shop"), json!({}))]),
		("a refresh token", vec![with(Some("board"), json!({ "token_type": "refresh" }))]),
		("an id token", vec![with(Some("board"), json!({ "token_type": "id" }))]),
		("a relay token", vec![with(Some("board"), json!({ "relay": true }))]),
		("a forwarded token", vec![with(Some("board"), json!({ "assistant_forward": true }))]),
		("a token bound to a key", vec![with(Some("board"), json!({ "cnf": { "jkt": "x" } }))]),
		("another audience", vec![with(Some("board"), json!({ "aud": "https://other.test" }))]),
		("another issuer", vec![with(Some("board"), json!({ "iss": "https://other.test" }))]),
		("an expired token", vec![with(Some("board"), json!({ "exp": past }))]),
		("a token without an expiry", vec![with(Some("board"), json!({ "exp": null }))]),
		("a service account that is not listed", vec![with(None, json!({ "sa": true, "sub": "alice" }))]),
		("a service account of a listed client", vec![with(Some("board"), json!({ "sa": true }))]),
		("another signer", vec![bearer(stranger.person("alice"))]),
		("no signature", vec![bearer(unsigned)]),
		("altered claims", vec![bearer(altered)]),
		("an assertion for another service", vec![assertion(json!({ "nyx_service_id": "svc-other" }))]),
		("an assertion for another audience", vec![assertion(json!({ "aud": "https://other.test" }))]),
		("an expired assertion", vec![assertion(json!({ "exp": past }))]),
		("an access token as an assertion", vec![asserted(nyxid.person("alice"))]),
		("an assertion as an access token", vec![bearer(nyxid.sign(&NyxId::assertion_claims("alice")))]),
		("two subjects", vec![bearer(nyxid.person("bob")), assertion(json!({}))]),
		("a good assertion with a bad token", vec![bearer("dev-person-alice".into()), assertion(json!({}))]),
	];
	for (what, headers) in refused {
		for create in [false, true] {
			let answer = setup.send(create, &headers).await?;
			assert_eq!(answer, (StatusCode::UNAUTHORIZED, "unauthenticated".into()), "{what}, create: {create}");
		}
	}
	let robot = bearer(nyxid.sign(&{
		let mut claims = NyxId::claims(None, "robot");
		claims["sa"] = true.into();
		claims
	}));
	// These name someone and prove no person.
	let others = [
		("the runner", vec![with(Some("runner"), json!({}))], StatusCode::OK),
		("a delegated token", vec![with(Some("board"), json!({ "delegated": true }))], StatusCode::OK),
		("a token with an actor", vec![with(Some("board"), json!({ "act": { "sub": "x" } }))], StatusCode::OK),
		("an assertion", vec![assertion(json!({}))], StatusCode::OK),
		("an assertion that names an app", vec![assertion(json!({ "client_id": "shop" }))], StatusCode::OK),
		("an assertion that names a listed app", vec![assertion(json!({ "client_id": "board" }))], StatusCode::OK),
		("a listed service account", vec![robot], StatusCode::NOT_FOUND),
	];
	for (what, headers, reads) in others {
		assert_eq!(setup.send(false, &headers).await?.0, reads, "{what}");
		let answer = setup.send(true, &headers).await?;
		assert_eq!(answer, (StatusCode::FORBIDDEN, "person_required".into()), "{what}");
	}
	assert_eq!(setup.send(true, &[bearer(nyxid.person("alice"))]).await?.0, StatusCode::CREATED);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_audit_takes_the_app_only_from_the_signed_identity() -> Outcome {
	let setup = Setup::new().await?;
	let (nyxid, id, alice) = (&setup.nyxid, &setup.workspace, &setup.alice[0]);
	let (key, key_id) = nyxid.agent_key("alice");
	let agent = json!({ "name": "Helper", "owner": { "type": "person", "id": "alice" } });
	alice.create_agent(id, &serde_json::from_value(json!({ "agent": agent, "key_id": key_id }))?, &random()).await?;
	alice.put_member(id, "robot", &PutMember::new("Robot", Role::Member)).await?;

	let person = bearer(nyxid.access_for("board", "alice"));
	let signed = |claims: &Value| asserted(nyxid.sign(claims));
	let mut claims = NyxId::assertion_claims("alice");
	let unnamed = signed(&claims);
	claims["client_id"] = "shop".into();
	let named = signed(&claims);
	let mut service = NyxId::assertion_claims("robot");
	service["principal_kind"] = "service_account".into();
	service["client_id"] = "shop".into();
	let mut agent = NyxId::key_claims(&key_id, "alice");
	agent["client_id"] = "shop".into();

	let http = reqwest::Client::new();
	let workspace = format!("{}/v1/workspaces/{id}", setup.guild.url);
	let member = serde_json::to_string(&PutMember::new("Member", Role::Member))?;
	let (ok, denied) = (StatusCode::OK, StatusCode::FORBIDDEN);
	let mut apps = vec![];
	for (who, headers, status) in [
		("both", vec![person.clone(), named.clone()], ok),
		("unnamed", vec![person.clone(), unnamed], ok),
		("bearer", vec![person], ok),
		("assertion", vec![named.clone()], denied),
		("key", vec![bearer(key.clone())], denied),
		("owner", vec![bearer(key), named], denied),
		("agent", vec![signed(&agent)], denied),
		("service", vec![bearer(nyxid.service("robot"))], denied),
		("account", vec![signed(&service)], denied),
	] {
		let mut request = http.put(format!("{workspace}/members/{who}")).header("content-type", "application/json");
		for (name, value) in headers {
			request = request.header(name, value);
		}
		let answer = request.body(member.clone()).send().await?;
		assert_eq!(answer.status(), status, "{who}");
		let request_id = answer.headers()["x-request-id"].to_str()?;
		let audit = http.get(format!("{workspace}/audit")).bearer_auth(nyxid.person("alice")).send().await?;
		let page: Page<Value> = serde_json::from_slice(&audit.error_for_status()?.bytes().await?)?;
		let record = page.items.iter().find(|r| r["request_id"] == request_id).ok_or("missing audit record")?;
		if let Some(app) = record.get("app") {
			apps.push((who, app.clone()));
		}
	}
	assert_eq!(apps, [("both", json!("shop")), ("assertion", json!("shop"))]);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_operator_audit_names_the_operators_app() -> Outcome {
	let setup = Setup::new().await?;
	setup.nyxid.make_operator("root");
	let mut claims = NyxId::assertion_claims("root");
	claims["client_id"] = "console".into();
	let mut headers = reqwest::header::HeaderMap::new();
	headers.insert("x-nyxid-identity-token", setup.nyxid.sign(&claims).parse()?);
	let http = reqwest::Client::builder().default_headers(headers).build()?;
	let root = Client::new(http, &setup.guild.url, Some(Credential::Bearer(setup.nyxid.person("root"))));
	root.stop_workspace(&setup.workspace, &StopWorkspace { reason: "Pause".into() }).await?;
	let outside = root.list_operator_audit(&PageQuery::default()).await?.items;
	let inside = setup.alice[0].list_audit(&setup.workspace, &PageQuery::default()).await?.items;
	let stop = outside.iter().find(|r| r.operation == "stopWorkspace").ok_or("no operator record")?;
	let copy = inside.iter().find(|r| r.request_id == stop.request_id).ok_or("no workspace copy")?;
	assert_eq!(json!(stop)["app"], "console");
	assert!(json!(copy).get("app").is_none());
	setup.guild.clean().await
}

/// While NyxID moves to another address, some apps get tokens with its new name and others with the old one.
#[tokio::test(flavor = "multi_thread")]
async fn one_nyxid_can_have_two_names() -> Outcome {
	const NEW: &str = "https://new.nyxid.test";
	let mut setup = Setup::new().await?;
	setup.guild.settings.retain(|(name, _)| *name != "GUILD_NYXID_AUDIENCE");
	setup.guild.settings.push(("GUILD_NYXID_ISSUER", format!("{ISSUER}, {NEW},")));
	setup.guild.add().await?;
	let [one, both] = [0, 2].map(|n| &setup.guild.replicas[n].url);
	let person = |client: &str, changes: Value| {
		let mut claims = NyxId::claims(Some(client), "alice");
		claims.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
		bearer(setup.nyxid.sign(&claims))
	};
	let assertion = |changes: Value| {
		let mut claims = NyxId::assertion_claims("alice");
		claims.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
		asserted(setup.nyxid.sign(&claims))
	};
	let other = "https://other.test";
	let (yes, no) = (StatusCode::OK, StatusCode::UNAUTHORIZED);
	for (what, sent, with_one, with_both) in [
		("the first name", person("board", json!({})), yes, yes),
		("the second name", person("board", json!({ "iss": NEW, "aud": NEW })), no, yes),
		("the second issuer for the first audience", person("board", json!({ "iss": NEW })), no, yes),
		("the first issuer for the second audience", person("board", json!({ "aud": NEW })), no, yes),
		("a third issuer", person("board", json!({ "iss": other, "aud": NEW })), no, no),
		("a third audience", person("board", json!({ "iss": NEW, "aud": other })), no, no),
		("both names as one", person("board", json!({ "iss": format!("{ISSUER}, {NEW}") })), no, no),
		("another app", person("shop", json!({ "iss": NEW, "aud": NEW })), no, no),
		("an assertion with the first name", assertion(json!({})), yes, yes),
		("an assertion with the second name", assertion(json!({ "iss": NEW })), no, yes),
		("an assertion with a third name", assertion(json!({ "iss": other })), no, no),
		("an assertion for NyxID", assertion(json!({ "iss": NEW, "aud": NEW })), no, no),
	] {
		for (url, expected) in [(one, with_one), (both, with_both)] {
			let request = reqwest::Client::new().get(format!("{url}/v1/workspaces/{}", setup.workspace));
			assert_eq!(request.header(sent.0, &sent.1).send().await?.status(), expected, "{what}");
		}
	}

	// It is the same person, and a sign-in with the second name proves as much.
	let [old, new] = [json!({}), json!({ "iss": NEW, "aud": NEW })].map(|changes| {
		let (_, token) = person("board", changes);
		client(both, token.strip_prefix("Bearer ").unwrap())
	});
	let theirs = new.create_workspace(&wanted(), &random()).await?;
	assert_eq!(theirs.owner, Owner::Person("alice".into()));
	let (old, new) = (old.get_me().await?, new.get_me().await?);
	assert_eq!((&old, old.memberships.len(), old.person_present), (&new, 2, true));
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_yes_is_shared_and_an_event_ends_it_on_both_replicas() -> Outcome {
	let mut setup = Setup::new().await?;
	setup.warm().await;
	let before = setup.nyxid.questions();
	for _ in 0..10 {
		setup.warm().await;
	}
	assert_eq!(setup.nyxid.questions(), before, "a remembered answer was asked for again");

	setup.nyxid.revoke("alice");
	setup.warm().await;
	let status = setup.nyxid.tell(&setup.guild.url, "user.disabled", json!({ "user_id": "alice" })).await?;
	assert_eq!(status, StatusCode::NO_CONTENT);
	setup.refused_after(&[0, 1], 5).await?;

	// A no holds for its token alone.
	setup.nyxid.allow("alice");
	setup.alice = signed_in(&setup.nyxid, &setup.guild);
	setup.warm().await;
	setup.guild.clean().await
}

/// A person who writes is confirmed at that moment, whatever is remembered.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_by_a_person_never_uses_what_is_remembered() -> Outcome {
	let setup = Setup::new().await?;
	setup.warm().await;
	setup.nyxid.revoke("alice");
	setup.warm().await;
	let refused = setup.alice[0].create_workspace(&wanted(), &random()).await.unwrap_err();
	assert_eq!(refused.code(), Some(ErrorCode::Unauthenticated));
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn without_an_event_a_yes_ends_after_thirty_seconds() -> Outcome {
	let setup = Setup::new().await?;
	setup.warm().await;
	setup.nyxid.revoke("alice");
	let failed = setup.valkey_failed().await?;
	let after = setup.refused_after(&[0, 1], 30).await?;
	// A replica that waits more than 100 ms for Valkey asks NyxID, and then it knows sooner.
	let failed = setup.valkey_failed().await? - failed;
	assert!(after > 5.0 || failed > 0, "nothing was remembered: {after}");
	setup.guild.clean().await
}

/// NyxID says yes, Alice is disabled, and the yes arrives after the clear.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_answer_cannot_undo_a_clear() -> Outcome {
	let setup = Setup::new().await?;
	setup.nyxid.slow(Duration::from_secs(3));
	let slow = {
		let (alice, workspace) = (setup.alice[0].clone(), setup.workspace.clone());
		tokio::spawn(async move { alice.get_workspace(&workspace).await.map_err(|error| error.code()) })
	};
	tokio::time::sleep(Duration::from_secs(1)).await;
	setup.nyxid.revoke("alice");
	setup.nyxid.slow(Duration::ZERO);
	setup.nyxid.tell(&setup.guild.url, "user.tokens_revoked", json!({ "user_id": "alice" })).await?;
	assert_eq!(slow.await?.unwrap_err(), Some(ErrorCode::Unauthenticated), "the old yes was used");
	setup.refused_after(&[0, 1], 1).await?;
	setup.guild.clean().await
}

/// The replica that gets the event has lost its way to Valkey. The other one still forgets in time.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_without_valkey_holds_up_no_clear() -> Outcome {
	let mut setup = Setup::new().await?;
	setup.warm().await;
	setup.line.set(false);
	setup.nyxid.revoke("alice");
	setup.nyxid.tell(&setup.guild.replicas[1].url, "user.disabled", json!({ "user_id": "alice" })).await?;
	setup.refused_after(&[0, 1], 5).await?;
	// It comes back and trusts nothing from before.
	setup.line.set(true);
	setup.nyxid.allow("alice");
	setup.alice = signed_in(&setup.nyxid, &setup.guild);
	setup.warm().await;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_generation_makes_its_entries_useless() -> Outcome {
	let valkey = OwnValkey::start().await?;
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	guild.settings.push(("GUILD_VALKEY_URL", valkey.url.clone()));
	guild.add().await?;
	let alice = client(&guild.url, &nyxid.person("alice"));
	let workspace = alice.create_workspace(&wanted(), &random()).await?.id;
	alice.get_workspace(&workspace).await?;
	nyxid.revoke("alice");
	alice.get_workspace(&workspace).await?;
	let lose = "for _, key in ipairs(redis.call('KEYS', '*answers*generation')) do redis.call('DEL', key) end return 1";
	valkey.cli(&["eval", lose, "0"]).await?;
	let refused = alice.get_workspace(&workspace).await.unwrap_err();
	assert_eq!(refused.code(), Some(ErrorCode::Unauthenticated));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawn_signing_key_stops_counting_on_both_replicas() -> Outcome {
	let setup = Setup::new().await?;
	setup.warm().await;
	setup.nyxid.replace_key().await?;
	// One replica cannot reach Valkey, and its keys are in its own memory.
	setup.line.set(false);
	setup.nyxid.tell(&setup.guild.replicas[0].url, "signing_keys.changed", json!({})).await?;
	setup.refused_after(&[0, 1], 5).await?;
	let fresh = client(&setup.guild.url, &setup.nyxid.person("alice"));
	for _ in 0..2 {
		fresh.get_workspace(&setup.workspace).await?;
	}
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn while_nyxid_is_silent_nothing_new_is_believed() -> Outcome {
	let setup = Setup::new().await?;
	setup.warm().await;
	setup.nyxid.silence(true);
	setup.warm().await;
	let write = setup.alice[0].create_workspace(&wanted(), &random()).await.unwrap_err();
	assert_eq!(write.code(), Some(ErrorCode::IdentityUnavailable));
	assert!(write.repeat().is_some());
	assert_eq!(setup.alice[0].get_readiness().await?.status, ReadinessStatus::Degraded);
	let bob = client(&setup.guild.url, &setup.nyxid.person("bob"));
	let read = bob.get_workspace(&setup.workspace).await.unwrap_err();
	assert_eq!(read.code(), Some(ErrorCode::IdentityUnavailable));
	setup.nyxid.silence(false);
	setup.alice[0].create_workspace(&wanted(), &random()).await?;
	// During the silence it may also have asked for the signing keys. It asks for them again each second.
	let ready = async || Ok((setup.alice[0].get_readiness().await?.status == ReadinessStatus::Ready).then_some(()));
	until("Guild is ready again", 20, ready).await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_operator_can_make_guild_forget() -> Outcome {
	let setup = Setup::new().await?;
	setup.nyxid.make_operator("root");
	let clear = async |subject: &str, what: &'static str| -> Outcome<StatusCode> {
		let request = reqwest::Client::new().post(format!("{}/v1/admin/identity-clears", setup.guild.url));
		let request = request.bearer_auth(setup.nyxid.person(subject)).header("content-type", "application/json");
		let request = request.header("idempotency-key", random()).body(what);
		Ok(request.send().await?.status())
	};
	let alice = r#"{ "type": "user", "id": "alice" }"#;
	setup.warm().await;
	setup.nyxid.revoke("alice");
	assert_eq!(clear("bob", alice).await?, StatusCode::FORBIDDEN);
	setup.warm().await;
	assert_eq!(clear("root", alice).await?, StatusCode::NO_CONTENT);
	setup.refused_after(&[0, 1], 5).await?;
	for other in [r#"{ "type": "user", "id": "nobody" }"#, r#"{ "type": "everything" }"#] {
		assert_eq!(clear("root", other).await?, StatusCode::NO_CONTENT);
	}
	let audit = setup.guild.all("audit").await?;
	let about = |who: &str| {
		audit.iter().filter(|d| d["record"]["operation"] == "clearIdentity" && d["record"]["target"] == who).count()
	};
	assert_eq!((about("alice"), about("nobody"), about("everything")), (1, 0, 1));
	setup.guild.clean().await
}

/// The exporter and the code that counts must share one recorder, and nothing but this page shows it.
#[tokio::test(flavor = "multi_thread")]
async fn the_metrics_page_shows_what_happened() -> Outcome {
	let setup = Setup::new().await?;
	setup.warm().await;
	let page = reqwest::get(&setup.guild.replicas[0].metrics).await?.text().await?;
	for start in [
		"guild_requests_total{operation=\"getWorkspace\",status=\"200\"} ",
		"guild_request_seconds_bucket{",
		"guild_identity_checks_total{result=\"active\"} ",
		"guild_valkey_up 1",
		// The first failure has to be a rise, or no alert sees it.
		"guild_pushes_total{result=\"no_answer\"} 0",
		"guild_key_service_calls_total{call=\"decrypt\",result=\"failed\"} 0",
		"guild_requests_total{operation=\"receiveIdentityEvent\",status=\"401\"} 0",
	] {
		assert!(page.lines().any(|line| line.starts_with(start)), "no {start} in\n{page}");
	}
	let hidden = reqwest::get(format!("{}/metrics", setup.guild.replicas[0].url)).await?;
	assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_identity_assertions_count() -> Outcome {
	let setup = Setup::new().await?;
	let kid = setup.nyxid.key_id();
	for (kind, counts) in [(None, true), (Some("JWT"), true), (Some("at+jwt"), false), (Some("other+jwt"), false)] {
		let mut header = json!({ "alg": "RS256", "kid": kid });
		if let Some(kind) = kind {
			header["typ"] = kind.into();
		}
		let assertion = setup.nyxid.sign_under(&header, &NyxId::assertion_claims("alice"));
		let (status, code) = setup.send(false, &[asserted(assertion)]).await?;
		let expected = if counts { StatusCode::OK } else { StatusCode::UNAUTHORIZED };
		assert_eq!(status, expected, "typ {kind:?}: {code}");
	}
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn it_does_not_start_when_the_assertion_audience_is_the_service_id() -> Outcome {
	let nyxid = NyxId::start().await?;
	let start = tokio::process::Command::new(env!("CARGO_BIN_EXE_guild"))
		.arg("serve")
		.envs(nyxid.settings())
		.env("GUILD_NYXID_SERVICE_ID", "guild-service")
		.env("GUILD_NYXID_ASSERTION_AUDIENCE", " guild-service ")
		.kill_on_drop(true)
		.output();
	let ended = tokio::time::timeout(Duration::from_secs(10), start).await??;
	let said = String::from_utf8_lossy(&ended.stdout);
	assert!(!ended.status.success() && said.contains("GUILD_NYXID_ASSERTION_AUDIENCE must differ"), "{said}");
	Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn fields_that_nyxid_adds_change_nothing() -> Outcome {
	let setup = Setup::new().await?;
	let (nyxid, url) = (&setup.nyxid, &setup.guild.replicas[0].url);
	let token = [bearer(nyxid.person("alice"))];
	let answer = json!({
		"active": true, "sub": "alice", "token_type": "access", "roles": [], "added": { "later": [1] },
	});
	nyxid.answer_instead(Some((200, &answer.to_string())));
	assert_eq!(setup.send(false, &token).await?.0, StatusCode::OK);
	nyxid.answer_instead(None);
	nyxid.revoke("alice");
	let event = json!({
		"event_id": "added-1", "occurred_at": "2026-12-22T00:00:00Z", "event_type": "user.disabled",
		"data": { "user_id": "alice", "added": true }, "added": { "later": [1] },
	});
	let (body, at) = (event.to_string(), jiff::Timestamp::now().as_second().to_string());
	let signature = NyxId::event_signature(support::nyxid::EVENT_SECRET, &at, &body);
	assert_eq!(nyxid.send_event(url, "added-1", &at, &signature, body).await?, StatusCode::NO_CONTENT);
	until("the token is refused", 5, async || {
		Ok((setup.send(false, &token).await?.0 == StatusCode::UNAUTHORIZED).then_some(()))
	})
	.await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn get_me_asks_nyxid_each_time() -> Outcome {
	let setup = Setup::new().await?;
	let (nyxid, url) = (&setup.nyxid, &setup.guild.replicas[0].url);
	let person = client(url, &nyxid.person("alice"));
	let me = person.get_me().await?;
	assert!(me.person_present && me.subject == "alice", "{me:?}");
	nyxid.revoke("alice");
	// An answer that is a moment old may count for reads. It never shows that a person is there now.
	assert_eq!(person.get_me().await.unwrap_err().code(), Some(ErrorCode::Unauthenticated));
	setup.guild.clean().await
}

/// A product acts for many people through one account, so it has a limit of its own. A person who has no
/// room left is refused alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_product_has_more_room_than_a_person() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	let rates = [
		("GUILD_PERSON_RATE_PER_SECOND", "1"),
		("GUILD_PERSON_RATE_BURST", "10"),
		("GUILD_PRODUCT_RATE_PER_SECOND", "1"),
		("GUILD_PRODUCT_RATE_BURST", "300"),
	];
	guild.settings.extend(rates.map(|(name, value)| (name, value.to_owned())));
	guild.add().await?;
	let account = nyxid.service("robot");
	let asserted = nyxid.sign(&NyxId::assertion_claims("robot"));
	let proxied = Client::new(reqwest::Client::new(), &guild.url, Some(Credential::Assertion(asserted)));
	for product in [client(&guild.url, &account), proxied] {
		for _ in 0..60 {
			product.get_me().await?;
		}
	}
	let (alice, started) = (client(&guild.url, &nyxid.person("alice")), Instant::now());
	let (had_room, limit) = until_refused(async || alice.get_me().await).await?;
	assert_eq!(limit, Some(StopReason::RequestsPerCaller));
	assert!(guild.room(0, 10, started).await?.contains(&had_room), "{had_room} had room");
	let bob = client(&guild.url, &nyxid.person("bob"));
	for _ in 0..5 {
		bob.get_me().await?;
	}
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_whose_client_nyxid_refuses_takes_no_requests() -> Outcome {
	let mut setup = Setup::new().await?;
	setup.nyxid.expect_secret("a-newer-secret");
	let mut replica = setup.guild.launch().await?;
	let refused = |line: &String| line.contains("NyxID refuses Guild's own client");
	let said = async || Ok(replica.log.lock().unwrap().iter().any(refused).then_some(()));
	until("the replica says what is wrong", 20, said).await?;
	// It asks again several times in this time.
	tokio::time::sleep(Duration::from_secs(12)).await;
	let (status, body) = replica.readiness().await?;
	assert!(status == 503 && body.contains("NyxID refuses Guild's own client"), "{status} {body}");
	assert_eq!(
		replica.log.lock().unwrap().iter().filter(|line| refused(line)).count(),
		1,
		"it says so again and again"
	);
	assert!(!replica.ended());
	assert_eq!(setup.alice[0].get_readiness().await?.status, ReadinessStatus::Ready, "one that runs goes on");

	setup.nyxid.expect_secret("guild-secret");
	until("the replica is ready", 20, async || Ok((replica.readiness().await?.0 == 200).then_some(()))).await?;

	// A NyxID that says nothing is no reason to refuse requests.
	setup.nyxid.silence(true);
	setup.guild.add().await?;
	let new = client(&setup.guild.replicas[2].url, &setup.nyxid.person("alice"));
	let unknown = new.get_workspace(&setup.workspace).await.unwrap_err();
	assert_eq!(unknown.code(), Some(ErrorCode::IdentityUnavailable), "it has never seen a key of NyxID");
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_assertion_counts_again_when_the_proxy_repeats_a_request() -> Outcome {
	let setup = Setup::new().await?;
	let http = reqwest::Client::new();
	let task = json!({ "title": "Test", "goal": "Once" }).to_string();
	let (key, assertion) = (random(), setup.nyxid.sign(&NyxId::assertion_claims("alice")));
	let mut answers = vec![];
	for replica in &setup.guild.replicas {
		let items = format!("{}/v1/workspaces/{}/work-items", replica.url, setup.workspace);
		let read = http.get(&items).header("x-nyxid-identity-token", &assertion);
		assert_eq!(read.send().await?.status(), StatusCode::OK);
		let write = http.post(&items).header("content-type", "application/json");
		let write = write.header("x-nyxid-identity-token", &assertion).header("idempotency-key", &key);
		let response = write.body(task.clone()).send().await?;
		answers.push((response.status(), response.text().await?));
	}
	assert_eq!((answers[0].0, &answers[0]), (StatusCode::CREATED, &answers[1]));
	setup.guild.clean().await
}

/// A Guild with one replica, on which a person may send so many requests at once and then one a second.
async fn with_room_for(burst: u32) -> Outcome<(NyxId, Guild)> {
	let nyxid = NyxId::start().await?;
	let mut guild = Guild::serve(&nyxid).await?;
	let rates = [("GUILD_PERSON_RATE_PER_SECOND", "1".to_owned()), ("GUILD_PERSON_RATE_BURST", burst.to_string())];
	guild.settings.extend(rates);
	guild.add().await?;
	Ok((nyxid, guild))
}

/// How often each outcome came, by its error code.
type Counted = std::collections::BTreeMap<&'static str, usize>;

async fn outcomes<T>(sent: impl IntoIterator<Item = impl Future<Output = Result<T, guild_client::Error>>>) -> Counted {
	let mut all = Counted::new();
	for outcome in futures_util::future::join_all(sent).await {
		let code = outcome.err().map(|error| error.code().map_or("no answer", |code| code.as_str()));
		*all.entry(code.unwrap_or("done")).or_default() += 1;
	}
	all
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_is_over_their_limit_asks_nyxid_nothing() -> Outcome {
	let (nyxid, guild) = with_room_for(20).await?;
	let (alice, key) = (client(&guild.url, &nyxid.person("alice")), nyxid.agent_key("alice").0);
	let key = client(&guild.url, &key);
	let started = Instant::now();
	// It has no workspace here, so Guild learns whose it is and lets it do nothing. It counts for Alice.
	assert_eq!(key.get_me().await.unwrap_err().code(), Some(ErrorCode::Forbidden));
	let asked = nyxid.questions();
	let made = (0..60).map(|_| async { alice.create_workspace(&wanted(), &random()).await.map(drop) });
	let read = (0..60).map(|_| async { alice.get_me().await.map(drop) });
	let (made, read) = tokio::join!(outcomes(made), outcomes(read));
	let limited = made["rate_limited"] + read["rate_limited"];
	let had_room = 120 - limited;
	assert!(guild.room(0, 20, started).await?.contains(&(1 + had_room)), "{made:?} {read:?}");
	assert_eq!(nyxid.questions() - asked, had_room, "one for each request that had room: {made:?} {read:?}");

	// The same without anything that Guild remembers, and for her agent key too.
	assert!(nyxid.tell(&guild.url, "user.sessions_revoked", json!({ "user_id": "alice" })).await?.is_success());
	let asked = nyxid.questions();
	let reads = (0..30).flat_map(|_| [&alice, &key]).map(|caller| caller.get_me());
	let reads = outcomes(reads).await;
	let limited = reads["rate_limited"];
	assert!(guild.room(0, 20, started).await?.contains(&(1 + had_room + 60 - limited)), "{reads:?}");
	assert!(nyxid.questions() - asked <= 60 - limited, "{reads:?}");
	client(&guild.url, &nyxid.person("bob")).get_me().await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_that_nyxid_refuses_counts_too() -> Outcome {
	let (nyxid, guild) = with_room_for(5).await?;
	let ended: Vec<_> = (0..40).map(|_| nyxid.person("alice")).collect();
	ended.iter().for_each(|token| nyxid.revoke_token(token));
	let ended: Vec<_> = ended.iter().map(|token| client(&guild.url, token)).collect();
	let (started, asked) = (Instant::now(), nyxid.questions());
	let answers = outcomes(ended.iter().map(|alice| alice.get_my_workspaces())).await;
	let refused = answers["unauthenticated"];
	assert!(guild.room(0, 5, started).await?.contains(&refused), "{answers:?}");
	assert_eq!(answers["rate_limited"], 40 - refused);
	assert_eq!(nyxid.questions() - asked, refused);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_is_remembered_until_an_event_or_for_thirty_seconds() -> Outcome {
	let (nyxid, guild) = with_room_for(30).await?;
	let url = &guild.url;
	let [alice, bob] = ["alice", "bob"].map(|name| client(url, &nyxid.person(name)));
	let key = client(url, &nyxid.agent_key("carol").0);
	for who in ["alice", "bob", "carol"] {
		nyxid.revoke(who);
	}
	let all = [&alice, &bob, &key];
	let read = async |caller: &Client| caller.get_my_workspaces().await.map_err(|error| error.code());
	let ended = Err(Some(ErrorCode::Unauthenticated));
	let from = Instant::now();
	for caller in all {
		assert_eq!(read(caller).await.map(drop), ended);
	}
	let asked = nyxid.questions();
	for caller in all {
		let reads = outcomes((0..40).map(|_| caller.get_my_workspaces())).await;
		let made = outcomes((0..40).map(|_| async { caller.create_workspace(&wanted(), &random()).await })).await;
		let refused = Counted::from([("unauthenticated", 40)]);
		assert_eq!((reads, made), (refused.clone(), refused));
	}
	assert_eq!(nyxid.questions(), asked);
	// It took nothing from what she may send.
	client(url, &nyxid.person("dora")).get_me().await?;

	for who in ["alice", "bob", "carol"] {
		nyxid.allow(who);
	}
	// They still wait, because nobody told Guild.
	assert_eq!(read(&bob).await.map(drop), ended);
	assert_eq!(read(&key).await.map(drop), ended);
	let again = async |caller: &Client, seconds| {
		let counts = async || Ok((read(caller).await.map(drop) != ended).then_some(()));
		until("it counts again", seconds, counts).await
	};
	again(&bob, 60).await?;
	let waited = from.elapsed().as_secs_f64();
	assert!(waited > 29.5, "{waited} s");
	again(&key, 20).await?;

	nyxid.revoke("alice");
	let told = async || nyxid.tell(url, "user.sessions_revoked", json!({ "user_id": "alice" })).await;
	assert!(told().await?.is_success());
	until("alice is refused", 5, async || Ok((read(&alice).await.map(drop) == ended).then_some(()))).await?;
	nyxid.allow("alice");
	let from = Instant::now();
	assert!(told().await?.is_success());
	again(&alice, 10).await?;
	println!("after an event it counted again in {:?}", from.elapsed());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_secret_replaced_right_after_a_look_signs_nobody_out() -> Outcome {
	let setup = Setup::new().await?;
	setup.nyxid.revoke("bob");
	let bob = setup.nyxid.person("bob");
	// Each replica sees for itself that this no is about Bob.
	for replica in &setup.guild.replicas {
		let refused = client(&replica.url, &bob).get_workspace(&setup.workspace).await.unwrap_err();
		assert_eq!(refused.code(), Some(ErrorCode::Unauthenticated));
	}
	setup.nyxid.expect_secret("a-newer-secret");
	setup.nyxid.tell(&setup.guild.replicas[0].url, "signing_keys.changed", json!({})).await?;
	for replica in [0, 1] {
		until("the replica knows that the no is not about Alice", 15, async || match setup.read(replica).await {
			Err(Some(ErrorCode::IdentityUnavailable)) => Ok(Some(())),
			Err(Some(ErrorCode::Unauthenticated)) => Ok(None),
			other => Err(format!("{other:?}").into()),
		})
		.await?;
	}
	setup.nyxid.expect_secret("guild-secret");
	for replica in [0, 1] {
		until("Alice is signed in", 15, async || match setup.read(replica).await {
			Err(Some(ErrorCode::IdentityUnavailable)) => Ok(None),
			other => Ok(Some(other.map_err(|code| format!("{code:?}"))?)),
		})
		.await?;
	}
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn many_refused_sign_ins_cost_one_more_question_in_five_seconds() -> Outcome {
	let nyxid = NyxId::start().await?;
	nyxid.allow_roles(true);
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	let alice = client(&guild.url, &nyxid.person("alice"));
	let workspace = alice.create_workspace(&wanted(), &random()).await?.id;
	// By then it has asked what it asks at its start.
	tokio::time::sleep(Duration::from_secs(8)).await;
	nyxid.slow_organizations(Duration::from_millis(300));
	let (before, began) = (nyxid.organization_questions(), Instant::now());
	let refused = AtomicUsize::new(0);
	// They share their connections. Those who hang up need a new one each time, so there are few of them.
	let (http, url) = (reqwest::Client::new(), &guild.replicas[0].url);
	let guesses = (0..12).map(async |n| {
		while began.elapsed() < Duration::from_secs(12) {
			let guess = Client::new(http.clone(), url, Some(Credential::Bearer(format!("nyxid_ag_{}", random()))));
			let asked = guess.get_workspace(&workspace);
			if n < 4 {
				// Some of them hang up while Guild asks about its client.
				let _ = tokio::time::timeout(Duration::from_millis(pick(100) as u64), asked).await;
			} else {
				let error = asked.await.unwrap_err();
				assert_eq!(error.code(), Some(ErrorCode::Unauthenticated), "{error:?}");
				refused.fetch_add(1, Ordering::Relaxed);
			}
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
	});
	futures_util::future::join_all(guesses).await;
	let most = began.elapsed().as_secs() as usize / 5 + 1;
	let asked = nyxid.organization_questions() - before;
	let refused = refused.into_inner();
	assert!((1..=most).contains(&asked), "{asked} questions for {refused} refused sign-ins, and not at most {most}");
	assert!(refused > 100, "only {refused} were refused");

	// Somebody whose sign-in has really ended hears it with the next request.
	nyxid.revoke("alice");
	let gone = client(&guild.url, &nyxid.person("alice")).get_workspace(&workspace).await.unwrap_err();
	assert_eq!(gone.code(), Some(ErrorCode::Unauthenticated));
	guild.clean().await
}
