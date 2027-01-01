//! The keys that seal secrets and stored answers. A stand-in plays the key service, and it can be away,
//! slow, wrong or damaged.

mod support;

use std::{sync::LazyLock, time::Duration};

use aes_gcm::{
	Aes256Gcm, KeyInit,
	aead::{Aead, Payload},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use guild_client::{
	Client,
	contract::{ids::WorkspaceId, org::*, runtime::*, trigger::*},
};
use mongodb::bson::{DateTime, Document, doc};
use serde_json::{Value, json};
use support::{
	kms::{Kms, Mood, key_name},
	nyxid::NyxId,
	*,
};

const DAY_MS: i64 = 86_400_000;
/// The key that all replicas of a test get from their environment.
static MASTER: LazyLock<[u8; 32]> = LazyLock::new(|| {
	let mut key = [0; 32];
	getrandom::fill(&mut key).unwrap();
	key
});

fn now_ms() -> i64 {
	jiff::Timestamp::now().as_millisecond()
}

/// The deployed command. It has no master key unless `settings` adds one.
async fn serve(nyxid: &NyxId, settings: Vec<(&'static str, String)>) -> Outcome<Guild> {
	let mut guild = Guild::serve(nyxid).await?;
	guild.settings.retain(|(name, _)| *name != "GUILD_MASTER_KEYS");
	guild.settings.push(("GUILD_LOG", "info".into()));
	// One person creates workspaces here until every replica has a new key, and that takes some machines longer.
	guild.settings.push(("GUILD_MAX_WORKSPACES_PER_PERSON", "1000".into()));
	guild.settings.extend(settings);
	Ok(guild)
}

fn with_master(mut settings: Vec<(&'static str, String)>) -> Vec<(&'static str, String)> {
	settings.push(("GUILD_MASTER_KEYS", format!("1:{}", STANDARD.encode(*MASTER))));
	settings
}

fn workspace(key: &str) -> CreateWorkspace {
	CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner: Owner::Person("alice".into()),
		name: "Test".into(),
		key_prefix: format!("T{}", &key.to_uppercase()[..8]),
		spend_unit: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	}
}

/// Creates a workspace, or repeats that call and gets the first answer.
async fn create(person: &Client, key: &str) -> Outcome<String> {
	Ok(person.create_workspace(&workspace(key), key).await?.id.to_string())
}

async fn create_runtime(person: &Client) -> Outcome<(String, String)> {
	let delivery = Delivery::Push { url: "https://receiver.invalid/events".into(), max_batch: None };
	let wanted = CreateRuntime { name: "Test".into(), principal: None, visibility: None, delivery, external_id: None };
	let made = person.create_runtime(&wanted, &random()).await?;
	Ok((made.runtime.id.to_string(), made.signing_secret.ok_or("no secret")?.secret))
}

async fn create_hook(person: &Client, workspace: &str) -> Outcome<(String, String)> {
	let template = WorkTemplate {
		title: "Test".into(),
		goal: "Test".into(),
		acceptance_criteria: vec![],
		expected_values: vec![],
		priority: Default::default(),
		labels: vec![],
		department_id: None,
		project_id: None,
		assignee: None,
		blocker_failed: None,
		on_failure: None,
		review: Default::default(),
		resources: vec![],
		limits: Default::default(),
	};
	let wanted = CreateTrigger { name: "Test".into(), source: TriggerSource::Webhook, template };
	let workspace: WorkspaceId = workspace.to_owned().try_into()?;
	let made = person.create_trigger(&workspace, &wanted, &random()).await?;
	Ok((format!("{workspace}/{}", made.trigger.id), made.signing_secret.ok_or("no secret")?.secret))
}

/// Starts replicas at the same moment.
async fn start_together(guild: &mut Guild, count: usize) -> Outcome {
	let started = futures_util::future::try_join_all((0..count).map(|_| guild.launch())).await?;
	for replica in started {
		until("the replica is ready", 25, async || Ok(replica.readiness().await.ok().filter(|(s, _)| *s == 200)))
			.await?;
		guild.join(replica);
	}
	Ok(())
}

async fn data_keys(guild: &Guild, count: usize) -> Outcome<Vec<Value>> {
	until("the data keys are there", 40, async || {
		Ok(Some(guild.all("data_keys").await?).filter(|keys| keys.len() == count))
	})
	.await
}

/// Lets the time pass until this data key is in use.
async fn begin(guild: &Guild, id: &str) -> Outcome {
	guild.edit("data_keys", id, |key| key["starts_ms"] = 1.into()).await
}

async fn values(guild: &Guild) -> Outcome<Vec<String>> {
	let mut all: Vec<String> = vec![];
	for replay in guild.all("replays").await? {
		all.push(replay["sealed_body"].as_str().unwrap().into());
	}
	for holder in [guild.all("runtimes").await?, guild.all("triggers").await?].concat() {
		all.extend(holder["secrets"].as_array().unwrap().iter().map(|s| s["sealed"].as_str().unwrap().to_owned()));
	}
	Ok(all)
}

/// How many values the master key itself sealed.
async fn old_left(guild: &Guild) -> Outcome<usize> {
	Ok(values(guild).await?.iter().filter(|value| value.starts_with("1.")).count())
}

/// Opens a value as the pages describe it, without the service's own code.
async fn open(guild: &Guild, kms: &Kms, kms_key: &str, place: [&str; 4], sealed: &str) -> Outcome<String> {
	let parts: Vec<&str> = sealed.split('.').collect();
	let [version, id, nonce, body] = parts[..] else { return Err("not four parts".into()) };
	let stored = guild.all("data_keys").await?;
	let stored = stored.iter().find(|key| key["id"] == id).ok_or("no data key")?;
	let wrapped = STANDARD.decode(stored["wrapped"].as_str().unwrap())?;
	let key = kms.unwrap(kms_key, &wrapped, &format!("guild data key {id}")).ok_or("the data key does not open")?;
	let mut bound = vec![];
	for part in [&[version, id][..], &place].concat() {
		bound.extend((part.len() as u64).to_be_bytes());
		bound.extend(part.as_bytes());
	}
	let sealed = [STANDARD.decode(nonce)?, STANDARD.decode(body)?].concat();
	let key = key.try_into().map_err(|_| "not 32 bytes")?;
	Ok(String::from_utf8(kms::open(&key, &sealed, &bound).ok_or("the value does not open")?)?)
}

/// What the service wrote before there were data keys, by its own rules.
async fn store_old_answers(guild: &Guild, count: usize) -> Outcome {
	let docs: Vec<Document> = (0..count)
		.map(|n| {
			let (key, nonce) = (format!("old-{n:04}"), [n as u8; 12]);
			let sealed = Aes256Gcm::new(&(*MASTER).into()).encrypt(&nonce.into(), Payload::from(&b"{}"[..])).unwrap();
			let sealed = format!("1.{}.{}", STANDARD.encode(nonce), STANDARD.encode(sealed));
			let body = json!({
				"key": key, "fingerprint": "", "status": 200, "sealed_body": sealed, "run_id": null, "created_ms": now_ms(),
			});
			let expires = DateTime::from_millis(now_ms() + 7 * DAY_MS);
			doc! { "_id": key, "i": { "expires": expires }, "b": body.to_string() }
		})
		.collect();
	guild.data().await?.collection::<Document>("replays").insert_many(docs).await?;
	Ok(())
}

/// Nothing in a log may name the key, the project, the account or the token.
fn assert_quiet(log: &[String]) {
	let words = ["secret-project", "secret-ring", "cryptoKeys", "ya29", "metadata", "account@", "/nonexistent"];
	for (n, word) in words.iter().enumerate() {
		assert!(!log.iter().any(|line| line.contains(word)), "the log holds word {n} of the list");
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn replicas_that_start_and_rotate_together_agree_on_one_key() -> Outcome {
	let (nyxid, kms) = (NyxId::start().await?, Kms::start().await?);
	let mut guild = serve(&nyxid, kms.settings("one")).await?;
	guild.kms = Some(kms.clone());
	// Right after a container starts, its sign-in is not there yet.
	kms.sign_in_after(Duration::from_secs(3));
	start_together(&mut guild, 3).await?;
	assert_eq!(guild.all("data_keys").await?.len(), 1);
	let person = client(&guild.url, &nyxid.person("alice"));
	let mut made = vec![];
	for _ in 0..9 {
		let key = random();
		made.push((create(&person, &key).await?, key));
	}
	let (runtime, secret) = create_runtime(&person).await?;

	// A month passes. The next key is made once, and nobody uses it at once.
	guild.edit("data_keys", "000001", |key| key["created_ms"] = (now_ms() - 31 * DAY_MS).into()).await?;
	let keys = data_keys(&guild, 2).await?;
	assert!(keys[1]["starts_ms"].as_i64().unwrap() > now_ms() + 9 * 60_000, "{}", keys[1]);
	create(&person, &random()).await?;
	assert!(values(&guild).await?.iter().all(|value| value.starts_with("v2.000001.")));
	begin(&guild, "000002").await?;
	until("every replica uses the new key", 40, async || {
		for replica in &guild.replicas {
			create(&client(&replica.url, &nyxid.person("alice")), &random()).await?;
		}
		let new = values(&guild).await?.iter().filter(|value| value.starts_with("v2.000002.")).count();
		tokio::time::sleep(Duration::from_secs(1)).await;
		Ok((new >= 9).then_some(()))
	})
	.await?;
	// What the first key sealed still opens, on every replica.
	for replica in &guild.replicas {
		let person = client(&replica.url, &nyxid.person("alice"));
		for (id, key) in &made {
			assert_eq!(create(&person, key).await?, *id);
		}
	}
	let sealed = guild.all("runtimes").await?[0]["secrets"][0]["sealed"].as_str().unwrap().to_owned();
	let place = ["runtimes", &runtime, "secrets", "signing secret"];
	assert_eq!(open(&guild, &kms, "one", place, &sealed).await?, secret);
	assert_eq!(guild.all("data_keys").await?.len(), 2);
	// Each replica unwraps each key once, and the first one again, because this test changed its age. A
	// replica that came too late with a new key wrapped it for nothing.
	let (wrapped, unwrapped) = (kms.calls("encrypt"), kms.calls("decrypt"));
	println!("calls to the key service: {wrapped} to wrap, {unwrapped} to unwrap");
	assert!(wrapped <= 12 && unwrapped == 9, "{wrapped} {unwrapped}");
	assert_quiet(&guild.log());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_with_its_keys_goes_on_and_a_new_one_says_why_it_waits() -> Outcome {
	let (nyxid, kms) = (NyxId::start().await?, Kms::start().await?);
	let mut guild = serve(&nyxid, kms.settings("one")).await?;
	guild.kms = Some(kms.clone());
	guild.add().await?;
	let (person, key) = (client(&guild.url, &nyxid.person("alice")), random());
	let first = create(&person, &key).await?;
	let said = async |replica: &Replica, reason: &str| {
		let held = until("it says why", 20, async || {
			let said = replica.log.lock().unwrap().iter().any(|line| line.contains(reason));
			Ok(said.then_some(replica.readiness().await?))
		});
		let (status, text) = held.await?;
		assert_eq!(status, 503);
		assert!(text.contains("The encryption keys are not loaded."), "{text}");
		Outcome::Ok(())
	};
	kms.mood(Mood::Away);
	let waiting = guild.launch().await?;
	until("it answers", 10, async || Ok(waiting.readiness().await.ok())).await?;
	said(&waiting, "the key service does not answer").await?;
	kms.mood(Mood::Refusing);
	said(&waiting, "the key service refused the call").await?;
	kms.mood(Mood::Garbling);
	said(&waiting, "the answer of the key service was damaged").await?;
	kms.mood(Mood::Away);
	// The other replica does not need the key service.
	assert_eq!(create(&person, &key).await?, first);
	create(&person, &random()).await?;
	assert_eq!(guild.replicas[0].readiness().await?.0, 200);
	// A slow answer is an answer.
	kms.slow(Duration::from_secs(3));
	kms.mood(Mood::Well);
	until("it is ready", 20, async || Ok((waiting.readiness().await?.0 == 200).then_some(()))).await?;
	assert_eq!(create(&client(&waiting.url, &nyxid.person("alice")), &key).await?, first);
	kms.slow(Duration::ZERO);
	// The settings name another key.
	guild.settings.extend(kms.settings("two"));
	let stranger = guild.launch().await?;
	until("it answers", 10, async || Ok(stranger.readiness().await.ok())).await?;
	said(&stranger, "a data key was wrapped by a key that no setting names").await?;
	// The file with the sign-in cannot be read.
	guild.settings.extend(kms.settings("one"));
	guild.settings.push(("GOOGLE_APPLICATION_CREDENTIALS", "/nonexistent/key.json".into()));
	let signed_out = guild.launch().await?;
	until("it answers", 10, async || Ok(signed_out.readiness().await.ok())).await?;
	said(&signed_out, "the sign-in to the key service failed").await?;
	for replica in [waiting, stranger, signed_out] {
		guild.join(replica);
	}
	assert_quiet(&guild.log());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn values_move_to_the_key_service_without_a_pause_and_through_a_crash() -> Outcome {
	let (nyxid, kms) = (NyxId::start().await?, Kms::start().await?);
	// The first deploy. Replicas of the old version still run and read the old format only.
	let mut guild = serve(&nyxid, with_master(kms.settings("one"))).await?;
	store_old_answers(&guild, 600).await?;
	guild.add().await?;
	let (person, key) = (client(&guild.url, &nyxid.person("alice")), random());
	let first = create(&person, &key).await?;
	let (runtime, secret) = create_runtime(&person).await?;
	let (hook, hook_secret) = create_hook(&person, &first).await?;
	assert!(values(&guild).await?.iter().all(|value| value.starts_with("1.") && value.split('.').count() == 3));
	assert!(guild.all("data_keys").await?.is_empty());
	assert!(kms.calls("encrypt") > 0 && kms.calls("decrypt") > 0, "the first deploy did not try the key service");
	let (clean, text) = guild.check_keys().await?;
	assert!(!clean && text.contains("itself: 605"), "{text}");

	// Without the old keys, a replica must not take part yet.
	let settings = guild.settings.clone();
	guild.settings.retain(|(name, _)| *name != "GUILD_MASTER_KEYS");
	let early = guild.launch().await?;
	let reason = "some values open only with GUILD_MASTER_KEYS";
	until("it says why", 20, async || {
		let said = early.log.lock().unwrap().iter().any(|line| line.contains(reason));
		Ok(early.readiness().await.ok().filter(|(status, _)| said && *status == 503))
	})
	.await?;
	drop(early);

	// The second deploy, one replica at a time. The first one follows and is still the first version.
	guild.settings = settings;
	guild.settings.push(("GUILD_KEY_TAKE_OVER", "true".into()));
	guild.add().await?;
	data_keys(&guild, 1).await?;
	assert!(values(&guild).await?.iter().all(|value| value.starts_with("1.")));
	begin(&guild, "000001").await?;
	let left =
		until("some are sealed again", 40, async || Ok(Some(old_left(&guild).await?).filter(|left| *left < 605))).await;
	let left = left?;
	guild.replicas[0].kill().await;
	guild.replicas[1].kill().await;
	println!("{left} of 605 values were left at the crash");
	assert!(values(&guild).await?.iter().all(|value| value.starts_with("1.") || value.starts_with("v2.000001.")));
	guild.add().await?;
	until("all are sealed again", 40, async || Ok((old_left(&guild).await? == 0).then_some(()))).await?;
	let (clean, text) = guild.check_keys().await?;
	assert!(clean, "{text}");
	until("the service says so", 40, async || {
		Ok((guild.logged("no stored value needs an older key") > 0).then_some(()))
	})
	.await?;

	// The old keys go.
	guild.settings.retain(|(name, _)| !["GUILD_MASTER_KEYS", "GUILD_KEY_TAKE_OVER"].contains(name));
	guild.replicas.last_mut().unwrap().kill().await;
	guild.add().await?;
	assert_eq!(create(&person, &key).await?, first);
	let sealed = guild.all("runtimes").await?[0]["secrets"][0]["sealed"].as_str().unwrap().to_owned();
	let place = ["runtimes", &runtime, "secrets", "signing secret"];
	assert_eq!(open(&guild, &kms, "one", place, &sealed).await?, secret);
	let sealed = guild.all("triggers").await?[0]["secrets"][0]["sealed"].as_str().unwrap().to_owned();
	let place = ["triggers", &hook, "secrets", "webhook secret"];
	assert_eq!(open(&guild, &kms, "one", place, &sealed).await?, hook_secret);
	assert_quiet(&guild.log());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn another_key_of_the_service_takes_over_the_same_way() -> Outcome {
	let (nyxid, kms) = (NyxId::start().await?, Kms::start().await?);
	let mut guild = serve(&nyxid, kms.settings("one")).await?;
	guild.kms = Some(kms.clone());
	guild.settings.push(("GUILD_CONTRACTS", "true".into()));
	guild.add().await?;
	let (person, key) = (client(&guild.url, &nyxid.person("alice")), random());
	let first = create(&person, &key).await?;
	let workspace = person.get_workspace(&WorkspaceId::try_from(first.clone())?).await?;
	let files = guild_client::contract::contracts::CreateContract::Source {
		outline: json!({"name":"Draft", "needs":[], "roles":[], "limits":{"steps":1,"at_once":1,"days":1},
			"steps":[], "states":[], "commands":[]})
		.to_string(),
		source: "fn draft() {}".into(),
	};
	let cid = person.create_contract(&workspace.id, &files, &random()).await?.id;
	guild.grant(&workspace.id, &cid, &workspace.escalation_contact, "guest").await?;
	guild.build_turns("alice", &[&workspace.id]).await?;
	let version = format!("{first}/{cid}/0000000001");
	guild
		.edit("contract_versions", &version, |v| {
			v["image_id"] = json!("a".repeat(40));
			v["build_status"] = json!({"state":"stopped","reason":"Tool unavailable"});
			v["tries"] = json!(3);
			v["stopped"] = json!(true);
		})
		.await?;
	let kinds = ["contract_versions", "contract_grants", "build_turns"];
	let before = guild.snapshot(kinds).await?;
	// The first deploy brings the new key, and the second one lets it take over.
	guild.settings.extend(kms.settings("two"));
	guild.settings.push(("GUILD_KMS_KEY_PREVIOUS", key_name("one")));
	guild.add().await?;
	create(&person, &random()).await?;
	assert_eq!(guild.all("data_keys").await?.len(), 1, "the new key took over too early");
	assert!(!guild.check_keys().await?.0);
	guild.replicas[0].kill().await;
	guild.settings.push(("GUILD_KEY_TAKE_OVER", "true".into()));
	guild.add().await?;
	data_keys(&guild, 2).await?;
	begin(&guild, "000002").await?;
	until("the old key is not needed", 40, async || Ok(guild.check_keys().await?.0.then_some(()))).await?;
	let table = guild.data().await?.collection::<Document>("workspaces");
	assert_eq!(table.count_documents(doc! { "k": "000002" }).await?, table.count_documents(doc! {}).await?);
	assert!(values(&guild).await?.iter().all(|value| value.starts_with("v2.000002.")));
	for replica in &mut guild.replicas {
		replica.kill().await;
	}
	guild.settings.retain(|(name, _)| *name != "GUILD_KMS_KEY_PREVIOUS");
	guild.add().await?;
	assert_eq!(create(&person, &key).await?, first);
	assert_eq!(guild.snapshot(kinds).await?, before);
	for kind in kinds {
		let rows = guild.data().await?.collection::<Document>(kind);
		assert_eq!(rows.count_documents(doc! {"k":"000002"}).await?, 1, "{kind}");
	}
	let versions = guild.data().await?.collection::<Document>("contract_versions");
	assert_eq!(versions.count_documents(doc! {"i.waiting":{"$exists":true}}).await?, 0);
	assert_quiet(&guild.log());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_does_not_open_in_another_record() -> Outcome {
	let (nyxid, kms) = (NyxId::start().await?, Kms::start().await?);
	let mut guild = serve(&nyxid, kms.settings("one")).await?;
	guild.kms = Some(kms.clone());
	guild.add().await?;
	let person = client(&guild.url, &nyxid.person("alice"));
	let (one, other) = (random(), random());
	let ids = [create(&person, &one).await?, create(&person, &other).await?];
	let stored = guild.all("replays").await?;
	let bodies: Vec<Value> = stored.iter().map(|replay| replay["sealed_body"].clone()).collect();
	assert_eq!(bodies.len(), 2);
	for (n, replay) in stored.iter().enumerate() {
		guild
			.edit("replays", replay["key"].as_str().unwrap(), |doc| doc["sealed_body"] = bodies[1 - n].clone())
			.await?;
	}
	for key in [&one, &other] {
		let refused = create(&person, key).await.unwrap_err().to_string();
		assert!(!ids.iter().any(|id| refused.contains(&**id)), "{refused}");
	}
	for (n, replay) in stored.iter().enumerate() {
		guild.edit("replays", replay["key"].as_str().unwrap(), |doc| doc["sealed_body"] = bodies[n].clone()).await?;
	}
	assert_eq!([create(&person, &one).await?, create(&person, &other).await?], ids);
	guild.clean().await
}

/// The settings of a deployment from before there were data keys. A new image must not change what is
/// written, because replicas of the old one cannot read it.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_version_with_the_old_settings_writes_the_old_format() -> Outcome {
	let nyxid = NyxId::start().await?;
	let mut guild = serve(&nyxid, with_master(vec![])).await?;
	guild.add().await?;
	let person = client(&guild.url, &nyxid.person("alice"));
	create(&person, &random()).await?;
	guild.replicas[0].kill().await;
	// Now it is the database of an old version whose stored answers have all expired.
	guild.make_old().await?;
	for name in ["replays", "data_keys"] {
		guild.data().await?.collection::<Document>(name).delete_many(doc! {}).await?;
	}
	start_together(&mut guild, 2).await?;
	let key = random();
	let first = create(&person, &key).await?;
	create_runtime(&person).await?;
	// Longer than the time between two looks.
	tokio::time::sleep(Duration::from_secs(17)).await;
	assert!(guild.all("data_keys").await?.is_empty());
	assert_eq!((old_left(&guild).await?, values(&guild).await?.len()), (3, 3));
	assert_eq!(create(&person, &key).await?, first);
	guild.clean().await
}

/// `GUILD_TEST_OLD=<program> cargo test -p guild-service --test keys older_build -- --ignored`
#[ignore = "needs a build from before there were data keys"]
#[tokio::test(flavor = "multi_thread")]
async fn an_older_build_and_this_one_read_what_the_other_wrote() -> Outcome {
	let old = std::env::var("GUILD_TEST_OLD")?;
	let (nyxid, kms) = (NyxId::start().await?, Kms::start().await?);
	let mut guild = serve(&nyxid, with_master(vec![])).await?;
	guild.kms = Some(kms.clone());
	guild.program = Some(old);
	guild.add().await?;
	let before = client(&guild.replicas[0].url, &nyxid.person("alice"));
	let key = random();
	let first = create(&before, &key).await?;
	guild.program = None;
	// First with the settings of today, then with those of the first deploy.
	for settings in [vec![], kms.settings("one")] {
		guild.settings.extend(settings);
		guild.add().await?;
		let after = client(&guild.replicas.last().unwrap().url, &nyxid.person("alice"));
		assert_eq!(create(&after, &key).await?, first);
		for _ in 0..20 {
			let (one, other) = (random(), random());
			assert_eq!(create(&after, &one).await?, create(&before, &one).await?);
			assert_eq!(create(&before, &other).await?, create(&after, &other).await?);
		}
	}
	tokio::time::sleep(Duration::from_secs(16)).await;
	assert_eq!(old_left(&guild).await?, values(&guild).await?.len());
	assert!(guild.all("data_keys").await?.is_empty());
	guild.clean().await
}

/// `cargo test --release -p guild-service --test keys under_load -- --ignored --nocapture`
#[ignore = "a measurement"]
#[tokio::test(flavor = "multi_thread")]
async fn the_key_service_is_not_asked_under_load() -> Outcome {
	let (nyxid, kms) = (NyxId::start().await?, Kms::start().await?);
	let mut guild = serve(&nyxid, kms.settings("one")).await?;
	guild.kms = Some(kms.clone());
	start_together(&mut guild, 2).await?;
	let asked = || (kms.calls("encrypt"), kms.calls("decrypt"));
	let before = asked();
	let ends = tokio::time::Instant::now() + Duration::from_secs(20);
	let mut callers = tokio::task::JoinSet::new();
	for _ in 0..16 {
		let person = client(&guild.url, &nyxid.person("alice"));
		callers.spawn(async move {
			let mut done = 0;
			while tokio::time::Instant::now() < ends {
				done += usize::from(create(&person, &random()).await.is_ok());
			}
			done
		});
	}
	let writes: usize = callers.join_all().await.iter().sum();
	println!("calls to the key service: {before:?} at the start, {:?} after {writes} writes", asked());
	assert_eq!(asked(), before);
	guild.clean().await
}

/// Whoever reads the logs or the metrics page learns no secret and none of the text.
#[tokio::test(flavor = "multi_thread")]
async fn logs_and_metrics_hold_no_secret_and_no_text() -> Outcome {
	let (nyxid, kms) = (NyxId::start().await?, Kms::start().await?);
	let mut guild = serve(&nyxid, kms.settings("one")).await?;
	guild.settings.push(("GUILD_LOG", "debug".into()));
	guild.kms = Some(kms.clone());
	guild.add().await?;
	let (alice, bob) = (nyxid.person("alice"), nyxid.person("bob"));
	let (person, other) = (client(&guild.url, &alice), client(&guild.url, &bob));
	let id = create(&person, &random()).await?;
	let workspace: WorkspaceId = id.clone().try_into()?;
	let (_, hook_secret) = create_hook(&person, &id).await?;
	// The push fails, and its address has a secret in its path.
	let delivery = Delivery::Push { url: "https://receiver.invalid/hidden-path".into(), max_batch: None };
	let runtime =
		CreateRuntime { name: "hidden-name".into(), principal: None, visibility: None, delivery, external_id: None };
	let runtime = person.create_runtime(&runtime, &random()).await?;
	let scopes = PutConnection::new(vec![Scope::WorkspaceRead]);
	person.put_connection(&workspace, &runtime.runtime.id, &scopes).await?;
	let invitation = person.create_invitation(&workspace, &CreateInvitation { role: Role::Viewer }, &random()).await?;
	let work = json!({
		"title": "hidden-title", "goal": "hidden-goal", "input": { "a": "hidden-input" },
		"expected_values": [{ "name": "a", "type": "text", "description": "hidden-value" }],
	});
	let sent = async |token: &str, body: String| {
		let there = format!("{}/v1/workspaces/{workspace}/work-items", guild.url);
		let sent = reqwest::Client::new()
			.post(there)
			.bearer_auth(token)
			.header("idempotency-key", format!("hidden-{}", random()));
		Outcome::Ok(sent.header("content-type", "application/json").body(body).send().await?.status().as_u16())
	};
	assert_eq!(sent(&alice, work.to_string()).await?, 201);
	assert_eq!(sent(&alice, "{\"hidden-field\": 1}".into()).await?, 400);
	assert_eq!(sent(&bob, work.to_string()).await?, 404);
	assert_eq!(sent("hidden-token", work.to_string()).await?, 401);
	other.get_workspace(&workspace).await.unwrap_err();
	until("the push was tried", 20, async || {
		Ok(guild.all("connections").await?.iter().any(|doc| doc["failures"].as_u64() > Some(0)).then_some(()))
	})
	.await?;
	kms.mood(Mood::Away);
	guild.check_keys().await.ok();
	let metrics = reqwest::get(&guild.replicas[0].metrics).await?.text().await?;
	let said = guild.log().join("\n") + &metrics;
	assert!(said.contains("createWorkItem") && said.contains("\"DEBUG\""), "the log is there");
	let runtime_secret = runtime.signing_secret.ok_or("no secret")?.secret;
	// Only the name of what was found is printed.
	for (name, value) in [
		("the token of Alice", alice.as_str()),
		("the token of Bob", &bob),
		("the trigger's secret", &hook_secret),
		("the runtime's signing secret", &runtime_secret),
		("the token of the invitation", &invitation.token),
		("a text, a name or a key of a request", "hidden-"),
	] {
		assert!(!said.contains(value), "the log or the metrics page has {name}");
	}
	for (name, value) in guild.settings.iter().filter(|(name, _)| name.contains("SECRET") || name.contains("PASSWORD"))
	{
		assert!(value.is_empty() || !said.contains(value.as_str()), "it says {name}");
	}
	guild.clean().await
}

/// `docs/deployment.md` tells an operator to do this. It needs a container that has MongoDB and its tools.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs GUILD_TEST_MONGODB_CONTAINER"]
async fn a_dump_comes_back_with_the_key_and_without_whom_was_erased() -> Outcome {
	use guild_client::contract::{common::PageQuery, erasure::*};
	use tokio::{io::AsyncWriteExt, process::Command};
	let container = std::env::var("GUILD_TEST_MONGODB_CONTAINER")?;
	let tool = |name: &str, more: Vec<String>| {
		let mut command = Command::new("docker");
		command.args(["exec", "-i", &container, name, "--port", &mongodb_port().to_string(), "--archive", "--quiet"]);
		command.args(more).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped());
		command
	};
	let run = async |mut command: Command, input: Vec<u8>| -> Outcome<Vec<u8>> {
		let mut child = command.spawn()?;
		child.stdin.take().ok_or("no input")?.write_all(&input).await?;
		let output = child.wait_with_output().await?;
		assert!(output.status.success(), "{output:?}");
		Ok(output.stdout)
	};
	let (nyxid, kms) = (NyxId::start().await?, Kms::start().await?);
	nyxid.make_operator("root");
	let mut guild = serve(&nyxid, kms.settings("one")).await?;
	guild.kms = Some(kms.clone());
	guild.add().await?;
	let (person, root) = (client(&guild.url, &nyxid.person("alice")), client(&guild.url, &nyxid.person("root")));
	let id: WorkspaceId = create(&person, &random()).await?.try_into()?;
	let bob = PutMember::new("Bob the builder", Role::Member);
	person.put_member(&id, "bob-subject", &bob).await?;
	let dumped = std::time::Instant::now();
	let dump = run(tool("mongodump", vec!["--db".into(), guild.database.clone()]), vec![]).await?;
	eprintln!("dump: {} bytes in {:?}", dump.len(), dumped.elapsed());

	person.remove_member(&id, "bob-subject").await?;
	let wanted = CreateErasure {
		workspace_id: id.clone(),
		member: "bob-subject".into(),
		erase_text: false,
		erase_workspace: false,
		new_owner: None,
	};
	let erasure = root.create_erasure(&wanted, &random()).await?;
	// Guild looks at everything again after two minutes.
	until("the erasure is done", 200, async || {
		Ok((root.get_erasure(&erasure.id).await?.state == ErasureState::Done).then_some(()))
	})
	.await?;
	let (well, list) = guild.command(&["erasures", "export"]).await?;
	assert!(well);

	// Into another database, as in a real one. The old one goes on.
	let mut copy = serve(&nyxid, kms.settings("one")).await?;
	copy.kms = Some(kms.clone());
	let (from, to) = (format!("{}.*", guild.database), format!("{}.*", copy.database));
	let begun = std::time::Instant::now();
	run(tool("mongorestore", vec!["--nsFrom".into(), from, "--nsTo".into(), to]), dump).await?;
	let known = async |guild: &Guild| -> Outcome<bool> {
		Ok(guild.all("members").await?.iter().any(|member| member.to_string().contains("Bob the builder")))
	};
	assert!(known(&copy).await? && !known(&guild).await?);
	let mut apply = copy.stored_command(&["erasures", "apply"]);
	apply.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped());
	let said = String::from_utf8(run(apply, list.into_bytes()).await?)?;
	assert!(said.contains("workspaces with raised event numbers: 1\nerasures repeated: 1"), "{said}");
	assert!(!known(&copy).await?);
	let (current, said) = copy.command(&["keys"]).await?;
	assert!(current && said.contains("sealed with the current key"), "{said}");
	let show = ["show", "--kind", "workspaces", "--key", id.as_str(), "--by", "drill"];
	let (well, said) = copy.command(&show).await?;
	assert!(well && said.contains("\"name\":\"Test\""), "{said}");
	eprintln!("restored and checked in {:?}", begun.elapsed());

	copy.add().await?;
	let again = client(&copy.url, &nyxid.person("alice"));
	assert_eq!(again.get_workspace(&id).await?.name, "Test");
	let members = again.list_members(&id, &PageQuery::default()).await?.items;
	assert_eq!(members.iter().filter(|member| member.active).count(), 1);
	// Without the key, nothing opens.
	copy.settings.retain(|(name, _)| *name != "GUILD_KMS_KEY");
	copy.settings.push(("GUILD_KMS_KEY", key_name("two")));
	let mut apply = copy.stored_command(&["erasures", "apply"]);
	assert!(!apply.stdin(std::process::Stdio::null()).status().await?.success());
	copy.clean().await?;
	guild.clean().await
}
