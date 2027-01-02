use super::*;
use mongodb::bson::{Document, doc};

fn stored_key() -> (&'static str, String) {
	("GUILD_MASTER_KEYS", format!("1:{}", BASE64_STANDARD.encode(guild_service::vault::mock_key("test"))))
}

#[tokio::test(flavor = "multi_thread")]
async fn withdrawal_takes_a_full_commit_and_repeats_safely() -> Outcome {
	let mut guild = Guild::with(1, vec![stored_key()]).await?;
	let image = "ab".repeat(20);
	for wrong in ["ab".repeat(19), "g".repeat(40), "a".repeat(41)] {
		assert!(!guild.command(&["builder", "withdraw", &wrong]).await?.0);
	}
	assert_eq!(guild.command(&["builder", "list"]).await?, (true, String::new()));
	let first = guild.command(&["builder", "withdraw", &image.to_uppercase()]).await?;
	assert_eq!(first, (true, format!("Withdrew {image}.\n")));
	let line = Line::listening(mongodb_port()).await?;
	guild.settings.push(("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port)));
	let again = guild.command(&["builder", "withdraw", &image]).await?;
	assert_eq!(again, (true, format!("{image} was already withdrawn.\n")));
	guild.settings.pop();
	let commands = line.heard();
	let read = commands.iter().find(|cmd| cmd.what == "find builder").unwrap();
	assert!(read.transaction.is_some());
	assert!(commands.iter().any(|cmd| cmd.what == "commitTransaction" && cmd.transaction == read.transaction));
	assert_eq!(guild.command(&["builder", "list"]).await?, (true, format!("{image}\n")));
	guild.edit("builder", "all", |doc| doc["claims"] = json!([42])).await?;
	let (two, three) = ("b".repeat(40), "c".repeat(40));
	let withdraw = async |id: &str| guild.command(&["builder", "withdraw", id]).await;
	let (a, b) = tokio::try_join!(withdraw(&two), withdraw(&three))?;
	assert!(a.0 && b.0);
	assert_eq!(guild.command(&["builder", "list"]).await?, (true, format!("{image}\n{two}\n{three}\n")));
	assert_eq!(guild.all("builder").await?[0]["claims"], json!([42]));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn authored_approval_and_start_require_the_image_and_the_recorded_module() -> Outcome {
	let (guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let (cid, approval) = build(&guild, &office, outline()).await?;
	let key = format!("{id}/{cid}/0000000001");
	for missing_image in [true, false] {
		guild
			.edit("contract_versions", &key, |doc| {
				if missing_image {
					doc.as_object_mut().unwrap().remove("image_id");
				} else {
					doc["image_id"] = json!("a".repeat(40));
					doc["module"] = json!(BASE64_STANDARD.encode(b"other"));
				}
			})
			.await?;
		let refused = person.approve_contract(id, &cid, 1, &approval).await.unwrap_err();
		assert_eq!(refused.code(), Some(ErrorCode::InvalidState));
	}
	guild.edit("contract_versions", &key, |doc| doc["module"] = json!(BASE64_STANDARD.encode(GUEST))).await?;
	person.approve_contract(id, &cid, 1, &approval).await?;
	guild
		.edit("contract_versions", &key, |doc| {
			doc.as_object_mut().unwrap().remove("image_id");
		})
		.await?;
	let refused = person.start_contract(id, &cid, &start(1), &random()).await.unwrap_err();
	assert_eq!(refused.code(), Some(ErrorCode::InvalidState));
	assert!(guild.all("contract_runs").await?.is_empty());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_servers_use_the_versions_own_image_and_leave_started_runs_alone() -> Outcome {
	let (mut guild, office) = setup(2).await?;
	guild.settings.push(stored_key());
	let id = &office.workspace.id;
	let one = approve(&guild, &office, steps()).await?;
	let (two, other) = build(&guild, &office, outline()).await?;
	guild
		.edit("contract_versions", &format!("{id}/{two}/0000000001"), |doc| {
			doc["image_id"] = json!("b".repeat(40));
		})
		.await?;
	let first = client(&guild.replicas[0].url, "dev-person-alice");
	let second = client(&guild.replicas[1].url, "dev-person-alice");
	let approved = first.get_contract_version(id, &one, 1).await?.approval.unwrap();
	let approval = ApproveContract { hash: approved.hash, roles: approved.roles, checks: approved.checks };
	second.approve_contract(id, &two, 1, &other).await?;
	let root = second.start_contract(id, &one, &start(3), &random()).await?;
	first.start_contract(id, &two, &start(1), &random()).await?;
	assert!(guild.command(&["builder", "withdraw", &"a".repeat(40)]).await?.0);
	for replica in [&first, &second] {
		let refused = replica.approve_contract(id, &one, 1, &approval).await.unwrap_err();
		assert_eq!(refused.code(), Some(ErrorCode::InvalidState));
		let refused = replica.start_contract(id, &one, &start(3), &random()).await.unwrap_err();
		assert_eq!(refused.code(), Some(ErrorCode::InvalidState));
		replica.start_contract(id, &two, &start(1), &random()).await?;
	}
	write(&office, &children(&office, &root.id).await?[0]).await?;
	assert_eq!(first.get_contract_run(id, &root.id).await?.state, ContractRunState::Done);
	follows(&office, &root.id).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawal_during_approval_or_start_cannot_leave_a_stale_commit() -> Outcome {
	let line = Line::listening(mongodb_port()).await?;
	let (mut guild, office) = setup(1).await?;
	guild.settings.push(("GUILD_MONGODB_URL", format!("mongodb://127.0.0.1:{}/?directConnection=true", line.port)));
	guild.add().await?;
	guild.settings.pop();
	guild.settings.push(stored_key());
	let (id, through) = (&office.workspace.id, client(&guild.replicas[1].url, "dev-person-alice"));
	for (approve_first, image) in [(false, "a".repeat(40)), (true, "b".repeat(40))] {
		let (cid, approval) = build(&guild, &office, outline()).await?;
		guild.edit("contract_versions", &format!("{id}/{cid}/0000000001"), |v| v["image_id"] = json!(image)).await?;
		if approve_first {
			office.person.approve_contract(id, &cid, 1, &approval).await?;
		}
		line.heard();
		line.hold(Stall::With(b"contract_versions"));
		let withdraw = async {
			until("the version read in the transaction", 5, async || {
				Ok(line
					.heard()
					.iter()
					.any(|c| c.what == "find contract_versions" && c.transaction.is_some())
					.then_some(()))
			})
			.await?;
			let result = guild.command(&["builder", "withdraw", &image]).await?;
			line.hold(Stall::Nothing);
			assert!(result.0);
			Outcome::Ok(())
		};
		let request = async {
			if approve_first {
				through.start_contract(id, &cid, &start(1), &random()).await.map(|_| ())
			} else {
				through.approve_contract(id, &cid, 1, &approval).await.map(|_| ())
			}
		};
		let (result, withdrawn) = tokio::join!(request, withdraw);
		withdrawn?;
		assert_eq!(result.unwrap_err().code(), Some(ErrorCode::InvalidState));
		assert_eq!(office.person.get_contract(id, &cid).await?.approved_version, approve_first.then_some(1));
		assert!(guild.all("contract_runs").await?.is_empty());
	}
	guild.clean().await
}

fn files() -> CreateContract {
	CreateContract::Source { outline: outline().to_string(), source: "fn draft() {}".into() }
}

#[tokio::test(flavor = "multi_thread")]
async fn reindex_finds_only_unbuilt_submissions_that_still_have_their_files() -> Outcome {
	let (mut guild, office) = setup(1).await?;
	let (id, person) = (&office.workspace.id, &office.person);
	let cid = person.create_contract(id, &files(), &random()).await?.id;
	let table = guild.data().await?.collection::<Document>("contract_versions");
	let first = person.get_contract_version(id, &cid, 1).await?;
	let waiting = doc! { "i.waiting": id.as_str(), "i.saved_ms": first.published_at.0.as_millisecond(), "i.v": 2 };
	assert_eq!(table.count_documents(waiting).await?, 1);
	let row = guild.all("contract_versions").await?.remove(0);
	assert_eq!(row["built_in"], false);
	for key in ["image_id", "build_status", "tries", "stopped"] {
		assert!(row.get(key).is_none());
	}
	for number in 2..=5 {
		person.publish_contract_version(id, &cid, &files(), &random()).await?;
		guild
			.edit("contract_versions", &format!("{id}/{cid}/{number:010}"), |doc| match number {
				2 => doc["stopped"] = json!(true),
				3 => doc["version"]["source"] = Value::Null,
				4 => doc["version"]["state"] = json!("refused"),
				_ => {
					doc["version"]["build"] = json!({
						"source_sha256":doc["version"]["hash"], "module_sha256":"1".repeat(64),
						"compiler":"1","library":"1","verus":"1","built_by":{"type":"system"},
						"built_at":doc["version"]["published_at"]
					})
				}
			})
			.await?;
	}
	guild.replicas[0].kill().await;
	table.update_many(doc! {}, doc! { "$set":{"i.v":1}, "$unset":{"i.waiting":"", "i.saved_ms":""} }).await?;
	guild.add().await?;
	until("old versions reindexed", 30, async || Ok((table.count_documents(doc! {"i.v":2}).await? == 5).then_some(())))
		.await?;
	let waiting = doc! {"i.waiting": id.as_str()};
	assert_eq!(table.count_documents(waiting.clone()).await?, 1);
	let saved = table.find_one(waiting).await?.unwrap();
	assert_eq!(saved.get_str("_id")?, format!("{id}/{cid}/0000000001"));
	assert_eq!(saved.get_document("i")?.get_i64("saved_ms")?, first.published_at.0.as_millisecond());
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "set GUILD_TEST_PREVIOUS to a directory with guild from before build records"]
async fn either_server_can_save_then_the_old_one_can_take_over_and_rewrite_a_version() -> Outcome {
	let old = format!("{}/guild", std::env::var("GUILD_TEST_PREVIOUS")?);
	let (mut guild, office) = setup(1).await?;
	let id = &office.workspace.id;
	let cid = office.person.create_contract(id, &files(), &random()).await?.id;
	let first = office.person.get_contract_version(id, &cid, 1).await?;
	guild.program = Some(old);
	guild.add().await?;
	let before = client(&guild.replicas[1].url, "dev-person-alice");
	assert_eq!(before.get_contract_version(id, &cid, 1).await?, first);
	before.publish_contract_version(id, &cid, &files(), &random()).await?;
	let current = client(&guild.replicas[0].url, "dev-person-alice");
	assert_eq!(current.get_contract_version(id, &cid, 2).await?.source, first.source);
	guild.replicas[0].kill().await;
	let table = guild.data().await?.collection::<Document>("contract_versions");
	let key = format!("{id}/{cid}/0000000001");
	table.update_one(doc! {"_id":&key}, doc! {"$unset":{"i.v":""}}).await?;
	until("the old writer replaced the search fields", 30, async || {
		let old = doc! {"_id":&key,"i.v":1,"i.waiting":{"$exists":false}};
		Ok((table.count_documents(old).await? == 1).then_some(()))
	})
	.await?;
	guild.program = None;
	guild.add().await?;
	let after = client(&guild.replicas[2].url, "dev-person-alice");
	assert_eq!(after.get_contract_version(id, &cid, 1).await?, first);
	before.publish_contract_version(id, &cid, &files(), &random()).await?;
	until("every old save is waiting again", 35, async || {
		Ok((table.count_documents(doc! {"i.waiting":id.as_str(), "i.v":2}).await? == 3).then_some(()))
	})
	.await?;
	guild.clean().await
}
