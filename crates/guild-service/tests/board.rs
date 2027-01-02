//! Signing in on the web board. NyxID is a stand-in here, the browser is a few headers, and the rest is real.

mod support;

use std::time::Duration;

use futures_util::future::join_all;
use guild_client::contract::{erasure::*, ids::*, org::*};
use mongodb::bson::{Document, doc};
use reqwest::{Method, Response, StatusCode, Url, redirect::Policy};
use serde_json::{Value, json};
use support::{nyxid::NyxId, *};

const ORIGIN: &str = "https://guild.test";

struct Setup {
	nyxid: NyxId,
	guild: Guild,
	http: reqwest::Client,
	files: std::path::PathBuf,
}

/// What a browser keeps after a sign-in.
struct Browser<'a> {
	setup: &'a Setup,
	cookie: String,
}

fn location(response: &Response) -> &str {
	response.headers()["location"].to_str().unwrap()
}

/// The cookies that an answer sets, by name, with everything that follows.
fn cookies(response: &Response) -> Vec<(String, String)> {
	let all = response.headers().get_all("set-cookie").iter().map(|value| value.to_str().unwrap());
	all.map(|text| text.split_once('=').unwrap()).map(|(name, rest)| (name.into(), rest.into())).collect()
}

impl Setup {
	async fn new(replicas: usize) -> Outcome<Self> {
		let nyxid = NyxId::start().await?;
		let files = std::env::temp_dir().join(format!("guild-board-{}", random()));
		std::fs::create_dir_all(files.join("assets"))?;
		std::fs::write(files.join("index.html"), "<!doctype html><title>Board</title>")?;
		std::fs::write(files.join("assets/a-1.js"), "'plain'")?;
		std::fs::write(files.join("assets/a-1.js.br"), "packed")?;
		let mut guild = Guild::serve(&nyxid).await?;
		guild.settings.extend([
			("GUILD_BOARD_URL", ORIGIN.to_owned()),
			("GUILD_BOARD_CLIENT_ID", "board".into()),
			("GUILD_BOARD_FILES", files.to_str().unwrap().into()),
		]);
		for _ in 0..replicas {
			guild.add().await?;
		}
		let http = reqwest::Client::builder().redirect(Policy::none()).build()?;
		Ok(Self { nyxid, guild, http, files })
	}

	async fn get(&self, path: &str, headers: &[(&str, &str)]) -> Outcome<Response> {
		let request = self.http.get(format!("{}{path}", self.guild.url));
		Ok(headers.iter().fold(request, |request, (name, value)| request.header(*name, *value)).send().await?)
	}

	/// Goes to NyxID. Returns its address and the cookie that waits for the way back.
	async fn leave(&self, return_to: &str) -> Outcome<(Url, String)> {
		let response = self.get(&format!("/auth/sign-in?return_to={return_to}"), &[]).await?;
		assert_eq!(response.status(), StatusCode::SEE_OTHER);
		let [(name, rest)] = &cookies(&response)[..] else { return Err("it sets another number of cookies".into()) };
		assert!(rest.ends_with("; Path=/; Max-Age=600; Secure; HttpOnly; SameSite=Lax"), "{rest}");
		let value = rest.split(';').next().unwrap();
		Ok((Url::parse(location(&response))?, format!("{name}={value}")))
	}

	async fn come_back(&self, cookie: &str, fields: &[(&str, &str)]) -> Outcome<Response> {
		let fields = serde_urlencoded::to_string(fields)?;
		self.get(&format!("/auth/callback?{fields}"), &[("cookie", cookie), ("sec-fetch-site", "cross-site")]).await
	}

	async fn sign_in(&self, subject: &str) -> Outcome<Browser<'_>> {
		let (address, cookie) = self.leave("/w/one").await?;
		let code = self.nyxid.approve(&address, subject);
		let response = self.come_back(&cookie, &[("code", &code), ("state", &state(&address))]).await?;
		assert_eq!((response.status(), location(&response)), (StatusCode::SEE_OTHER, "/w/one"));
		let set = cookies(&response);
		assert_eq!((&*set[0].0, &*set[1].0), ("__Host-guild_session", "__Host-guild_sign_in"));
		assert!(set[0].1.ends_with("; Path=/; Max-Age=2592000; Secure; HttpOnly; SameSite=Strict"), "{set:?}");
		assert!(set[1].1.starts_with("; Path=/; Max-Age=0"), "{set:?}");
		let value = set[0].1.split(';').next().unwrap();
		assert_eq!(value.len(), 43);
		Ok(Browser { setup: self, cookie: format!("{}={value}", set[0].0) })
	}

	async fn done(self) -> Outcome {
		std::fs::remove_dir_all(&self.files)?;
		self.guild.clean().await
	}
}

fn state(address: &Url) -> String {
	address.query_pairs().find(|(name, _)| name == "state").unwrap().1.into_owned()
}

impl Browser<'_> {
	async fn send(&self, method: Method, path: &str, headers: &[(&str, &str)]) -> Outcome<(StatusCode, Value)> {
		let mut request = self.setup.http.request(method.clone(), format!("{}{path}", self.setup.guild.url));
		if method == Method::POST {
			let key = format!("T{}", &random().to_uppercase()[..8]);
			let wanted = json!({ "owner": { "type": "person", "id": "alice" }, "name": "Home", "key_prefix": key });
			request = request.header("content-type", "application/json").body(wanted.to_string());
			request = request.header("idempotency-key", random());
		}
		request = request.header("cookie", &self.cookie);
		let response =
			headers.iter().fold(request, |request, (name, value)| request.header(*name, *value)).send().await?;
		let status = response.status();
		Ok((status, serde_json::from_slice(&response.bytes().await?).unwrap_or_default()))
	}

	async fn me(&self) -> Outcome<(StatusCode, Value)> {
		self.send(Method::GET, "/v1/me", &[("sec-fetch-site", "same-origin")]).await
	}

	async fn status(&self) -> Outcome<u16> {
		Ok(self.me().await?.0.as_u16())
	}

	async fn sign_out(&self) -> Outcome<StatusCode> {
		Ok(self.send(Method::POST, "/auth/sign-out", &[("origin", ORIGIN)]).await?.0)
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopping_replica_leaves_a_late_sign_in_for_the_next_replica() -> Outcome {
	let setup = Setup::new(2).await?;
	let (address, cookie) = setup.leave("/").await?;
	let code = setup.nyxid.approve(&address, "owner");
	let state = state(&address);
	let fields = [("code", code.as_str()), ("state", state.as_str())];
	let first = &setup.guild.replicas[0];
	first.stop().await?;
	tokio::time::sleep(Duration::from_secs(11)).await;
	let answer = setup.http.get(format!("{}/auth/callback", first.url)).query(&fields).header("cookie", &cookie);
	let answer = answer.send().await?;
	assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
	assert!(answer.headers().contains_key("retry-after"));
	assert_eq!(location(&setup.come_back(&cookie, &fields).await?), "/");
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_signs_in_works_and_signs_out() -> Outcome {
	let setup = Setup::new(2).await?;
	let (address, _) = setup.leave("/").await?;
	let scope = address.query_pairs().find(|(name, _)| name == "scope").map(|(_, scope)| scope.into_owned());
	assert_eq!(scope.as_deref(), Some("openid profile org_memberships:read"));
	setup.nyxid.allow_roles(true);
	setup.nyxid.set_role("org-north", "alice", Some("admin"));
	let alice = setup.sign_in("alice").await?;
	let mine = alice.send(Method::GET, "/v1/me/workspaces", &[]).await?;
	let north = json!([{ "id": "org-north", "name": "The org-north", "role": "admin" }]);
	assert_eq!((mine.0, &mine.1["organizations"]), (StatusCode::OK, &north));
	for _ in 0..2 {
		let (status, me) = alice.me().await?;
		assert_eq!((status, &me["subject"], &me["person_present"]), (StatusCode::OK, &json!("alice"), &json!(true)));
		let session = alice.send(Method::GET, "/auth/session", &[]).await?;
		assert_eq!(session, (StatusCode::OK, json!({ "name": "Alice" })));
	}

	// Only a page of the board can change something.
	let create = async |headers: &[(&str, &str)]| -> Outcome<(u16, Value)> {
		let (status, body) = alice.send(Method::POST, "/v1/workspaces", headers).await?;
		Ok((status.as_u16(), body["code"].clone()))
	};
	let forbidden = (403, json!("forbidden"));
	assert_eq!(create(&[]).await?, forbidden);
	assert_eq!(create(&[("origin", "https://other.test")]).await?, forbidden);
	assert_eq!(create(&[("origin", ORIGIN), ("sec-fetch-site", "same-site")]).await?, forbidden);
	assert_eq!(create(&[("origin", ORIGIN), ("sec-fetch-site", "same-origin")]).await?.0, 201);
	assert_eq!(alice.send(Method::GET, "/v1/me", &[("sec-fetch-site", "same-site")]).await?.0, StatusCode::FORBIDDEN);
	assert_eq!(alice.send(Method::POST, "/auth/sign-out", &[]).await?.0, StatusCode::FORBIDDEN);
	let me = alice.me().await?.1;
	assert_eq!(me["memberships"].as_array().unwrap().len(), 1);
	let members = format!("/v1/workspaces/{}/members", me["memberships"][0]["workspace_id"].as_str().unwrap());
	assert_eq!(alice.send(Method::GET, &members, &[]).await?.1["items"][0]["display_name"], "Alice");

	// A token in the request counts instead of the cookie.
	let bob = format!("Bearer {}", setup.nyxid.person("bob"));
	assert_eq!(alice.send(Method::GET, "/v1/me", &[("authorization", &bob)]).await?.1["subject"], "bob");

	// The database holds neither the cookie nor a token.
	let refresh = setup.nyxid.refresh_tokens();
	assert_eq!(refresh.len(), 1);
	let mut stored = setup.guild.data().await?.collection::<Document>("board_sessions").find(doc! {}).await?;
	assert!(stored.advance().await?);
	let text = format!("{:?}", stored.deserialize_current()?);
	assert!(text.contains("alice"));
	let access = setup.nyxid.access_tokens();
	assert_eq!(access.len(), 1);
	// Every token of this key begins in the same way. A few letters would be too short, because sealed text
	// is random letters and holds each short word now and then.
	let start = access[0].split('.').next().unwrap();
	assert!(start.len() > 20, "too short to search for");
	let holds = |secret: &str| text.contains(secret);
	assert!(!holds(alice.cookie.split_once('=').unwrap().1), "the database holds the cookie");
	assert!(!holds(&refresh[0]), "the database holds the refresh token");
	assert!(!holds(&access[0]), "the database holds the access token");
	assert!(!holds(start), "the database holds the start of a token");
	assert!(!holds("Alice"), "the database holds the person's name");

	let other = setup.sign_in("alice").await?;
	assert_eq!(alice.sign_out().await?, StatusCode::NO_CONTENT);
	for _ in 0..2 {
		assert_eq!((alice.status().await?, other.status().await?), (401, 200));
		assert_eq!(alice.send(Method::GET, "/auth/session", &[]).await?.0, StatusCode::UNAUTHORIZED);
	}
	let left = setup.nyxid.refresh_tokens();
	assert!(left.len() == 1 && left != refresh, "NyxID still takes the refresh token of the ended session");
	assert_eq!(alice.sign_out().await?, StatusCode::NO_CONTENT);
	assert_eq!((setup.guild.logged("refresh-"), setup.guild.logged(start)), (0, 0), "a log holds a token");
	setup.done().await
}

/// The board's own app moves to the new name of NyxID, and the other apps are still at the old one.
#[tokio::test(flavor = "multi_thread")]
async fn people_sign_in_under_each_name_of_nyxid() -> Outcome {
	let mut setup = Setup::new(1).await?;
	let before = setup.sign_in("alice").await?;
	assert_eq!(before.send(Method::POST, "/v1/workspaces", &[("origin", ORIGIN)]).await?.0, StatusCode::CREATED);
	let cookie = before.cookie.clone();

	// Guild has to know the new name before the app moves.
	let new = "https://new.nyxid.test";
	setup.nyxid.move_to(new);
	let (address, waits) = setup.leave("/w/one").await?;
	let code = setup.nyxid.approve(&address, "alice");
	let refused = setup.come_back(&waits, &[("code", &code), ("state", &state(&address))]).await?;
	assert!(cookies(&refused).iter().all(|(name, _)| name != "__Host-guild_session"), "{refused:?}");

	setup.guild.settings.push(("GUILD_NYXID_ISSUER", format!("{},{new}", support::nyxid::ISSUER)));
	setup.guild.settings.push(("GUILD_NYXID_AUDIENCE", String::new()));
	setup.guild.add().await?;
	setup.guild.url = setup.guild.replicas[1].url.clone();
	let after = setup.sign_in("alice").await?;
	let me = after.me().await?.1;
	assert_eq!((&me["subject"], me["memberships"].as_array().unwrap().len()), (&json!("alice"), 1));
	// The session from before goes on.
	assert_eq!(Browser { setup: &setup, cookie }.me().await?.1, me);
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_counts_only_in_the_browser_that_began_it() -> Outcome {
	let setup = Setup::new(1).await?;
	let problem = async |cookie: &str, fields: &[(&str, &str)]| -> Outcome<String> {
		let response = setup.come_back(cookie, fields).await?;
		assert!(cookies(&response).iter().all(|(name, _)| name != "__Host-guild_session"));
		Ok(location(&response).to_owned())
	};
	let (address, cookie) = setup.leave("/w/one").await?;
	let (state, code) = (state(&address), setup.nyxid.approve(&address, "mallory"));
	let (_, victim) = setup.leave("/w/one").await?;
	let expired = "/sign-in?problem=expired&return_to=";
	assert_eq!(problem(&victim, &[("code", &code), ("state", &state)]).await?, format!("{expired}%2Fw%2Fone"));
	assert_eq!(problem("", &[("code", &code), ("state", &state)]).await?, format!("{expired}%2F"));
	assert_eq!(problem(&cookie, &[("code", &code)]).await?, format!("{expired}%2Fw%2Fone"));
	assert_eq!(problem(&cookie, &[("code", "unknown"), ("state", &state)]).await?, format!("{expired}%2Fw%2Fone"));
	let canceled = [("error", "access_denied"), ("state", &*state)];
	assert_eq!(problem(&cookie, &canceled).await?, "/sign-in?problem=canceled&return_to=%2Fw%2Fone");
	setup.nyxid.silence(true);
	let good = [("code", &*code), ("state", &*state)];
	assert_eq!(problem(&cookie, &good).await?, "/sign-in?problem=unavailable&return_to=%2Fw%2Fone");
	setup.nyxid.silence(false);
	setup.nyxid.revoke("mallory");
	assert_eq!(problem(&cookie, &good).await?, "/sign-in?problem=refused&return_to=%2Fw%2Fone");
	// The code was used.
	setup.nyxid.allow("mallory");
	assert_eq!(problem(&cookie, &good).await?, format!("{expired}%2Fw%2Fone"));
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_goes_on_after_its_access_token() -> Outcome {
	let setup = Setup::new(2).await?;
	// Little enough that the next request replaces it.
	setup.nyxid.access_lives(10);
	let alice = setup.sign_in("alice").await?;
	setup.nyxid.access_lives(900);
	setup.nyxid.slow(Duration::from_millis(300));
	let all = join_all((0..20).map(|_| alice.status())).await.into_iter().collect::<Outcome<Vec<_>>>()?;
	assert_eq!(all, [200; 20]);
	assert_eq!(setup.nyxid.renewals(), 1, "two requests replaced the same tokens");
	setup.nyxid.slow(Duration::ZERO);

	// While NyxID is away, nobody is signed out.
	setup.nyxid.access_lives(10);
	let bob = setup.sign_in("bob").await?;
	setup.nyxid.silence(true);
	tokio::time::sleep(Duration::from_secs(11)).await;
	let (status, body) = bob.me().await?;
	assert_eq!((status.as_u16(), &body["code"]), (503, &json!("identity_unavailable")));
	setup.nyxid.silence(false);
	setup.nyxid.access_lives(10);
	// For a second after NyxID was away, a replica does not ask for its keys again.
	until("bob is signed in again", 20, async || Ok((bob.status().await? == 200).then_some(()))).await?;

	// When NyxID ends the sign-in, it is over here too.
	setup.nyxid.forget_refresh_tokens();
	assert_eq!([bob.status().await?, bob.status().await?], [401, 401]);
	assert_eq!(alice.status().await?, 200);
	setup.done().await
}

/// An ID token can come with new tokens. Only if it names another person, it ends the session.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_never_turns_into_another_person() -> Outcome {
	let setup = Setup::new(1).await?;
	setup.nyxid.access_lives(10);
	let (alice, bob) = (setup.sign_in("alice").await?, setup.sign_in("bob").await?);
	setup.nyxid.access_lives(900);
	setup.nyxid.renews_with(json!({ "iss": "https://unknown.test" }));
	assert_eq!(alice.me().await?.1["subject"], "alice");
	setup.nyxid.renews_with(json!({ "sub": "mallory" }));
	assert_eq!([bob.status().await?, bob.status().await?, alice.status().await?], [401, 401, 200]);
	assert_eq!((setup.nyxid.renewals(), setup.nyxid.refresh_tokens().len()), (2, 1), "only hers still counts");
	assert_eq!(setup.guild.logged("NyxID gave new tokens of another person"), 1);
	setup.done().await
}

/// The access token says whose the new tokens are, also if no ID token comes or if it names the right person.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_ends_with_tokens_of_another_person() -> Outcome {
	let setup = Setup::new(1).await?;
	setup.nyxid.access_lives(10);
	let (alice, bob) = (setup.sign_in("alice").await?, setup.sign_in("bob").await?);
	setup.nyxid.access_lives(900);
	setup.nyxid.renews_for("mallory");
	assert_eq!([alice.status().await?, alice.status().await?], [401, 401]);
	setup.nyxid.renews_with(json!({ "sub": "bob" }));
	assert_eq!([bob.status().await?, bob.status().await?], [401, 401]);
	assert_eq!((setup.nyxid.renewals(), setup.nyxid.refresh_tokens().len()), (2, 0), "a refresh token still counts");
	assert_eq!(setup.guild.logged("NyxID gave new tokens of another person"), 2);
	setup.done().await
}

/// New tokens are stored before their ID token is checked. A request in between meets them.
#[tokio::test(flavor = "multi_thread")]
async fn no_request_goes_on_with_tokens_that_are_not_checked_yet() -> Outcome {
	let setup = Setup::new(1).await?;
	setup.nyxid.access_lives(25);
	let alice = setup.sign_in("alice").await?;
	setup.nyxid.access_lives(900);
	let sessions = setup.guild.data().await?.collection::<Document>("board_sessions");
	let expires = async || -> Outcome<Value> {
		let session = sessions.find_one(doc! {}).await?.ok_or("there is no session")?;
		Ok(serde_json::from_str::<Value>(session.get_str("b")?)?["access_expires_ms"].clone())
	};
	let before = expires().await?;
	setup.nyxid.renews_for("mallory");
	setup.nyxid.renews_with(json!({}));
	setup.nyxid.renews_with_new_key().await?;
	// Guild asks for the keys again only if those it has are older than 5 seconds.
	tokio::time::sleep(Duration::from_secs(6)).await;
	setup.nyxid.hold_keys(true);
	let checked = std::cell::Cell::new(false);
	let (first, second) = tokio::join!(
		async {
			let answer = alice.me().await;
			checked.set(true);
			answer
		},
		async {
			until("the new tokens are stored", 5, async || Ok((expires().await? != before).then_some(()))).await?;
			let answer = alice.me().await?;
			assert!(!checked.get(), "the first request did not wait for the keys");
			setup.nyxid.hold_keys(false);
			Outcome::Ok(answer)
		}
	);
	for (status, body) in [first?, second?] {
		assert_eq!((status.as_u16(), &body["code"]), (401, &json!("unauthenticated")), "{body}");
	}
	assert_eq!((setup.nyxid.renewals(), setup.nyxid.refresh_tokens().len()), (1, 0), "a refresh token still counts");
	assert_eq!(setup.guild.logged("NyxID gave new tokens of another person"), 1);
	setup.done().await
}

/// More sessions need new tokens at once than a replica has places for.
#[tokio::test(flavor = "multi_thread")]
async fn a_crowd_of_sessions_signs_nobody_out() -> Outcome {
	let setup = Setup::new(1).await?;
	let people: Vec<_> = (0..40).map(|n| format!("guest-{n}")).collect();
	setup.nyxid.access_lives(10);
	let all = few_at_a_time(people.iter().map(|name| setup.sign_in(name))).await?;
	setup.nyxid.access_lives(900);
	tokio::time::sleep(Duration::from_secs(11)).await;
	setup.nyxid.slow(Duration::from_secs(3));
	let mut crowded = 0;
	for answer in join_all(all.iter().map(|one| one.me())).await {
		let (status, body) = answer?;
		if status == StatusCode::SERVICE_UNAVAILABLE {
			assert_eq!(
				(&body["code"], &body["detail"]),
				(&json!("identity_unavailable"), &json!("Too many requests wait for NyxID. Try again."),)
			);
			crowded += 1;
		} else {
			assert_eq!(status, StatusCode::OK, "{body}");
		}
	}
	assert!((1..40).contains(&crowded), "{crowded} of 40 found no place");
	setup.nyxid.slow(Duration::ZERO);
	let after = few_at_a_time(all.iter().map(|one| one.status())).await?;
	assert_eq!(after, [200; 40]);
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_out_wins_over_new_tokens_that_are_on_their_way() -> Outcome {
	let setup = Setup::new(2).await?;
	setup.nyxid.access_lives(10);
	let alice = setup.sign_in("alice").await?;
	setup.nyxid.slow(Duration::from_secs(1));
	let (during, signed_out) = tokio::join!(alice.status(), async {
		until("it asks for new tokens", 5, async || Ok((setup.nyxid.renewals() == 1).then_some(()))).await?;
		alice.sign_out().await
	});
	assert_eq!((during?, signed_out?), (401, StatusCode::NO_CONTENT));
	assert_eq!(alice.status().await?, 401);
	assert!(setup.nyxid.refresh_tokens().is_empty(), "the new refresh token still counts");
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_board_serves_its_pages_beside_the_service() -> Outcome {
	let setup = Setup::new(1).await?;
	let html = [("accept", "text/html,*/*")];
	for path in ["/", "/w/wsp_1", "/sign-in"] {
		let page = setup.get(path, &html).await?;
		assert_eq!(page.status(), StatusCode::OK, "{path}");
		let headers = page.headers();
		assert_eq!(headers["content-type"], "text/html; charset=utf-8");
		assert_eq!(headers["cache-control"], "no-cache");
		let policy = headers["content-security-policy"].to_str()?;
		assert!(policy.starts_with("default-src 'none'; script-src 'self';") && !policy.contains("unsafe"), "{policy}");
		assert!(policy.contains("frame-ancestors 'none'"));
		assert_eq!(headers["x-content-type-options"], "nosniff");
		assert!(headers.contains_key("strict-transport-security"));
		assert!(page.text().await?.contains("<title>Board</title>"));
	}
	let script = setup.get("/assets/a-1.js", &[]).await?;
	assert_eq!(script.headers()["cache-control"], "public, max-age=31536000, immutable");
	assert_eq!(script.text().await?, "'plain'");
	let packed = setup.get("/assets/a-1.js", &[("accept-encoding", "gzip, br")]).await?;
	assert_eq!(
		(&packed.headers()["content-encoding"], packed.headers()["content-type"].to_str()?),
		(&"br".parse()?, "text/javascript; charset=utf-8")
	);
	assert_eq!(packed.text().await?, "packed");
	// What a program asks for is no page.
	for (path, headers) in [
		("/v1/nothing", &html[..]),
		("/assets/gone.js", &html),
		("/auth/nothing", &html),
		("/nothing", &[]),
		("/../Cargo.toml", &[]),
	] {
		let answer = setup.get(path, headers).await?;
		assert_eq!(answer.status(), StatusCode::NOT_FOUND, "{path}");
		assert_eq!(answer.headers()["content-type"], "application/problem+json", "{path}");
	}
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_board_starts_only_with_a_client_that_is_for_people() -> Outcome {
	let setup = Setup::new(0).await?;
	let mut guild = Guild::serve(&setup.nyxid).await?;
	guild.settings.extend(setup.guild.settings.iter().filter(|(name, _)| name.starts_with("GUILD_BOARD")).cloned());
	for (name, value) in [
		("GUILD_BOARD_CLIENT_ID", "runner"),
		("GUILD_BOARD_CLIENT_ID", ""),
		("GUILD_BOARD_URL", "http://guild.test"),
		("GUILD_BOARD_URL", "https://guild.test/board"),
		("GUILD_BOARD_FILES", "/nowhere"),
	] {
		guild.settings.push((name, value.into()));
		assert!(guild.add().await.is_err(), "it started with {name}={value}");
		guild.settings.pop();
	}
	// Without an address there is no board.
	guild.settings.push(("GUILD_BOARD_URL", String::new()));
	guild.add().await?;
	for path in ["/", "/auth/sign-in", "/auth/session"] {
		let answer = setup.http.get(format!("{}{path}", guild.url)).header("accept", "text/html").send().await?;
		assert_eq!(answer.status(), StatusCode::NOT_FOUND, "{path}");
	}
	guild.clean().await?;
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_erased_person_is_signed_out_when_they_are_active_nowhere_else() -> Outcome {
	let setup = Setup::new(2).await?;
	setup.nyxid.make_operator("root");
	let [alice, bob, carol] =
		[setup.sign_in("alice").await?, setup.sign_in("bob").await?, setup.sign_in("carol").await?];
	let person = |name: &str| client(&setup.guild.url, &setup.nyxid.person(name));
	let (alices, bobs, root) = (person("alice"), person("bob"), person("root"));
	let new = |name: &str| CreateWorkspace {
		owner: Owner::Person(name.into()),
		name: "Home".into(),
		key_prefix: "HOME".into(),
		organization_access: None,
		questions_to_people: None,
		spend_unit: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let own = alices.create_workspace(&new("alice"), &random()).await?.id;
	let shared = bobs.create_workspace(&new("bob"), &random()).await?.id;
	for name in ["alice", "carol"] {
		let member = PutMember::new(name, Role::Member);
		bobs.put_member(&shared, name, &member).await?;
		bobs.remove_member(&shared, name).await?;
	}
	let erase = async |of: &[(&WorkspaceId, &str, bool)]| -> Outcome {
		let mut ids = vec![];
		for (workspace_id, member, erase_workspace) in of.iter().copied() {
			let (workspace_id, member) = (workspace_id.clone(), member.to_owned());
			let wanted = CreateErasure { workspace_id, member, erase_text: false, erase_workspace, new_owner: None };
			ids.push(root.create_erasure(&wanted, &random()).await?.id);
		}
		for id in ids {
			let done = async || Ok((root.get_erasure(&id).await?.state == ErasureState::Done).then_some(()));
			until("the erasure is done", 200, done).await?;
		}
		Ok(())
	};
	let sessions = async |of: &str| -> Outcome<u64> {
		let data = setup.guild.data().await?;
		Ok(data.collection::<Document>("board_sessions").count_documents(doc! { "i.subject": of }).await?)
	};
	// Alice still has a workspace of her own, and Carol has none.
	erase(&[(&shared, "alice", false), (&shared, "carol", false)]).await?;
	assert_eq!((sessions("alice").await?, sessions("carol").await?), (1, 0));
	assert_eq!((alice.status().await?, carol.status().await?), (200, 401));
	erase(&[(&own, "alice", true)]).await?;
	assert_eq!((sessions("alice").await?, sessions("bob").await?), (0, 1));
	assert_eq!((alice.status().await?, bob.status().await?), (401, 200));
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn nyxid_ends_every_session_of_a_person() -> Outcome {
	let setup = Setup::new(2).await?;
	let [here, there] = [setup.sign_in("alice").await?, setup.sign_in("alice").await?];
	let bob = setup.sign_in("bob").await?;
	let (status, made) = here.send(Method::POST, "/v1/workspaces", &[("origin", ORIGIN)]).await?;
	assert_eq!(status, StatusCode::CREATED);
	let feed = format!("/v1/workspaces/{}/events/stream", made["id"].as_str().ok_or("no id")?);
	let mut stream = setup.get(&feed, &[("cookie", &here.cookie)]).await?;
	assert_eq!(stream.status(), StatusCode::OK);
	let all = async || -> Outcome<[u16; 3]> { Ok([here.status().await?, there.status().await?, bob.status().await?]) };

	// Alice signed out of NyxID in one browser, which says nothing about this one.
	let signed_out = json!({ "user_id": "alice", "session_id": "s-1" });
	assert_eq!(setup.nyxid.tell(&setup.guild.url, "session.revoked", signed_out).await?, StatusCode::NO_CONTENT);
	assert_eq!(all().await?, [200, 200, 200]);

	// NyxID still calls their access tokens active, as it does until they expire.
	let tell = async |id: &str, kind: &str| -> Outcome<StatusCode> {
		setup.nyxid.tell_as(&setup.guild.url, id, kind, json!({ "user_id": "alice" })).await
	};
	assert_eq!(tell("all-of-them", "user.tokens_revoked").await?, StatusCode::NO_CONTENT);
	assert_eq!(all().await?, [401, 401, 200]);
	let over = async {
		while let Some(piece) = stream.chunk().await? {
			assert!(!piece.is_empty());
		}
		Ok::<_, reqwest::Error>(())
	};
	tokio::time::timeout(Duration::from_secs(60), over).await.map_err(|_| "the stream goes on")??;

	// The same event again ends no session that began since.
	let again = setup.sign_in("alice").await?;
	assert_eq!(tell("all-of-them", "user.tokens_revoked").await?, StatusCode::NO_CONTENT);
	assert_eq!(again.status().await?, 200);
	assert_eq!(tell("closed", "user.disabled").await?, StatusCode::NO_CONTENT);
	assert_eq!((again.status().await?, bob.status().await?), (401, 200));
	setup.done().await
}

/// NyxID is asked about each code that a browser brings, and at that moment nobody knows whose browser it is.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_has_room_for_some_sign_ins_that_fail() -> Outcome {
	let mut setup = Setup::new(0).await?;
	setup.guild.settings.push(("GUILD_ADDRESS_POSITION", "1".into()));
	setup.guild.add().await?;
	let (address, cookie) = setup.leave("/").await?;
	let come = async |from: &str, code: &str, state: &str, cookie: &str| -> Outcome<String> {
		let path = format!("/auth/callback?code={code}&state={state}");
		let response = setup.get(&path, &[("cookie", cookie), ("x-forwarded-for", from)]).await?;
		let place = location(&response).to_owned();
		Ok(place.strip_prefix("/sign-in?problem=").and_then(|rest| rest.split('&').next()).unwrap_or(&place).to_owned())
	};
	let [here, there] = ["203.0.113.9", "203.0.113.10"];
	let right = async |from: &str| -> Outcome<String> {
		let (address, cookie) = setup.leave("/").await?;
		come(from, &setup.nyxid.approve(&address, "alice"), &state(&address), &cookie).await
	};
	// Those that count take no room.
	for _ in 0..3 {
		assert_eq!(right(here).await?, "/");
	}
	let started = std::time::Instant::now();
	let state = state(&address);
	let guesses = join_all((0..100).map(|_| come(here, "unknown", &state, &cookie))).await;
	let guesses = guesses.into_iter().collect::<Outcome<Vec<_>>>()?;
	let let_in = guesses.iter().filter(|problem| *problem == "expired").count();
	assert!(setup.guild.room(0, 60, started).await?.contains(&let_in), "{let_in} were let in");
	assert_eq!(guesses.iter().filter(|problem| *problem == "unavailable").count(), 100 - let_in);
	assert_eq!(setup.nyxid.codes_tried(), 3 + let_in, "NyxID is asked about no other one");
	assert_eq!(right(there).await?, "/");
	until("there is room again", 10, async || Ok((right(here).await? == "/").then_some(()))).await?;
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_board_session_can_run_agents() -> Outcome {
	let setup = Setup::new(1).await?;
	let browser = setup.sign_in("alice").await?;
	let mut headers = reqwest::header::HeaderMap::new();
	headers.insert("cookie", browser.cookie.parse()?);
	headers.insert("origin", ORIGIN.parse()?);
	headers.insert("sec-fetch-site", "same-origin".parse()?);
	let http = reqwest::Client::builder().default_headers(headers).build()?;
	let caller = guild_client::Client::new(http, &setup.guild.url, None);
	let connection = personal_runtime(&caller).await?;
	run_agents(&caller, &connection).await?;
	setup.done().await
}
