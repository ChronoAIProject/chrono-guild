//! Erasing the only owner of a workspace where others still work. A platform administrator names one of them.

mod support;

use guild_client::{
	Client,
	contract::{
		common::*, erasure::*, error::ErrorCode, event::*, ids::*, inbox::*, operation::EventQuery, org::*, work::*,
	},
};
use serde_json::{Value, json};
use support::{nyxid::NyxId, *};

fn code<T: std::fmt::Debug>(outcome: Result<T, guild_client::Error>) -> Option<ErrorCode> {
	outcome.unwrap_err().code()
}

fn role(role: Role) -> PutMember {
	PutMember::new("someone", role)
}

fn home(owner: Owner, prefix: &str) -> CreateWorkspace {
	CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner,
		name: "Home".into(),
		key_prefix: prefix.into(),
		spend_unit: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	}
}

fn erase(workspace_id: &WorkspaceId, member: &str, new_owner: Option<&str>) -> CreateErasure {
	CreateErasure {
		workspace_id: workspace_id.clone(),
		member: member.into(),
		erase_text: false,
		erase_workspace: false,
		new_owner: new_owner.map(str::to_owned),
	}
}

struct Setup {
	nyxid: NyxId,
	guild: Guild,
	/// Alice made it. Bob is a member and Cara an admin.
	id: WorkspaceId,
}

impl Setup {
	async fn new(replicas: usize) -> Outcome<Self> {
		let nyxid = NyxId::start().await?;
		nyxid.allow_roles(true);
		nyxid.make_operator("root");
		let mut guild = Guild::serve(&nyxid).await?;
		for _ in 0..replicas {
			guild.add().await?;
		}
		let alice = client(&guild.url, &nyxid.person("alice"));
		let id = alice.create_workspace(&home(Owner::Person("alice".into()), "HOME"), &random()).await?.id;
		alice.put_member(&id, "bob", &role(Role::Member)).await?;
		alice.put_member(&id, "cara", &role(Role::Admin)).await?;
		Ok(Self { nyxid, guild, id })
	}

	fn person(&self, name: &str) -> Client {
		client(&self.guild.url, &self.nyxid.person(name))
	}

	async fn needs(&self, who: &str) -> Outcome<Vec<(WorkspaceId, Option<ErasureNeed>)>> {
		let wanted = FindPersonRecords { subject: who.into(), limit: Some(1), cursor: None };
		let (root, mut found, mut wanted) = (self.person("root"), vec![], wanted);
		loop {
			let page = root.find_person_records(&wanted).await?;
			found.extend(page.items.into_iter().map(|record| (record.workspace_id, record.needs)));
			wanted.cursor = page.next_cursor;
			if wanted.cursor.is_none() {
				return Ok(found);
			}
		}
	}

	/// The person is out and the new owner is in when this returns. The rest takes two minutes more.
	async fn erase(&self, wanted: &CreateErasure) -> Outcome<Erasure> {
		Ok(self.person("root").create_erasure(wanted, &random()).await?)
	}

	/// The active people and their roles, as Bob sees them.
	async fn active(&self) -> Outcome<Vec<(String, Role)>> {
		let all = self.person("bob").list_members(&self.id, &PageQuery::default()).await?.items;
		let mut all: Vec<_> = all.into_iter().filter(|m| m.active).map(|m| (m.subject, m.role)).collect();
		all.sort();
		Ok(all)
	}

	/// What the administrators' audit records say about new owners.
	async fn changes(&self) -> Outcome<Vec<AuditRecord>> {
		let all = self.person("root").list_operator_audit(&PageQuery { limit: Some(200), cursor: None }).await?;
		assert!(all.next_cursor.is_none());
		Ok(all.items.into_iter().filter(|record| record.owner_change.is_some()).collect())
	}

	async fn done(self) -> Outcome {
		check_records(&self.guild).await?;
		self.guild.clean().await
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn the_named_member_becomes_the_owner_in_the_same_step() -> Outcome {
	let setup = Setup::new(2).await?;
	let (id, alice, bob, root) = (&setup.id, setup.person("alice"), setup.person("bob"), setup.person("root"));
	let task: CreateWorkItem = serde_json::from_value(json!({ "title": "Test", "goal": "It stays" }))?;
	let item = alice.create_work_item(id, &task, &random()).await?;
	let alone = alice.create_workspace(&home(Owner::Person("alice".into()), "ALONE"), &random()).await?.id;
	let mut needs = setup.needs("alice").await?;
	needs.sort_by_key(|(of, _)| of != id);
	let expected = [(id.clone(), ErasureNeed::NewOwner), (alone.clone(), ErasureNeed::WholeWorkspace)];
	assert_eq!(needs, expected.map(|(of, need)| (of, Some(need))));
	assert_eq!(setup.needs("bob").await?, [(id.clone(), Some(ErasureNeed::Removal))]);

	let refused = root.create_erasure(&erase(id, "alice", None), &random()).await.unwrap_err();
	assert_eq!(refused.code(), Some(ErrorCode::InvalidState));
	let text = refused.to_string();
	assert!(text.contains(id.as_str()) && text.contains("`new_owner`"), "{text}");
	assert_eq!(setup.nyxid.people(), Vec::<Vec<String>>::new());

	let members = bob.list_members(id, &PageQuery::default()).await?.items;
	let of = |who: &str| members.iter().find(|member| member.subject == who).map(|member| member.id.clone()).unwrap();
	let (hers, his) = (of("alice"), of("bob"));
	let (key, wanted) = (random(), erase(id, "alice", Some("bob")));
	let begun = root.create_erasure(&wanted, &key).await?;
	assert_eq!((begun.new_owner.as_ref(), begun.member_id.as_ref()), (Some(&his), Some(&hers)));
	assert_eq!(setup.nyxid.people(), [["alice", "bob"].map(str::to_owned)[1..].to_vec()], "only Bob matters");
	assert_eq!(root.create_erasure(&wanted, &key).await?, begun);
	// By her subject she may be gone already, by her member id she is not.
	assert_eq!(root.create_erasure(&erase(id, hers.as_str(), Some("cara")), &random()).await?.id, begun.id);

	// Both are true from the same moment on.
	let workspace = bob.get_workspace(id).await?;
	assert_eq!((&workspace.owner, &workspace.escalation_contact), (&Owner::Person("bob".into()), &his));
	assert_eq!(setup.active().await?, [("bob".to_owned(), Role::Owner), ("cara".to_owned(), Role::Admin)]);
	assert_eq!(code(alice.get_workspace(id).await), Some(ErrorCode::NotFound));
	let look = async || Ok(Some(root.get_erasure(&begun.id).await?).filter(|now| now.state == ErasureState::Done));
	let ended = until("the erasure is done", 200, look).await?;
	assert_eq!(ended.new_owner, Some(his.clone()));
	assert_eq!(bob.get_work_item(id, item.id.as_str()).await?.goal, "It stays");
	bob.put_member(id, "cara", &role(Role::Owner)).await?;

	let changes = setup.changes().await?;
	let [record] = changes.as_slice() else { return Err(format!("{changes:?}").into()) };
	let (from_member_id, to_member_id) = (hers.clone(), his.clone());
	let expected =
		OwnerChange { workspace_id: id.clone(), erasure_id: Some(begun.id.clone()), from_member_id, to_member_id };
	assert_eq!(record.owner_change.as_ref(), Some(&expected));
	assert_eq!((record.subject.as_str(), record.operation.as_str()), ("root", "createErasure"));
	assert_eq!((record.target.as_str(), record.outcome), (hers.as_str(), AuditOutcome::Allowed));
	assert!(!record.request_id.is_empty());

	let events = bob.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	let told = |who: &str, field: &str| {
		events.iter().any(|event| match &event.body {
			EventBody::MemberUpdated(it) => it.change.id.as_str() == who && it.change.fields.iter().any(|f| f == field),
			EventBody::WorkspaceUpdated(it) => {
				it.change.id.as_str() == who && it.change.fields.iter().any(|f| f == field)
			}
			_ => false,
		})
	};
	assert!(told(his.as_str(), "role") && told(hers.as_str(), "active") && told(hers.as_str(), "subject"));
	assert!(told(id.as_str(), "owner") && told(id.as_str(), "escalation_contact"));

	assert_eq!(setup.needs("alice").await?, [(alone, Some(ErasureNeed::WholeWorkspace))]);
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_else_can_be_named_and_nothing_changes_then() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, alice, root) = (&setup.id, setup.person("alice"), setup.person("root"));
	for name in ["dan", "eve"] {
		alice.put_member(id, name, &role(Role::Member)).await?;
	}
	alice.remove_member(id, "dan").await?;
	setup.nyxid.revoke("eve");
	let before = (alice.get_workspace(id).await?, setup.active().await?);

	let refused = async |wanted: &CreateErasure| -> Outcome<(Option<ErrorCode>, String)> {
		let error = root.create_erasure(wanted, &random()).await.unwrap_err();
		Ok((error.code(), error.to_string()))
	};
	for (named, why) in [
		("nobody", "no other active member"),
		("dan", "no other active member"),
		("alice", "no other active member"),
		("mem_01jgfj0000e8g9q8q8q8q8q8q8", "no other active member"),
		("eve", "cannot sign in"),
	] {
		let (code, text) = refused(&erase(id, "alice", Some(named))).await?;
		assert_eq!(code, Some(ErrorCode::InvalidRequest), "{named}: {text}");
		assert!(text.contains(why) && text.contains("new_owner"), "{named}: {text}");
	}
	// It is no way to give someone the workspace of a person who does not need it.
	for (who, named) in [("cara", "bob"), ("dan", "bob")] {
		let (code, text) = refused(&erase(id, who, Some(named))).await?;
		assert!(code == Some(ErrorCode::InvalidState) && text.contains("is not an owner"), "{who}: {text}");
	}
	let whole = CreateErasure { erase_workspace: true, ..erase(id, "alice", Some("bob")) };
	assert_eq!(refused(&whole).await?.0, Some(ErrorCode::InvalidRequest));
	let wanted = erase(id, "alice", Some("bob"));
	assert_eq!(code(alice.create_erasure(&wanted, &random()).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(setup.person("bob").create_erasure(&wanted, &random()).await), Some(ErrorCode::Forbidden));

	// Without a clear answer nobody is named.
	setup.nyxid.silence_organizations(true);
	let (code, text) = refused(&wanted).await?;
	assert!(code == Some(ErrorCode::IdentityUnavailable) && text.contains("Try again"), "{text}");
	setup.nyxid.silence_organizations(false);
	setup.nyxid.knows_people(false);
	assert_eq!(refused(&wanted).await?.0, Some(ErrorCode::IdentityUnavailable));
	setup.nyxid.knows_people(true);
	setup.nyxid.allow_roles(false);
	let (code, text) = refused(&wanted).await?;
	assert!(code == Some(ErrorCode::IdentityUnavailable) && text.contains("does not tell"), "{text}");
	setup.nyxid.allow_roles(true);

	// Another owner can do it.
	alice.put_member(id, "cara", &role(Role::Owner)).await?;
	let (code, text) = refused(&wanted).await?;
	assert!(code == Some(ErrorCode::InvalidState) && text.contains("Another owner"), "{text}");
	alice.put_member(id, "cara", &role(Role::Admin)).await?;

	assert_eq!((alice.get_workspace(id).await?, setup.active().await?), before);
	assert_eq!(setup.changes().await?, []);
	assert_eq!(setup.guild.all("erasures").await?, Vec::<Value>::new());
	// An answer from before does not count.
	setup.nyxid.revoke("bob");
	assert_eq!(refused(&wanted).await?.0, Some(ErrorCode::InvalidRequest));
	setup.nyxid.allow("bob");
	setup.erase(&wanted).await?;
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_organization_names_its_owners_itself() -> Outcome {
	const ORG: &str = "org-north";
	let setup = Setup::new(1).await?;
	for (who, role) in [("alice", "admin"), ("bob", "member")] {
		setup.nyxid.set_role(ORG, who, Some(role));
	}
	let (alice, root) = (setup.person("alice"), setup.person("root"));
	let wanted = home(Owner::Organization(ORG.into()), "ORG");
	let made = async || Ok(alice.create_workspace(&wanted, &random()).await.ok());
	let id = until("an admin can create a workspace of the organization", 30, made).await?.id;
	alice.put_member(&id, "bob", &role(Role::Member)).await?;
	let need = setup.needs("alice").await?.into_iter().find(|(of, _)| *of == id);
	assert_eq!(need, Some((id.clone(), Some(ErasureNeed::Removal))));
	let refused = root.create_erasure(&erase(&id, "alice", Some("bob")), &random()).await.unwrap_err();
	assert!(refused.to_string().contains("An organization owns"), "{refused}");
	let refused = root.create_erasure(&erase(&id, "alice", None), &random()).await.unwrap_err();
	assert!(refused.to_string().contains("Remove the person"), "{refused}");
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn owners_who_cannot_sign_in_any_more_do_not_count() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, alice, cara, root) = (&setup.id, setup.person("alice"), setup.person("cara"), setup.person("root"));
	alice.put_member(id, "bob", &role(Role::Owner)).await?;
	for name in ["alice", "bob"] {
		setup.nyxid.revoke(name);
	}
	assert_eq!(setup.needs("alice").await?, [(id.clone(), Some(ErasureNeed::Removal))]);
	let refused = root.create_erasure(&erase(id, "alice", Some("bob")), &random()).await.unwrap_err();
	assert!(refused.to_string().contains("cannot sign in"), "{refused}");
	// Bob made nothing of it his own, so it still belongs to Alice, and he is erased first.
	setup.erase(&erase(id, "bob", Some("cara"))).await?;
	assert_eq!(cara.get_workspace(id).await?.owner, Owner::Person("alice".into()));
	// Cara is an owner now, so she does the rest as any owner does.
	let refused = root.create_erasure(&erase(id, "alice", Some("cara")), &random()).await.unwrap_err();
	assert!(refused.to_string().contains("Another owner"), "{refused}");
	cara.remove_member(id, "alice").await?;
	setup.erase(&erase(id, "alice", None)).await?;
	assert_eq!(setup.changes().await?.len(), 1);
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_new_owner_can_have_a_workspace_with_the_same_prefix() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, bob) = (&setup.id, setup.person("bob"));
	let own = home(Owner::Person("bob".into()), "HOME");
	let his = bob.create_workspace(&own, &random()).await?.id;
	setup.erase(&erase(id, "alice", Some("bob"))).await?;
	let task: CreateWorkItem = serde_json::from_value(json!({ "title": "Test", "goal": "Test" }))?;
	for workspace in [id, &his] {
		assert_eq!(bob.create_work_item(workspace, &task, &random()).await?.key, "HOME-1");
		let now = bob.get_workspace(workspace).await?;
		let named: UpdateWorkspace = serde_json::from_value(json!({ "name": "Renamed" }))?;
		assert_eq!(bob.update_workspace(workspace, now.revision, &named, &random()).await?.name, "Renamed");
	}
	assert_eq!(code(bob.create_workspace(&own, &random()).await), Some(ErrorCode::AlreadyExists));
	// It goes on to the next owner like any other.
	setup.erase(&erase(id, "bob", Some("cara"))).await?;
	assert_eq!(setup.person("cara").get_workspace(id).await?.owner, Owner::Person("cara".into()));
	setup.done().await
}

#[tokio::test(flavor = "multi_thread")]
async fn two_requests_at_once_name_one_owner() -> Outcome {
	let setup = Setup::new(2).await?;
	let roots = setup.guild.replicas.iter().map(|replica| client(&replica.url, &setup.nyxid.person("root")));
	let roots: Vec<Client> = roots.collect();
	let alice = setup.person("alice");
	for round in 0..8 {
		let prefix = format!("R{round}");
		let id = alice.create_workspace(&home(Owner::Person("alice".into()), &prefix), &random()).await?.id;
		for name in ["bob", "cara"] {
			alice.put_member(&id, name, &role(Role::Member)).await?;
		}
		let member = alice.list_members(&id, &PageQuery::default()).await?.items;
		let member = member.iter().find(|member| member.subject == "alice").ok_or("no Alice")?.id.clone();
		let (one, other) = (erase(&id, member.as_str(), Some("bob")), erase(&id, member.as_str(), Some("cara")));
		let (keys, there) = ([random(), random()], &roots);
		let (one, other) =
			tokio::join!(there[0].create_erasure(&one, &keys[0]), there[1].create_erasure(&other, &keys[1]));
		let (one, other) = (one?, other?);
		assert_eq!((&one.id, &one.new_owner), (&other.id, &other.new_owner), "round {round}");
		let members = setup.guild.all("members").await?;
		let here = members.iter().filter(|doc| doc["workspace_id"] == json!(id));
		let owners: Vec<_> =
			here.filter(|doc| doc["member"]["active"] == true && doc["member"]["role"] == "owner").collect();
		assert_eq!(owners.len(), 1, "round {round}");
		assert_eq!(owners[0]["member"]["id"], json!(one.new_owner));
	}
	assert_eq!(setup.changes().await?.len(), 8);
	setup.done().await
}
