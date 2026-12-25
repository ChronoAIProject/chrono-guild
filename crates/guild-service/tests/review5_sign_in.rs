//! Review 5. Whether the deployed command ever takes a request for someone it is not, or for a person
//! who is present when no one is. NyxID is a stand-in. Everything else is real.

mod support;

use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use guild_client::contract::{common::*, ids::WorkspaceId, org::*};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use support::{nyxid::NyxId, *};
use tokio::task::JoinSet;

fn wanted() -> CreateWorkspace {
	CreateWorkspace {
		organization_access: None,
		owner: Owner::Person("alice".into()),
		name: "Test".into(),
		key_prefix: format!("T{}", &random().to_uppercase()[..8]),
		spend_unit: None,
		limits: WorkspaceLimits::default(),
		extensions: Default::default(),
	}
}

type Sent = Vec<(&'static str, Vec<u8>)>;

struct Setup {
	nyxid: NyxId,
	guild: Guild,
	workspace: WorkspaceId,
	/// The second replica's way to Valkey.
	line: Line,
}

/// What Guild answered: the status and the code of the refusal.
type Answer = (u16, String);

impl Setup {
	async fn new() -> Outcome<Self> {
		let nyxid = NyxId::start().await?;
		let line = Line::to(valkey_port()).await?;
		let mut guild = Guild::serve(&nyxid).await?;
		guild.add().await?;
		guild.settings.push(("GUILD_VALKEY_URL", format!("rediss://localhost:{}", line.port)));
		guild.add().await?;
		let alice = client(&guild.replicas[0].url, &nyxid.person("alice"));
		let workspace = alice.create_workspace(&wanted(), &random()).await?.id;
		Ok(Self { nyxid, guild, workspace, line })
	}

	/// Reads Alice's workspace, or creates one, which only a person who is present may do. Only Alice
	/// gets 200 for the read. Anyone else who is signed in gets 404.
	async fn send(&self, replica: usize, write: bool, headers: &Sent) -> Outcome<Answer> {
		let (http, url) = (reqwest::Client::new(), &self.guild.replicas[replica].url);
		let mut all = HeaderMap::new();
		for (name, value) in headers {
			all.append(HeaderName::from_static(name), HeaderValue::from_bytes(value)?);
		}
		let request = match write {
			true => {
				let body = serde_json::to_string(&wanted())?;
				let request = http.post(format!("{url}/v1/workspaces")).header("content-type", "application/json");
				request.header("idempotency-key", random()).body(body)
			}
			false => http.get(format!("{url}/v1/workspaces/{}", self.workspace)),
		};
		let response = request.headers(all).send().await?;
		let status = response.status().as_u16();
		let body: Value = serde_json::from_slice(&response.bytes().await?).unwrap_or_default();
		Ok((status, body["code"].as_str().unwrap_or_default().to_owned()))
	}

	async fn both(&self, headers: &Sent) -> Outcome<(Answer, Answer)> {
		Ok((self.send(0, false, headers).await?, self.send(0, true, headers).await?))
	}

	fn access(&self, client: Option<&str>, subject: &str, changes: Value) -> String {
		let mut claims = NyxId::claims(client, subject);
		merge(&mut claims, changes);
		self.nyxid.sign(&claims)
	}

	fn assertion(&self, subject: &str, changes: Value) -> String {
		let mut claims = NyxId::assertion_claims(subject);
		merge(&mut claims, changes);
		self.nyxid.sign(&claims)
	}
}

fn merge(claims: &mut Value, changes: Value) {
	for (name, value) in changes.as_object().unwrap() {
		match value {
			Value::String(text) if text == "<absent>" => claims.as_object_mut().unwrap().remove(name),
			_ => claims.as_object_mut().unwrap().insert(name.clone(), value.clone()),
		};
	}
}

fn bearer(token: &str) -> (&'static str, Vec<u8>) {
	("authorization", format!("Bearer {token}").into_bytes())
}

fn asserted(token: &str) -> (&'static str, Vec<u8>) {
	("x-nyxid-identity-token", token.as_bytes().to_vec())
}

fn refused() -> (Answer, Answer) {
	((401, "unauthenticated".into()), (401, "unauthenticated".into()))
}

fn person() -> (Answer, Answer) {
	((200, String::new()), (201, String::new()))
}

/// Signed in as Alice, and no proof that she is there.
fn subject_only() -> (Answer, Answer) {
	((200, String::new()), (403, "person_required".into()))
}

fn now() -> i64 {
	jiff::Timestamp::now().as_second()
}

/// Prints every case with what Guild answered and returns those that differ from what the rules ask.
async fn run(setup: &Setup, title: &str, cases: Vec<(&str, Sent, (Answer, Answer))>) -> Outcome<Vec<String>> {
	let mut wrong = vec![];
	println!("\n{title}");
	for (what, headers, expected) in cases {
		let got = setup.both(&headers).await?;
		let mark = if got == expected { "as the rules ask" } else { "DIFFERS" };
		println!("  {what}: read {:?}, write {:?}. {mark}", got.0, got.1);
		if got != expected {
			wrong.push(format!("{what}: got {got:?}, the rules ask for {expected:?}"));
		}
	}
	Ok(wrong)
}

#[tokio::test(flavor = "multi_thread")]
async fn headers_in_odd_shapes_name_nobody_else() -> Outcome {
	let setup = Setup::new().await?;
	let alice = setup.nyxid.person("alice");
	let says_alice = setup.assertion("alice", json!({}));
	let says_mallory = setup.assertion("mallory", json!({}));
	let runner = setup.access(Some("runner"), "alice", json!({}));
	let not_text = [b"Bearer ".as_slice(), &[0xff, 0xfe], alice.as_bytes()].concat();
	let cases = vec![
		("the plain token of the web board", vec![bearer(&alice)], person()),
		("both headers for Alice", vec![bearer(&alice), asserted(&says_alice)], person()),
		("Alice's token with an assertion for Mallory", vec![bearer(&alice), asserted(&says_mallory)], refused()),
		(
			"the runner's token with an assertion for Alice",
			vec![bearer(&runner), asserted(&says_alice)],
			subject_only(),
		),
		(
			"Basic with a good assertion",
			vec![("authorization", b"Basic YWxpY2U6eA==".to_vec()), asserted(&says_alice)],
			refused(),
		),
		(
			"an empty Authorization with a good assertion",
			vec![("authorization", vec![]), asserted(&says_alice)],
			refused(),
		),
		(
			"bytes that are not text, with a good assertion",
			vec![("authorization", not_text), asserted(&says_alice)],
			refused(),
		),
		("`bearer` in small letters", vec![("authorization", format!("bearer {alice}").into_bytes())], person()),
		("two spaces after Bearer", vec![("authorization", format!("Bearer  {alice}").into_bytes())], refused()),
		("a tab after Bearer", vec![("authorization", format!("Bearer\t{alice}").into_bytes())], refused()),
		("an assertion with Bearer before it", vec![asserted(&format!("Bearer {says_alice}"))], refused()),
		("a token with padding", vec![bearer(&format!("{alice}=="))], refused()),
		("a token with a fourth part", vec![bearer(&format!("{alice}.x"))], refused()),
		("a token with a space inside", vec![bearer(&alice.replacen('.', ". ", 1))], refused()),
	];
	let wrong = run(&setup, "Headers", cases).await?;
	assert!(wrong.is_empty(), "{wrong:#?}");
	setup.guild.clean().await
}

/// The rule: if both headers are present, they must name the same subject. A request that carries two
/// answers to "who is this" has no single answer, so it must be refused. Guild takes the first of each
/// header and never looks at the rest.
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_header_that_comes_twice_is_refused() -> Outcome {
	let setup = Setup::new().await?;
	let (alice, mallory) = (setup.nyxid.person("alice"), setup.nyxid.person("mallory"));
	let (says_alice, says_mallory) = (setup.assertion("alice", json!({})), setup.assertion("mallory", json!({})));
	let cases = vec![
		("two Authorization headers, Alice first", vec![bearer(&alice), bearer(&mallory)], refused()),
		("two Authorization headers, Mallory first", vec![bearer(&mallory), bearer(&alice)], refused()),
		("two assertions, Alice first", vec![asserted(&says_alice), asserted(&says_mallory)], refused()),
		("two assertions, Mallory first", vec![asserted(&says_mallory), asserted(&says_alice)], refused()),
		(
			"Alice's token, then assertions for Alice and Mallory",
			vec![bearer(&alice), asserted(&says_alice), asserted(&says_mallory)],
			refused(),
		),
		(
			"Alice's token, then assertions for Mallory and Alice",
			vec![bearer(&alice), asserted(&says_mallory), asserted(&says_alice)],
			refused(),
		),
	];
	let wrong = run(&setup, "Repeated headers", cases).await?;
	assert!(wrong.is_empty(), "{wrong:#?}");
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_nyxids_own_key_and_rs256_count() -> Outcome {
	let setup = Setup::new().await?;
	let nyxid = &setup.nyxid;
	let stranger = NyxId::start().await?;
	let claims = NyxId::claims(Some("board"), "alice");
	let (kid, (public_pem, public_jwk)) = (nyxid.key_id(), nyxid.public_key());
	let hmac = |secret: &[u8]| {
		let header = Header { kid: Some(kid.clone()), ..Header::new(Algorithm::HS256) };
		jsonwebtoken::encode(&header, &claims, &EncodingKey::from_secret(secret).unwrap()).unwrap()
	};
	let modulus = URL_SAFE_NO_PAD.decode(public_jwk["n"].as_str().unwrap())?;
	let (_, strangers_jwk) = stranger.public_key();
	// The stranger signs, names NyxID's key id, and brings its own key along in the header.
	let brought =
		stranger.sign_under(&json!({ "alg": "RS256", "typ": "JWT", "kid": kid, "jwk": strangers_jwk }), &claims);
	let fetched = stranger.sign_under(
		&json!({ "alg": "RS256", "kid": stranger.key_id(), "jku": format!("{}/.well-known/jwks.json", stranger.url) }),
		&claims,
	);
	let own = |header: Value| nyxid.sign_under(&header, &claims);
	let cases = vec![
		("HS256 with the public key's PEM as the secret", vec![bearer(&hmac(&public_pem))], refused()),
		("HS256 with the public key's modulus as the secret", vec![bearer(&hmac(&modulus))], refused()),
		(
			"HS256 with the public JWK's text as the secret",
			vec![bearer(&hmac(public_jwk.to_string().as_bytes()))],
			refused(),
		),
		("a stranger's key inside the header", vec![bearer(&brought)], refused()),
		("a stranger's key behind an address in the header", vec![bearer(&fetched)], refused()),
		("NyxID's key with RS384", vec![bearer(&nyxid.sign_with(Algorithm::RS384, &claims))], refused()),
		("NyxID's key with RS512", vec![bearer(&nyxid.sign_with(Algorithm::RS512, &claims))], refused()),
		("NyxID's key with PS256", vec![bearer(&nyxid.sign_with(Algorithm::PS256, &claims))], refused()),
		("NyxID's key, RS256, no key id", vec![bearer(&own(json!({ "alg": "RS256", "typ": "JWT" })))], refused()),
		(
			"NyxID's key, RS256, another key id",
			vec![bearer(&own(json!({ "alg": "RS256", "kid": "other" })))],
			refused(),
		),
		("NyxID's key, `rs256` in small letters", vec![bearer(&own(json!({ "alg": "rs256", "kid": kid })))], refused()),
		("NyxID's key, RS256, key id as a number", vec![bearer(&own(json!({ "alg": "RS256", "kid": 7 })))], refused()),
		(
			"NyxID's key, RS256, a type that NyxID does not give its tokens",
			vec![bearer(&own(json!({ "alg": "RS256", "kid": kid, "typ": "at+jwt" })))],
			refused(),
		),
	];
	let wrong = run(&setup, "Algorithm and key id", cases).await?;
	assert!(wrong.is_empty(), "{wrong:#?}");
	setup.guild.clean().await
}

/// NyxID's own key signs these, so only NyxID could send them. Each must be refused or be harmless.
#[tokio::test(flavor = "multi_thread")]
async fn claims_of_unexpected_types_are_refused() -> Outcome {
	let setup = Setup::new().await?;
	let board = |changes: Value| vec![bearer(&setup.access(Some("board"), "alice", changes))];
	let says = |changes: Value| vec![asserted(&setup.assertion("alice", changes))];
	let assertion_only = ((200, String::new()), (403, "person_required".to_owned()));
	let cases = vec![
		("expiry as text", board(json!({ "exp": (now() + 900).to_string() })), refused()),
		("expiry with a fraction", board(json!({ "exp": now() as f64 + 900.5 })), refused()),
		("a negative expiry", board(json!({ "exp": -1 })), refused()),
		("an expiry beyond any date", board(json!({ "exp": 9_000_000_000_000_000_000u64 })), person()),
		("subject as a number", board(json!({ "sub": 7 })), refused()),
		("an empty subject", board(json!({ "sub": "" })), refused()),
		("subject as a list", board(json!({ "sub": ["alice"] })), refused()),
		(
			"audience as a list with Guild's in it",
			board(json!({ "aud": [nyxid::AUDIENCE, "https://other.test"] })),
			person(),
		),
		("audience as a list without Guild's", board(json!({ "aud": ["https://other.test"] })), refused()),
		// Harmless. Only NyxID can sign it, and the list holds the right issuer.
		("issuer as a list with NyxID in it", board(json!({ "iss": [nyxid::ISSUER] })), person()),
		("issuer as a list without NyxID", board(json!({ "iss": ["https://other.test"] })), refused()),
		("token type `Access`", board(json!({ "token_type": "Access" })), refused()),
		("no token type", board(json!({ "token_type": "<absent>" })), refused()),
		("client as a list", board(json!({ "client_id": ["board"] })), refused()),
		("`sa` as the text true", board(json!({ "sa": "true" })), refused()),
		("`sa` as 1", board(json!({ "sa": 1 })), refused()),
		("`delegated` as the text true", board(json!({ "delegated": "true" })), refused()),
		("`delegated` as 1", board(json!({ "delegated": 1 })), refused()),
		("`relay` as the text true", board(json!({ "relay": "true" })), refused()),
		("`act` as false", board(json!({ "act": false })), subject_only()),
		("`act` as an empty object", board(json!({ "act": {} })), subject_only()),
		("`act` as null, which means none", board(json!({ "act": null })), person()),
		("`delegated` as false", board(json!({ "delegated": false })), person()),
		("an assertion with the service id as a list", says(json!({ "nyx_service_id": [nyxid::SERVICE] })), refused()),
		("an assertion without a subject", says(json!({ "sub": "<absent>" })), refused()),
		("an assertion with an empty subject", says(json!({ "sub": "" })), refused()),
		("an assertion with a negative expiry", says(json!({ "exp": -1 })), refused()),
		("an assertion with expiry as text", says(json!({ "exp": (now() + 60).to_string() })), refused()),
		("an assertion without an expiry", says(json!({ "exp": "<absent>" })), refused()),
		("a good assertion", says(json!({})), assertion_only),
	];
	let wrong = run(&setup, "Claims", cases).await?;
	assert!(wrong.is_empty(), "{wrong:#?}");
	setup.guild.clean().await
}

/// The rules: a token counts "never past its own expiry", and nothing is remembered past it. Not even in the second
/// that it names.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_never_counts_past_its_expiry() -> Outcome {
	let setup = Setup::new().await?;
	let board = |changes: Value| vec![bearer(&setup.access(Some("board"), "alice", changes))];
	let says = |changes: Value| vec![asserted(&setup.assertion("alice", changes))];
	let cases = vec![
		("a token that expired 3 s ago", board(json!({ "exp": now() - 3 })), refused()),
		("a token that expired 7 s ago", board(json!({ "exp": now() - 7 })), refused()),
		("an assertion that expired 3 s ago", says(json!({ "exp": now() - 3 })), refused()),
		("an assertion that expired 7 s ago", says(json!({ "exp": now() - 7 })), refused()),
		("an assertion with a minute to live", says(json!({ "exp": now() + 60 })), subject_only()),
	];
	let wrong = run(&setup, "Expiry", cases).await?;
	// No question to NyxID stands between an assertion and its expiry, so this is the whole check. Guild decides after
	// a request was sent, and the answer can take much longer.
	let expires = now() + 4;
	let short = vec![asserted(&setup.assertion("alice", json!({ "exp": expires })))];
	let mut last_yes = None;
	loop {
		let sent = jiff::Timestamp::now().as_millisecond() - expires * 1000;
		if sent > 10_000 {
			break;
		}
		if setup.send(0, false, &short).await?.0 == 200 {
			last_yes = Some(sent);
		}
		tokio::time::sleep(Duration::from_millis(250)).await;
	}
	println!("  the last request that an assertion was accepted for was sent {last_yes:?} ms after its expiry");
	assert!(wrong.is_empty() && last_yes.is_none_or(|sent| sent < 0), "{wrong:#?}, {last_yes:?} ms after its expiry");
	setup.guild.clean().await
}

/// No rule in the specification names `nbf`. A token that says it does not count yet is accepted.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_does_not_count_before_its_start() -> Outcome {
	let setup = Setup::new().await?;
	let board = |changes: Value| vec![bearer(&setup.access(Some("board"), "alice", changes))];
	let says = |changes: Value| vec![asserted(&setup.assertion("alice", changes))];
	let cases = vec![
		("a token that starts to count in an hour", board(json!({ "nbf": now() + 3600 })), refused()),
		("an assertion that starts to count in an hour", says(json!({ "nbf": now() + 3600 })), refused()),
	];
	let wrong = run(&setup, "Start", cases).await?;
	assert!(wrong.is_empty(), "{wrong:#?}");
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn what_nyxid_answers_wrongly_or_not_at_all_is_never_a_yes() -> Outcome {
	let setup = Setup::new().await?;
	let unavailable = || ((503, "identity_unavailable".to_owned()), (503, "identity_unavailable".to_owned()));
	let fresh = || vec![bearer(&setup.nyxid.person("alice"))];
	let answers = [
		("status 500", 500, r#"{"error":"server_error"}"#, unavailable()),
		("status 401, as for a wrong client secret", 401, r#"{"error":"invalid_client"}"#, unavailable()),
		("status 429", 429, r#"{"active":true,"sub":"alice","token_type":"access"}"#, unavailable()),
		("status 201 with a yes", 201, r#"{"active":true,"sub":"alice","token_type":"access"}"#, unavailable()),
		("status 200 with text that is not JSON", 200, "yes", unavailable()),
		("a yes as text", 200, r#"{"active":"true","sub":"alice","token_type":"access"}"#, unavailable()),
		(
			"roles as text",
			200,
			r#"{"active":true,"sub":"alice","token_type":"access","roles":"guild-operator"}"#,
			unavailable(),
		),
		("a yes about someone else", 200, r#"{"active":true,"sub":"mallory","token_type":"access"}"#, refused()),
		("a yes that names nobody", 200, r#"{"active":true,"token_type":"access"}"#, refused()),
		("a yes without a token type", 200, r#"{"active":true,"sub":"alice"}"#, refused()),
		("a yes about a refresh token", 200, r#"{"active":true,"sub":"alice","token_type":"refresh"}"#, refused()),
		("a no with a subject", 200, r#"{"active":false,"sub":"alice","token_type":"access"}"#, refused()),
		("a plain yes", 200, r#"{"active":true,"sub":"alice","token_type":"access"}"#, person()),
	];
	let mut wrong = vec![];
	println!("\nAnswers of NyxID");
	for (what, status, body, expected) in answers {
		setup.nyxid.answer_instead(Some((status, body)));
		let got = setup.both(&fresh()).await?;
		let mark = if got == expected { "as the rules ask" } else { "DIFFERS" };
		println!("  {what}: read {:?}, write {:?}. {mark}", got.0, got.1);
		if got != expected {
			wrong.push(format!("{what}: got {got:?}, the rules ask for {expected:?}"));
		}
	}
	// A no counts against its token alone, whatever NyxID said.
	setup.nyxid.answer_instead(Some((200, r#"{"active":true,"sub":"mallory","token_type":"access"}"#)));
	let token = fresh();
	assert_eq!(setup.send(0, false, &token).await?.0, 401);
	setup.nyxid.answer_instead(None);
	assert_eq!(setup.send(0, false, &token).await?.0, 401, "NyxID was asked again");
	assert_eq!(setup.send(0, false, &fresh()).await?.0, 200);

	// An answer that takes longer than 5 s is no answer.
	setup.nyxid.slow(Duration::from_secs(7));
	let started = Instant::now();
	let late = setup.both(&fresh()).await?;
	let took = started.elapsed().as_secs_f64();
	println!("  an answer after 7 s: read {:?}, write {:?}, both together after {took:.1} s", late.0, late.1);
	setup.nyxid.slow(Duration::ZERO);
	assert_eq!(late, unavailable());
	assert!(took < 11.5, "{took}");
	assert!(wrong.is_empty(), "{wrong:#?}");
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_questions_and_remembered_answers_never_cross_tokens_or_users() -> Outcome {
	let setup = Setup::new().await?;
	let nyxid = &setup.nyxid;
	nyxid.slow(Duration::from_millis(600));

	// Many requests with one new token share one question on a replica.
	let token = nyxid.access_for("runner", "alice");
	let before = nyxid.questions();
	let mut reads = JoinSet::new();
	for _ in 0..40 {
		let (url, workspace, token) = (setup.guild.replicas[0].url.clone(), setup.workspace.clone(), token.clone());
		reads.spawn(async move {
			let request = reqwest::Client::new().get(format!("{url}/v1/workspaces/{workspace}")).bearer_auth(token);
			request.send().await.map(|response| response.status().as_u16())
		});
	}
	let statuses: Vec<u16> = reads.join_all().await.into_iter().collect::<Result<_, _>>()?;
	let asked = nyxid.questions() - before;
	println!("\n40 reads at once with one new token: {asked} question(s) to NyxID");
	assert!(statuses.iter().all(|status| *status == 200) && asked <= 2, "{statuses:?}, {asked} questions");

	// Alice and Mallory at the same moment, with and without Valkey: each gets her own answer.
	for (replica, cut) in [(0, false), (1, true)] {
		setup.line.set(!cut);
		tokio::time::sleep(Duration::from_millis(if cut { 1500 } else { 0 })).await;
		let mut reads = JoinSet::new();
		for n in 0..40 {
			let subject = if n % 2 == 0 { "alice" } else { "mallory" };
			let token = nyxid.access_for(if n % 4 < 2 { "runner" } else { "board" }, subject);
			let (url, workspace) = (setup.guild.replicas[replica].url.clone(), setup.workspace.clone());
			reads.spawn(async move {
				let request = reqwest::Client::new().get(format!("{url}/v1/workspaces/{workspace}")).bearer_auth(token);
				request.send().await.map(|response| (subject, response.status().as_u16()))
			});
		}
		let answers: Vec<(&str, u16)> = reads.join_all().await.into_iter().collect::<Result<_, _>>()?;
		let right = answers.iter().all(|(subject, status)| *status == if *subject == "alice" { 200 } else { 404 });
		println!("Alice and Mallory at once, Valkey cut off: {cut}. Each got her own answer: {right}");
		assert!(right, "{answers:?}");
	}
	setup.line.set(true);
	nyxid.slow(Duration::ZERO);

	// A second token of Alice does not ride on what is remembered about her first.
	let (first, second) = (nyxid.access_for("runner", "alice"), nyxid.access_for("runner", "alice"));
	nyxid.revoke_token(&second);
	assert_eq!(setup.send(0, false, &vec![bearer(&first)]).await?.0, 200);
	assert_eq!(setup.send(0, false, &vec![bearer(&second)]).await?.0, 401, "a withdrawn token rode on another one");
	assert_eq!(setup.send(0, false, &vec![bearer(&first)]).await?.0, 200);

	// What is remembered about an operator makes no other token one.
	nyxid.make_operator("root");
	let clear = async |token: &str| -> Outcome<u16> {
		let request = reqwest::Client::new().post(format!("{}/v1/admin/identity-clears", setup.guild.replicas[0].url));
		let request = request.bearer_auth(token).header("content-type", "application/json");
		let request = request.header("idempotency-key", random()).body(r#"{ "type": "user", "id": "nobody" }"#);
		Ok(request.send().await?.status().as_u16())
	};
	let (roots_board, roots_runner) = (nyxid.person("root"), nyxid.access_for("runner", "root"));
	for token in [&roots_board, &roots_runner] {
		assert_eq!(setup.send(0, false, &vec![bearer(token)]).await?.0, 404);
	}
	let delegated = setup.access(Some("board"), "root", json!({ "delegated": true }));
	let answers = (clear(&roots_board).await?, clear(&roots_runner).await?, clear(&delegated).await?);
	println!("clearIdentity by an operator's board token, runner token and delegated token: {answers:?}");
	assert_eq!(answers, (204, 403, 403));
	assert_eq!(clear(&nyxid.person("alice")).await?, 403);
	setup.guild.clean().await
}
