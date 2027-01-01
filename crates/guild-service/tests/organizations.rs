//! Workspaces that belong to an organization in NyxID. Its roles there limit what people can do here.

mod support;

use std::{
	collections::BTreeMap,
	time::{Duration, Instant},
};

use guild_client::{
	Client, Held,
	contract::{
		ask::*, common::*, erasure::*, error::ErrorCode, ids::*, inbox::*, lifecycle::Status, operation::StreamQuery,
		org::*, runtime::*, work::*,
	},
};
use mongodb::bson::{Document, doc};
use serde_json::json;
use support::{nyxid::NyxId, *};

const ORG: &str = "org-north";

fn code<T: std::fmt::Debug>(outcome: Result<T, guild_client::Error>) -> Option<ErrorCode> {
	outcome.unwrap_err().code()
}

fn wanted(owner: Owner) -> CreateWorkspace {
	CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner,
		name: "North".into(),
		key_prefix: format!("T{}", &random().to_uppercase()[..8]),
		spend_unit: None,
		limits: WorkspaceLimits::default(),
		external_id: None,
		extensions: Default::default(),
	}
}

fn member(role: Role) -> PutMember {
	PutMember::new("someone", role)
}

struct Setup {
	nyxid: NyxId,
	guild: Guild,
	/// Ann made it, as an admin of the organization.
	workspace: Workspace,
}

impl Setup {
	/// Ann is an admin, Bob a member and Vic a viewer. Eve is not in the organization.
	async fn new(replicas: usize) -> Outcome<Self> {
		Self::with(replicas, vec![]).await
	}

	/// Valkey is gone. So nobody but the replica itself remembers what NyxID said, and only for 2 seconds.
	async fn without_valkey() -> Outcome<Self> {
		let line = Line::to(valkey_port()).await?;
		let url = format!("rediss://localhost:{}", line.port);
		let setup = Self::with(1, vec![("GUILD_VALKEY_URL", url)]).await?;
		line.set(false);
		Ok(setup)
	}

	async fn with(replicas: usize, more: Vec<(&'static str, String)>) -> Outcome<Self> {
		let nyxid = NyxId::start().await?;
		nyxid.allow_roles(true);
		for (who, role) in [("ann", "admin"), ("bob", "member"), ("vic", "viewer")] {
			nyxid.set_role(ORG, who, Some(role));
		}
		let mut guild = Guild::serve(&nyxid).await?;
		guild.settings.push(("GUILD_NYXID_SERVICE_ACCOUNTS", "robot,directory".into()));
		guild.settings.push(("GUILD_NYXID_DIRECTORY_ACCOUNTS", "directory".into()));
		guild.settings.extend(more);
		for _ in 0..replicas {
			guild.add().await?;
		}
		let ann = client(&guild.url, &nyxid.person("ann"));
		let owner = Owner::Organization(ORG.into());
		// A replica finds out soon after its start that NyxID answers.
		let workspace = until("an admin of the organization can create a workspace", 30, async || {
			match ann.create_workspace(&wanted(owner.clone()), &random()).await {
				Ok(made) => Ok(Some(made)),
				Err(error) if matches!(error.code(), Some(ErrorCode::Forbidden | ErrorCode::IdentityUnavailable)) => {
					Ok(None)
				}
				Err(error) => Err(error.into()),
			}
		})
		.await?;
		for replica in &guild.replicas {
			let bob = client(&replica.url, &nyxid.person("bob"));
			let id = &workspace.id;
			until("every replica follows NyxID", 30, async || Ok(bob.get_workspace(id).await.ok())).await?;
		}
		Ok(Self { nyxid, guild, workspace })
	}

	fn person(&self, name: &str) -> Client {
		client(&self.guild.url, &self.nyxid.person(name))
	}

	/// The role changes, and NyxID says so.
	async fn change(&self, who: &str, role: Option<&str>) -> Outcome {
		self.nyxid.set_role(ORG, who, role);
		let what = if role.is_some() { "role_changed" } else { "removed" };
		let (kind, data) = (format!("organization_member.{what}"), json!({ "organization_id": ORG, "user_id": who }));
		let status = self.nyxid.tell(&self.guild.url, &kind, data).await?;
		assert_eq!(status, 204);
		Ok(())
	}

	async fn role_of(&self, name: &str) -> Outcome<Option<Role>> {
		self.role_at(&self.person(name)).await
	}

	async fn role_at(&self, person: &Client) -> Outcome<Option<Role>> {
		let me = person.get_me().await?;
		Ok(me.memberships.into_iter().find(|one| one.workspace_id == self.workspace.id).map(|one| one.role))
	}

	/// Each replica may keep an answer in memory for 2 seconds, so all of them have to say it.
	async fn has_role(&self, name: &str, role: Option<Role>) -> Outcome {
		for replica in &self.guild.replicas {
			let person = client(&replica.url, &self.nyxid.person(name));
			let look = async || Ok((self.role_at(&person).await? == role).then_some(()));
			until(&format!("{name} has the role {role:?}"), 10, look).await?;
		}
		Ok(())
	}

	/// A runtime of the organization with one agent of Bob, to which everyone may give work.
	async fn robot(&self) -> Outcome<(Client, Runtime, Agent)> {
		let (ann, robot) = (self.person("ann"), client(&self.guild.url, &self.nyxid.service("robot")));
		self.nyxid.make_operator("root");
		let runtime = CreateRuntime {
			name: "Robots".into(),
			principal: Some("robot".into()),
			visibility: Some(RuntimeVisibility::Public),
			delivery: Delivery::Stream,
			external_id: None,
		};
		let runtime = self.person("root").create_runtime(&runtime, &random()).await?.runtime;
		let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
		ann.put_connection(&self.workspace.id, &runtime.id, &scopes).await?;
		let agent = robot.put_agent(&self.workspace.id, &runtime.id, "helper", &agent_of("bob")).await?;
		Ok((robot, runtime, agent))
	}

	async fn clean(self) -> Outcome {
		self.guild.clean().await
	}
}

fn agent_of(person: &str) -> PutAgent {
	PutAgent {
		name: "helper".into(),
		description: String::new(),
		model: None,
		owner: NewAgentOwner::Person(person.into()),
		access: Some(AgentAccess::Workspace),
		state: None,
		takes_work: None,
		scopes: None,
		max_concurrent_runs: Some(9),
		capabilities: vec![],
		supports: vec![],
		skills: vec![],
		resources: vec![],
		extensions: Default::default(),
	}
}

fn task(assignee: Option<Assignee>) -> CreateWorkItem {
	let mut task = serde_json::from_value::<CreateWorkItem>(json!({ "title": "Test", "goal": "Hold", "start": true }));
	task.as_mut().expect("the fields that a work item needs").assignee = assignee;
	task.expect("it was just read")
}

#[tokio::test(flavor = "multi_thread")]
async fn people_enter_and_act_by_their_role_in_the_organization() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, guild) = (&setup.workspace.id, &setup.guild);
	let [ann, bob, vic, eve] = ["ann", "bob", "vic", "eve"].map(|name| setup.person(name));
	assert_eq!(setup.workspace.organization_access, Some(OrganizationAccess::Members));

	let place =
		|mine: &MyWorkspaces| mine.workspaces.iter().find(|one| one.id == *id).map(|one| (one.role, one.entered));
	let before = vic.get_my_workspaces().await?;
	assert_eq!((place(&before), before.name.as_deref()), (Some((Role::Viewer, false)), Some("Vic")));
	let theirs = before.organizations.expect("NyxID tells this client");
	let north = MyOrganization { id: ORG.into(), name: Some("The org-north".into()), role: OrganizationRole::Viewer };
	assert_eq!(theirs, [north]);

	vic.get_workspace(id).await?;
	assert_eq!(place(&vic.get_my_workspaces().await?), Some((Role::Viewer, true)));
	assert_eq!(code(vic.create_work_item(id, &task(None), &random()).await), Some(ErrorCode::Forbidden));
	bob.create_work_item(id, &task(None), &random()).await?;
	let new = PutMember::new("Zed", Role::Viewer);
	assert_eq!(code(bob.put_member(id, "zed", &new).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(eve.get_workspace(id).await), Some(ErrorCode::NotFound));
	assert_eq!(place(&eve.get_my_workspaces().await?), None);

	// A role in Guild never goes above the one in the organization.
	assert_eq!(code(ann.put_member(id, "bob", &member(Role::Admin)).await), Some(ErrorCode::InvalidRequest));
	assert_eq!(code(ann.put_member(id, "eve", &member(Role::Viewer)).await), Some(ErrorCode::InvalidRequest));
	setup.nyxid.set_role(ORG, "van", Some("viewer"));
	assert_eq!(code(ann.put_member(id, "van", &member(Role::Member)).await), Some(ErrorCode::InvalidRequest));
	assert_eq!(code(ann.put_member(id, "vic", &member(Role::Admin)).await), Some(ErrorCode::InvalidRequest));
	ann.put_member(id, "bob", &member(Role::Viewer)).await?;
	assert_eq!(setup.role_of("bob").await?, Some(Role::Viewer), "a lower role in Guild counts");

	for person in [&bob, &vic, &eve] {
		let own = person.create_workspace(&wanted(Owner::Organization(ORG.into())), &random()).await;
		assert_eq!(code(own), Some(ErrorCode::Forbidden));
	}
	setup.nyxid.make_operator("root");
	setup.person("root").create_workspace(&wanted(Owner::Organization("org-south".into())), &random()).await?;

	// Nobody asks about a workspace of a person, and it has no such setting.
	let asked = setup.nyxid.checks().len();
	let own = eve.create_workspace(&wanted(Owner::Person("eve".into())), &random()).await?;
	eve.get_workspace(&own.id).await?;
	eve.put_member(&own.id, "bob", &member(Role::Admin)).await?;
	assert_eq!((setup.nyxid.checks().len(), own.organization_access), (asked, None));
	let open = OrganizationAccess::Members;
	let odd = CreateWorkspace { organization_access: Some(open), ..wanted(Owner::Person("eve".into())) };
	assert_eq!(code(eve.create_workspace(&odd, &random()).await), Some(ErrorCode::InvalidRequest));
	let odd = UpdateWorkspace { organization_access: Some(open), ..Default::default() };
	let refused = eve.update_workspace(&own.id, own.revision, &odd, &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::InvalidRequest));
	check_records(guild).await?;
	setup.clean().await
}

/// It belongs to the organization, so nobody inherits it and nobody has to be named.
#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_of_an_organization_stays_there_when_an_owner_goes() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	for name in ["cat", "dora", "abe", "eli"] {
		setup.nyxid.set_role(ORG, name, Some("admin"));
	}
	let [ann, bob, cat, dora] = ["ann", "bob", "cat", "dora"].map(|name| setup.person(name));
	for (name, held) in [("cat", Role::Owner), ("eli", Role::Owner), ("dora", Role::Admin)] {
		ann.put_member(id, name, &member(held)).await?;
	}
	// Its admins there keep what they can do here.
	dora.put_member(id, "abe", &member(Role::Admin)).await?;
	dora.put_member(id, "abe", &member(Role::Member)).await?;
	dora.put_member(id, "abe", &member(Role::Admin)).await?;
	dora.remove_member(id, "abe").await?;
	assert_eq!(code(dora.put_member(id, "abe", &member(Role::Owner)).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(bob.put_member(id, "abe", &member(Role::Viewer)).await), Some(ErrorCode::Forbidden));

	let (robot, runtime, _) = setup.robot().await?;
	let house = PutAgent { owner: NewAgentOwner::Workspace, ..agent_of("bob") };
	let house = robot.put_agent(id, &runtime.id, "house", &house).await?;
	let named = ann.replace_owner(id, "ann", "cat").await;
	assert_eq!(code(named), Some(ErrorCode::InvalidRequest));
	ann.remove_member(id, "ann").await?;
	cat.put_member(id, "eli", &member(Role::Member)).await?;
	assert_eq!(cat.get_workspace(id).await?.owner, Owner::Organization(ORG.into()));
	assert_eq!(robot.as_runtime(&runtime.id).get_agent(id, &house.id, &AgentQuery::default()).await?, house);

	// An older version left the setting out, and that meant that people are invited one by one.
	setup
		.guild
		.edit("workspaces", id.as_str(), |doc| {
			doc["workspace"].as_object_mut().unwrap().remove("organization_access");
		})
		.await?;
	assert_eq!(cat.get_workspace(id).await?.organization_access, Some(OrganizationAccess::InviteOnly));
	setup.nyxid.set_role(ORG, "moe", Some("member"));
	assert_eq!(code(setup.person("moe").get_workspace(id).await), Some(ErrorCode::NotFound));
	check_records(&setup.guild).await?;
	setup.clean().await
}

/// A page that goes by the stored role would offer what Guild refuses.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_shows_the_role_that_counts() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let ann = setup.person("ann");
	type Shown = (Role, Option<Role>, bool);
	let listed = async || -> Outcome<BTreeMap<String, Shown>> {
		let all = ann.list_members(id, &PageQuery::default()).await?.items;
		Ok(all.into_iter().map(|one| (one.subject, (one.role, one.effective_role, one.active))).collect())
	};
	setup.person("vic").get_workspace(id).await?;
	let first = listed().await?;
	assert_eq!(first["ann"], (Role::Owner, Some(Role::Owner), true));
	assert_eq!(first["bob"], (Role::Member, Some(Role::Member), true));
	assert_eq!(first["vic"], (Role::Member, Some(Role::Viewer), true));

	setup.change("bob", Some("viewer")).await?;
	setup.has_role("bob", Some(Role::Viewer)).await?;
	assert_eq!(listed().await?["bob"], (Role::Member, Some(Role::Viewer), true));
	setup.change("bob", None).await?;
	setup.has_role("bob", None).await?;
	assert_eq!(listed().await?["bob"], (Role::Member, None, true), "they have no access, and the record stays");
	setup.change("bob", Some("member")).await?;
	setup.has_role("bob", Some(Role::Member)).await?;
	assert_eq!(listed().await?["bob"], first["bob"]);

	// Whoever changes a member sees it too.
	let same = ann.put_member(id, "vic", &PutMember::new("Vic", Role::Member)).await?;
	assert_eq!((same.role, same.effective_role), (Role::Member, Some(Role::Viewer)));
	let lower = ann.put_member(id, "bob", &member(Role::Viewer)).await?;
	assert_eq!((lower.role, lower.effective_role), (Role::Viewer, Some(Role::Viewer)));
	ann.remove_member(id, "vic").await?;
	assert_eq!(listed().await?["vic"], (Role::Member, None, false));

	// NyxID gets one question for a whole page, however many are on it.
	for n in 0..20 {
		let name = format!("crowd-{n}");
		setup.nyxid.set_role(ORG, &name, Some("member"));
		ann.put_member(id, &name, &member(Role::Member)).await?;
	}
	for n in 0..20 {
		setup.change(&format!("crowd-{n}"), Some("viewer")).await?;
	}
	// A replica may keep an answer in memory for 2 seconds.
	tokio::time::sleep(Duration::from_millis(2500)).await;
	let before = setup.nyxid.checks().len();
	let roles = listed().await?;
	let lowered = roles.values().filter(|one| **one == (Role::Member, Some(Role::Viewer), true)).count();
	assert_eq!(lowered, 20);
	let asked = setup.nyxid.checks().split_off(before);
	assert!(asked.iter().sum::<usize>() >= 20 && asked.len() <= 2, "{asked:?}");
	check_records(&setup.guild).await?;
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_role_counts_at_once_with_an_event_and_within_a_minute_without() -> Outcome {
	let setup = Setup::new(2).await?;
	let id = &setup.workspace.id;
	let bob = setup.person("bob");
	let first = bob.get_me().await?.memberships.remove(0).member_id;
	setup.change("bob", Some("viewer")).await?;
	setup.has_role("bob", Some(Role::Viewer)).await?;
	assert_eq!(code(bob.create_work_item(id, &task(None), &random()).await), Some(ErrorCode::Forbidden));
	setup.change("bob", Some("member")).await?;
	setup.has_role("bob", Some(Role::Member)).await?;
	bob.create_work_item(id, &task(None), &random()).await?;
	setup.change("bob", None).await?;
	setup.has_role("bob", None).await?;
	assert_eq!(code(bob.get_workspace(id).await), Some(ErrorCode::NotFound));
	let listed = setup.person("ann").list_members(id, &PageQuery::default()).await?;
	assert!(listed.items.iter().any(|one| one.id == first && one.active), "the record stays");
	setup.change("bob", Some("member")).await?;
	setup.has_role("bob", Some(Role::Member)).await?;
	assert_eq!(bob.get_me().await?.memberships.remove(0).member_id, first);

	// NyxID's event got lost.
	setup.nyxid.set_role(ORG, "bob", None);
	let changed = Instant::now();
	until("the role counts without an event", 70, async || {
		let answers = futures_util::future::join_all(
			setup
				.guild
				.replicas
				.iter()
				.map(async |replica| client(&replica.url, &setup.nyxid.person("bob")).get_workspace(id).await),
		);
		Ok(answers.await.iter().all(Result::is_err).then_some(()))
	})
	.await?;
	assert!(changed.elapsed() < Duration::from_secs(60), "it took {:?}", changed.elapsed());
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn open_streams_follow_the_role() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let [ann, bob] = ["ann", "bob"].map(|name| setup.person(name));
	let (robot, runtime, agent) = setup.robot().await?;
	let mut watching = bob.stream_events(id, &StreamQuery::default()).await?;
	let mut working = robot.stream_runtime_events(&runtime.id).await?;
	let to_agent = task(Some(Assignee::Agent(agent.id.clone())));
	let later = CreateWorkItem { start: false, ..to_agent.clone() };
	let hidden = ann.create_work_item(id, &later, &random()).await?;
	let seen = ann.create_work_item(id, &to_agent, &random()).await?;
	for stream in [&mut watching, &mut working] {
		while next(stream, 20).await?.ok_or("it ended")?.subject != seen.id.as_str() {}
	}

	setup.change("bob", None).await?;
	setup.has_role("bob", None).await?;
	// A stream looks again after 4 seconds.
	tokio::time::sleep(Duration::from_secs(5)).await;
	assert_eq!(code(ann.create_work_item(id, &to_agent, &random()).await), Some(ErrorCode::InvalidRequest));
	ann.start_work_item(id, &hidden.id, &random()).await?;
	while let Some(event) = next(&mut watching, 40).await? {
		assert_ne!(event.subject, hidden.id.as_str(), "someone who left still reads");
	}
	let worker = robot.as_agent(&agent.id);
	let refused = worker.claim_work_item(id, &hidden.id, &claim(None), &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::Forbidden));

	setup.change("bob", Some("member")).await?;
	setup.has_role("bob", Some(Role::Member)).await?;
	tokio::time::sleep(Duration::from_secs(5)).await;
	let later = ann.create_work_item(id, &to_agent, &random()).await?;
	loop {
		let event = next(&mut working, 40).await?.ok_or("the stream of the runtime ended")?;
		assert_ne!(event.subject, hidden.id.as_str(), "the agent of someone who left still hears of work");
		if event.subject == later.id.as_str() {
			break;
		}
	}
	worker.claim_work_item(id, &hidden.id, &claim(None), &random()).await?;
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn silence_of_nyxid_lets_nobody_in_and_takes_nothing_away() -> Outcome {
	let mut setup = Setup::new(1).await?;
	let id = setup.workspace.id.clone();
	let [ann, bob, eve] = ["ann", "bob", "eve"].map(|name| setup.person(name));
	let own = eve.create_workspace(&wanted(Owner::Person("eve".into())), &random()).await?;
	let mut watching = bob.stream_events(&id, &StreamQuery::default()).await?;
	bob.get_workspace(&id).await?;
	setup.nyxid.silence_organizations(true);
	// What it said a moment ago still counts for reading, but nobody gets new rights on it.
	bob.get_workspace(&id).await?;
	let refused = ann.put_member(&id, "bob", &member(Role::Viewer)).await;
	assert_eq!(code(refused), Some(ErrorCode::IdentityUnavailable));
	setup.change("bob", Some("member")).await?;
	let silent = async || match bob.get_workspace(&id).await {
		Ok(_) => Ok(None),
		Err(error) => Ok(Some(error.code())),
	};
	assert_eq!(until("the old answer is cleared", 10, silent).await?, Some(ErrorCode::IdentityUnavailable));
	eve.get_workspace(&own.id).await?;
	assert_eq!(code(bob.get_me().await), Some(ErrorCode::IdentityUnavailable));

	// A replica that starts now also knows that NyxID has a say.
	setup.guild.add().await?;
	let newest = client(&setup.guild.replicas[1].url, &setup.nyxid.person("bob"));
	for _ in 0..20 {
		assert_eq!(code(newest.get_workspace(&id).await), Some(ErrorCode::IdentityUnavailable));
		tokio::time::sleep(Duration::from_millis(300)).await;
	}

	setup.nyxid.silence_organizations(false);
	bob.get_workspace(&id).await?;
	let made = bob.create_work_item(&id, &task(None), &random()).await?;
	while next(&mut watching, 40).await?.ok_or("the stream ended with NyxID's silence")?.subject != made.id.as_str() {}
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn without_nyxids_approval_the_old_rule_holds() -> Outcome {
	let nyxid = NyxId::start().await?;
	nyxid.set_role(ORG, "ann", Some("admin"));
	nyxid.make_operator("root");
	let mut guild = Guild::serve(&nyxid).await?;
	guild.add().await?;
	let [ann, root] = ["ann", "root"].map(|name| client(&guild.url, &nyxid.person(name)));
	let north = || wanted(Owner::Organization(ORG.into()));
	until("the replica says that nobody is asked", 20, async || {
		Ok((guild.logged("does not tell this client who belongs to an organization") > 0).then_some(()))
	})
	.await?;
	assert_eq!(code(ann.create_workspace(&north(), &random()).await), Some(ErrorCode::Forbidden));
	let made = root.create_workspace(&north(), &random()).await?;
	assert_eq!(code(ann.get_workspace(&made.id).await), Some(ErrorCode::NotFound));
	root.put_member(&made.id, "ann", &member(Role::Admin)).await?;
	ann.get_workspace(&made.id).await?;
	assert!(ann.get_my_workspaces().await?.organizations.is_none());

	nyxid.allow_roles(true);
	until("Guild notices the approval", 100, async || Ok(ann.create_workspace(&north(), &random()).await.ok())).await?;
	assert_eq!(code(root.get_workspace(&made.id).await), Some(ErrorCode::NotFound), "Guild's list counts alone");
	// It never goes back. Whoever took the approval away did not say that everyone may come in.
	nyxid.allow_roles(false);
	until("the last answers end", 70, async || match ann.get_workspace(&made.id).await {
		Ok(_) => Ok(None),
		Err(error) if error.code() == Some(ErrorCode::IdentityUnavailable) => Ok(Some(())),
		Err(error) => Err(error.into()),
	})
	.await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn whoever_an_admin_removed_stays_out() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let [ann, bob, cat] = ["ann", "bob", "cat"].map(|name| setup.person(name));
	let first = bob.get_me().await?.memberships.remove(0).member_id;
	ann.remove_member(id, "bob").await?;
	assert_eq!(code(bob.get_workspace(id).await), Some(ErrorCode::NotFound));
	assert!(bob.get_my_workspaces().await?.workspaces.is_empty());
	let back = ann.put_member(id, "bob", &member(Role::Member)).await?;
	assert_eq!(back.id, first);
	bob.get_workspace(id).await?;

	let closed = UpdateWorkspace { organization_access: Some(OrganizationAccess::InviteOnly), ..Default::default() };
	let now = ann.get_workspace(id).await?.revision;
	ann.update_workspace(id, now, &closed, &random()).await?;
	setup.nyxid.set_role(ORG, "cat", Some("member"));
	assert_eq!(code(cat.get_workspace(id).await), Some(ErrorCode::NotFound));
	bob.get_workspace(id).await?;
	ann.put_member(id, "cat", &member(Role::Member)).await?;
	cat.get_workspace(id).await?;
	setup.clean().await
}

/// Everyone in the organization can enter, and any request does it. So whoever leaves has to stay out, or their next
/// look would bring them back.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_leaves_an_open_workspace_stays_out() -> Outcome {
	let setup = Setup::new(2).await?;
	let id = &setup.workspace.id;
	let [ann, bob, moe] = ["ann", "bob", "moe"].map(|name| setup.person(name));
	let first = bob.get_me().await?.memberships.remove(0).member_id;
	bob.remove_member(id, "bob").await?;
	bob.remove_member(id, "bob").await?;
	// Moe never came in, and does not want to.
	setup.nyxid.set_role(ORG, "moe", Some("member"));
	moe.remove_member(id, "moe").await?;
	for (name, person) in [("bob", &bob), ("moe", &moe)] {
		assert_eq!(code(person.get_workspace(id).await), Some(ErrorCode::NotFound), "{name}");
		assert_eq!(person.get_my_workspaces().await?.workspaces, [], "{name}");
	}
	let members = ann.list_members(id, &PageQuery::default()).await?.items;
	let away: Vec<_> = members.iter().filter(|one| !one.active).map(|one| &*one.subject).collect();
	assert_eq!(away, ["bob", "moe"]);

	let link = ann.create_invitation(id, &CreateInvitation { role: Role::Member }, &random()).await?;
	let token = InvitationToken { token: link.token };
	let back = bob.accept_invitation(id, &link.invitation.id, &token, &random()).await?;
	assert_eq!((back.id, back.active), (first, true));
	// Eve is not in the organization and never was here, so there is nothing to leave.
	assert_eq!(code(setup.person("eve").remove_member(id, "eve").await), Some(ErrorCode::NotFound));
	setup.clean().await
}

/// Leaving takes a right away and needs none, so nothing that NyxID says about the person can stand in the way.
#[tokio::test(flavor = "multi_thread")]
async fn everyone_can_leave_whatever_nyxid_says_about_them() -> Outcome {
	let setup = Setup::new(2).await?;
	let (id, ann) = (&setup.workspace.id, setup.person("ann"));
	let mut people = vec![];
	for stored in [Role::Viewer, Role::Member, Role::Admin, Role::Owner] {
		for (said, most) in [
			(Some("admin"), Some(Role::Owner)),
			(Some("member"), Some(Role::Member)),
			(Some("viewer"), Some(Role::Viewer)),
			(None, None),
		] {
			let name = format!("{stored:?}-{}", said.unwrap_or("nobody")).to_lowercase();
			setup.nyxid.set_role(ORG, &name, Some("admin"));
			ann.put_member(id, &name, &member(stored)).await?;
			setup.change(&name, said).await?;
			people.push((name, most.map(|most| most.min(stored))));
		}
	}
	let mut refused = vec![];
	for (name, counts) in &people {
		setup.has_role(name, *counts).await?;
		let person = setup.person(name);
		for _ in 0..2 {
			let answer = person.remove_member(id, name).await;
			refused.extend(answer.err().map(|error| format!("{name}: {error}")));
		}
	}
	assert!(refused.is_empty(), "{refused:#?}");
	for (name, _) in &people {
		assert_eq!(code(setup.person(name).get_workspace(id).await), Some(ErrorCode::NotFound), "{name}");
	}
	let all = PageQuery { limit: Some(200), cursor: None };
	let members = ann.list_members(id, &all).await?.items;
	let active: Vec<_> = members.iter().filter(|one| one.active).map(|one| &*one.subject).collect();
	assert_eq!((active, members.len()), (vec!["ann", "bob"], people.len() + 2));
	// The record names who did it.
	let audit = ann.list_audit(id, &all).await?.items;
	let left = audit.iter().filter(|record| record.operation == "removeMember" && record.fields == ["active"]);
	let mut left: Vec<_> = left.map(|record| (record.outcome, record.subject.clone())).collect();
	left.sort_by(|one, other| one.1.cmp(&other.1));
	let mut expected: Vec<_> = people.iter().map(|(name, _)| (AuditOutcome::Allowed, name.clone())).collect();
	expected.sort_by(|one, other| one.1.cmp(&other.1));
	assert_eq!(left, expected);
	setup.clean().await
}

/// Whatever hangs on the person ends as always, and nobody asks NyxID for it.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_leaves_while_nyxid_is_silent_leaves_nothing_open() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, ann, bob) = (&setup.workspace.id, setup.person("ann"), setup.person("bob"));
	setup.nyxid.set_role(ORG, "bob", Some("admin"));
	ann.put_member(id, "bob", &member(Role::Owner)).await?;
	let of = async |name: &str| {
		let members = ann.list_members(id, &PageQuery::default()).await?.items;
		Outcome::Ok(members.into_iter().find(|one| one.subject == name).ok_or("they are a member")?.id)
	};
	let (a, b) = (of("ann").await?, of("bob").await?);
	let (robot, _, agent) = setup.robot().await?;
	let helpers = robot.as_agent(&agent.id);
	let work = ann.create_work_item(id, &task(Some(Assignee::Agent(agent.id.clone()))), &random()).await?.id;
	let run = helpers.claim_work_item(id, &work, &claim(None), &random()).await?;
	let his = ann.create_work_item(id, &task(Some(Assignee::Member(b.clone()))), &random()).await?.id;
	let question = |to: Party| CreateAsk {
		to,
		text: "Which way?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let asked = ann.create_ask(id, &work, &question(Party::Member(b.clone())), &random()).await?;
	let to_agent = ann.create_ask(id, &his, &question(Party::Agent(agent.id.clone())), &random()).await?;
	let daily = json!({ "name": "Daily", "source": { "type": "webhook" }, "template": { "title": "T", "goal": "G" } });
	let trigger = bob.create_trigger(id, &serde_json::from_value(daily)?, &random()).await?.trigger.id;
	let now = ann.get_workspace(id).await?.revision;
	let contact = UpdateWorkspace { escalation_contact: Some(b.clone()), ..Default::default() };
	ann.update_workspace(id, now, &contact, &random()).await?;

	setup.nyxid.silence_organizations(true);
	setup.change("bob", Some("viewer")).await?;
	let silent = async || match bob.get_workspace(id).await {
		Ok(_) => Ok(None),
		Err(error) => Ok(Some(error.code())),
	};
	assert_eq!(until("the old answer is cleared", 10, silent).await?, Some(ErrorCode::IdentityUnavailable));
	bob.remove_member(id, "bob").await?;
	// To put someone else out still needs a role that NyxID confirms.
	assert_eq!(code(ann.remove_member(id, "bob").await), Some(ErrorCode::IdentityUnavailable));
	setup.nyxid.silence_organizations(false);

	assert_eq!(ann.get_workspace(id).await?.escalation_contact, a, "an owner takes over");
	assert_eq!(ann.get_agent(id, &agent.id, &Default::default()).await?.state, AgentState::Archived);
	assert_eq!(ann.get_run(id, &run.run.id).await?.state, RunState::Revoked);
	for one in [asked, to_agent] {
		let now = ann.get_ask(id, &one.id).await?;
		assert_eq!((now.state, now.escalated_from), (AskState::Canceled, None), "she asked it herself");
	}
	let off = ann.get_trigger(id, &trigger).await?.switched_off.ok_or("it is off")?;
	assert_eq!((off.reason, off.by), (OffReason::OriginatorGone, Some(Actor::Member(b))));
	setup.clean().await
}

/// A stop holds back almost every change, and leaving is none of them, also when NyxID says no role.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_leaves_a_stopped_workspace_while_nyxid_is_silent() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, ann, bob) = (&setup.workspace.id, setup.person("ann"), setup.person("bob"));
	setup.nyxid.make_operator("root");
	let why = StopWorkspace { reason: "It is looked into".into() };
	let stop = setup.person("root").stop_workspace(id, &why).await?.stopped;
	setup.nyxid.silence_organizations(true);
	setup.change("bob", Some("member")).await?;
	let silent = async || match bob.get_workspace(id).await {
		Ok(_) => Ok(None),
		Err(error) => Ok(Some(error.code())),
	};
	assert_eq!(until("the old answer is cleared", 10, silent).await?, Some(ErrorCode::IdentityUnavailable));
	bob.remove_member(id, "bob").await?;
	setup.nyxid.silence_organizations(false);

	assert_eq!(code(bob.get_workspace(id).await), Some(ErrorCode::NotFound));
	let members = ann.list_members(id, &PageQuery::default()).await?.items;
	assert!(members.iter().any(|one| one.subject == "bob" && !one.active), "{members:?}");
	assert_eq!(ann.get_workspace(id).await?.stopped, Some(stop), "it is stopped as before");
	setup.clean().await
}

/// Who counts as another owner is the same for whoever leaves and for whoever is removed.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_owner_makes_someone_else_an_owner_first() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, ann, cat) = (&setup.workspace.id, setup.person("ann"), setup.person("cat"));
	let stays = async |person: &Client, name: &str| match person.remove_member(id, name).await {
		Err(guild_client::Error::Refused(refusal)) => {
			assert_eq!(refusal.problem.code, ErrorCode::InvalidState, "{name}");
			let says = refusal.problem.detail;
			assert!(says.contains("Make someone else an owner first"), "{name}: {says}");
			Outcome::Ok(())
		}
		other => Err(format!("{name}: {other:?}").into()),
	};
	stays(&ann, "ann").await?;
	setup.nyxid.set_role(ORG, "cat", Some("admin"));
	ann.put_member(id, "cat", &member(Role::Owner)).await?;
	// Cat is an owner here, whatever role she has in the organization now.
	setup.change("cat", None).await?;
	setup.has_role("cat", None).await?;
	ann.remove_member(id, "ann").await?;
	stays(&cat, "cat").await?;
	setup.change("cat", Some("viewer")).await?;
	setup.has_role("cat", Some(Role::Viewer)).await?;
	stays(&cat, "cat").await?;
	// An admin of the organization takes over, and then she can go.
	ann.recover_workspace(id).await?;
	cat.remove_member(id, "cat").await?;
	stays(&ann, "ann").await?;
	setup.clean().await
}

/// Leaving and coming back is no way around what someone else said.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_admin_switched_off_stays_off_when_its_owner_leaves() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, ann, bob) = (&setup.workspace.id, setup.person("ann"), setup.person("bob"));
	let (robot, runtime, agent) = setup.robot().await?;
	let daily = json!({ "name": "Daily", "source": { "type": "webhook" }, "template": { "title": "T", "goal": "G" } });
	let trigger = bob.create_trigger(id, &serde_json::from_value(daily)?, &random()).await?.trigger.id;
	let switch_agent = async |who: &Client, enabled| {
		let now = ann.get_agent(id, &agent.id, &Default::default()).await?.revision;
		who.update_agent(id, &agent.id, now, &UpdateAgent { enabled }, &random()).await
	};
	let switch_trigger = async |who: &Client, enabled| {
		let now = ann.get_trigger(id, &trigger).await?.revision;
		who.update_trigger(
			id,
			&trigger,
			now,
			&serde_json::from_value(json!({ "enabled": enabled })).unwrap(),
			&random(),
		)
		.await
	};
	switch_agent(&ann, false).await?;
	switch_trigger(&ann, false).await?;
	setup.change("bob", None).await?;
	setup.has_role("bob", None).await?;
	bob.remove_member(id, "bob").await?;

	setup.change("bob", Some("member")).await?;
	ann.put_member(id, "bob", &member(Role::Member)).await?;
	let back = robot.put_agent(id, &runtime.id, "helper", &agent_of("bob")).await?;
	assert_eq!((back.state, back.switched_off.map(|off| off.reason)), (AgentState::Active, Some(OffReason::Admin)));
	assert_eq!(code(switch_agent(&bob, true).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(switch_trigger(&bob, true).await), Some(ErrorCode::Forbidden));
	let off = ann.get_trigger(id, &trigger).await?.switched_off.map(|off| off.reason);
	assert_eq!(off, Some(OffReason::Admin));
	assert!(switch_agent(&ann, true).await?.enabled);
	assert!(switch_trigger(&ann, true).await?.enabled);
	setup.clean().await
}

impl Setup {
	/// Removes the person, and then erases them. Returns their old id too.
	async fn erase(&self, name: &str) -> Outcome<(MemberId, ErasureId)> {
		self.nyxid.make_operator("root");
		let (workspace_id, member) = (self.workspace.id.clone(), name.to_owned());
		let members = self.person("ann").list_members(&workspace_id, &PageQuery::default()).await?.items;
		let old = members.into_iter().find(|one| one.subject == name).ok_or("they are a member")?.id;
		self.person("ann").remove_member(&workspace_id, name).await?;
		let wanted = CreateErasure { workspace_id, member, erase_text: false, erase_workspace: false, new_owner: None };
		Ok((old, self.person("root").create_erasure(&wanted, &random()).await?.id))
	}

	async fn is_erased(&self, id: &ErasureId) -> Outcome<bool> {
		Ok(self.person("root").get_erasure(id).await?.state == ErasureState::Done)
	}

	async fn records_of(&self, name: &str) -> Outcome<usize> {
		let find = FindPersonRecords { subject: name.into(), limit: None, cursor: None };
		Ok(self.person("root").find_person_records(&find).await?.items.len())
	}
}

/// An erasure takes the person out of their member record, and not the decision of the admin who removed them.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_was_erased_stays_out_until_an_admin_adds_them() -> Outcome {
	let setup = Setup::new(2).await?;
	let (id, ann, picker) =
		(&setup.workspace.id, setup.person("ann"), client(&setup.guild.url, &setup.nyxid.service("directory")));
	let link = ann.create_invitation(id, &CreateInvitation { role: Role::Member }, &random()).await?;
	let token = InvitationToken { token: link.token };
	let join = async || setup.person("moe").accept_invitation(id, &link.invitation.id, &token, &random()).await;
	setup.nyxid.set_role(ORG, "moe", Some("member"));
	setup.nyxid.set_role(ORG, "dora", Some("admin"));
	let gone = ["bob", "moe", "dora"];
	let mut erasures = vec![];
	for name in gone {
		setup.person(name).get_workspace(id).await?;
		erasures.push((name, setup.erase(name).await?));
	}
	let stays_out = async || {
		for (name, _) in &erasures {
			for replica in &setup.guild.replicas {
				let person = client(&replica.url, &setup.nyxid.person(name));
				assert_eq!(code(person.get_workspace(id).await), Some(ErrorCode::NotFound));
				assert_eq!(code(person.create_work_item(id, &task(None), &random()).await), Some(ErrorCode::NotFound));
				assert_eq!(person.get_me().await?.memberships, []);
				assert_eq!(person.get_my_workspaces().await?.workspaces, []);
			}
			let about = FindWorkspaces { subject: (*name).into(), organization_ids: vec![ORG.into()] };
			assert_eq!(picker.find_workspaces(&about).await?.workspaces, []);
			assert_eq!(setup.records_of(name).await?, 0);
		}
		Outcome::Ok(())
	};
	stays_out().await?;
	// It would remove what they do here from now on.
	assert_eq!(code(ann.put_member(id, "bob", &member(Role::Member)).await), Some(ErrorCode::InvalidState));
	assert_eq!(code(join().await), Some(ErrorCode::InvalidState));
	assert_eq!(code(setup.person("dora").recover_workspace(id).await), Some(ErrorCode::InvalidState));
	for (_, (_, erasure)) in &erasures {
		assert!(!setup.is_erased(erasure).await?);
		setup.guild.age_erasure(erasure).await?;
		until("the erasure is done", 60, async || Ok(setup.is_erased(erasure).await?.then_some(()))).await?;
	}
	stays_out().await?;

	// What stays says neither who they are nor who they were here.
	let marks = setup.guild.all("kept_out").await?;
	assert_eq!(marks.len(), gone.len());
	for mark in &marks {
		assert_eq!(mark.as_object().unwrap().len(), 2, "{mark}");
		assert_eq!(mark["workspace_id"], id.as_str());
		assert_eq!(mark["mark"].as_str().unwrap().len(), 44, "it is a hash");
	}
	// Everyone else in the organization still enters.
	setup.person("vic").get_workspace(id).await?;

	let bob = ann.put_member(id, "bob", &member(Role::Member)).await?;
	let back = [("bob", bob), ("moe", join().await?), ("dora", setup.person("dora").recover_workspace(id).await?)];
	for ((name, member), (_, (old, _))) in back.iter().zip(&erasures) {
		assert_ne!(&member.id, old, "{name} is someone new here");
		setup.person(name).get_workspace(id).await?;
	}
	assert_eq!(setup.guild.all("kept_out").await?, Vec::<serde_json::Value>::new());
	check_records(&setup.guild).await?;
	setup.clean().await
}

/// The marks of a workspace go with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_that_goes_leaves_no_mark() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, ann) = (&setup.workspace.id, setup.person("ann"));
	let (_, erasure) = setup.erase("bob").await?;
	setup.guild.age_erasure(&erasure).await?;
	until("the erasure is done", 60, async || Ok(setup.is_erased(&erasure).await?.then_some(()))).await?;
	assert_eq!(setup.guild.all("kept_out").await?.len(), 1);
	let me = ann.get_me().await?.memberships.remove(0).member_id;
	let whole = CreateErasure {
		workspace_id: id.clone(),
		member: me.to_string(),
		erase_text: false,
		erase_workspace: true,
		new_owner: None,
	};
	setup.person("root").create_erasure(&whole, &random()).await?;
	let marks = async || Ok(setup.guild.all("kept_out").await?.is_empty().then_some(()));
	until("the mark is gone", 60, marks).await?;
	setup.clean().await
}

/// A replica of an older version does not know the mark and lets the person in while their erasure runs.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_does_not_end_while_the_person_is_back() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, ann, bob) = (&setup.workspace.id, setup.person("ann"), setup.person("bob"));
	let (old, first) = setup.erase("bob").await?;
	let marks = setup.guild.data().await?.collection::<mongodb::bson::Document>("kept_out");
	assert_eq!(marks.delete_many(mongodb::bson::doc! {}).await?.deleted_count, 1);
	bob.get_workspace(id).await?;
	let ask = json!({ "to": { "type": "member", "id": bob.get_me().await?.memberships[0].member_id }, "text": "?" });
	let item = ann.create_work_item(id, &task(None), &random()).await?;
	ann.create_ask(id, &item.id, &serde_json::from_value(ask)?, &random()).await?;
	setup.guild.age_erasure(&first).await?;
	tokio::time::sleep(Duration::from_secs(12)).await;
	assert!(!setup.is_erased(&first).await?, "it says that nothing is left of someone who is a member");
	assert_eq!(bob.list_inbox(&InboxQuery::default()).await?.items.len(), 1, "it took what they have now");
	assert_eq!(setup.records_of("bob").await?, 1);

	let (new, second) = setup.erase("bob").await?;
	assert_ne!(old, new);
	setup.guild.age_erasure(&second).await?;
	for erasure in [&first, &second] {
		until("the erasure is done", 60, async || Ok(setup.is_erased(erasure).await?.then_some(()))).await?;
	}
	assert_eq!(code(bob.get_workspace(id).await), Some(ErrorCode::NotFound));
	assert_eq!(setup.records_of("bob").await?, 0);
	check_records(&setup.guild).await?;
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_of_the_organization_can_always_take_over() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let [ann, bob, dora, eve] = ["ann", "bob", "dora", "eve"].map(|name| setup.person(name));
	// Something waits for Ann, and then she is gone.
	let made = ann.create_work_item(id, &task(None), &random()).await?;
	let to = json!({ "type": "member", "id": setup.workspace.escalation_contact });
	let ask = serde_json::from_value(json!({ "to": to, "text": "Which one?" }))?;
	let ask = bob.create_ask(id, &made.id, &ask, &random()).await?;
	assert_eq!(ann.list_inbox(&InboxQuery::default()).await?.items.len(), 1);
	setup.change("ann", None).await?;
	setup.has_role("ann", None).await?;
	assert_eq!(ann.list_inbox(&InboxQuery::default()).await?.items, [], "an inbox does not outlast the access");
	setup.nyxid.set_role(ORG, "dora", Some("admin"));
	assert_eq!(code(bob.recover_workspace(id).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(eve.recover_workspace(id).await), Some(ErrorCode::NotFound));
	dora.get_workspace(id).await?;
	assert_eq!(setup.role_of("dora").await?, Some(Role::Member), "nobody becomes an owner by entering");

	let owner = dora.recover_workspace(id).await?;
	assert_eq!((owner.role, owner.active), (Role::Owner, true));
	assert_eq!(dora.recover_workspace(id).await?, owner, "it can be repeated");
	assert_eq!(dora.get_workspace(id).await?.escalation_contact, owner.id);
	let moved = dora.get_ask(id, &ask.id).await?;
	assert_eq!(moved.to, Party::Member(owner.id.clone()));
	dora.put_member(id, "bob", &member(Role::Viewer)).await?;

	// Also after an admin of Guild removed them.
	setup.change("ann", Some("admin")).await?;
	setup.has_role("ann", Some(Role::Owner)).await?;
	ann.remove_member(id, "dora").await?;
	assert_eq!(code(dora.get_workspace(id).await), Some(ErrorCode::NotFound));
	assert_eq!(dora.recover_workspace(id).await?.id, owner.id);
	let own = eve.create_workspace(&wanted(Owner::Person("eve".into())), &random()).await?;
	assert_eq!(code(ann.recover_workspace(&own.id).await), Some(ErrorCode::NotFound));
	check_records(&setup.guild).await?;
	setup.clean().await
}

/// The role in the organization limits a link, for its maker and for whoever accepts it.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_gives_no_more_than_the_organization_allows() -> Outcome {
	let setup = Setup::new(2).await?;
	let (id, ann) = (&setup.workspace.id, setup.person("ann"));
	let link = async |maker: &Client, role| {
		Outcome::Ok(maker.create_invitation(id, &CreateInvitation { role }, &random()).await?)
	};
	let token = |link: &NewInvitation| InvitationToken { token: link.token.clone() };
	let accept = async |who: &str, link: &NewInvitation| {
		setup.person(who).accept_invitation(id, &link.invitation.id, &token(link), &random()).await
	};
	for (who, role) in [("max", "admin"), ("moe", "member"), ("vera", "viewer")] {
		setup.nyxid.set_role(ORG, who, Some(role));
	}
	let for_admin = link(&ann, Role::Admin).await?;
	assert_eq!(code(accept("eve", &for_admin).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(accept("moe", &for_admin).await), Some(ErrorCode::Forbidden));
	assert_eq!(accept("max", &for_admin).await?.role, Role::Admin);
	let for_member = link(&ann, Role::Member).await?;
	assert_eq!(code(accept("vera", &for_member).await), Some(ErrorCode::Forbidden));
	assert_eq!(accept("moe", &for_member).await?.role, Role::Member);

	// Nobody tells Guild that Max is no admin any more. His link waits for him, and works once he is again.
	let (max, for_viewer) = (setup.person("max"), link(&setup.person("max"), Role::Viewer).await?);
	setup.nyxid.set_role(ORG, "max", Some("member"));
	assert_eq!(code(accept("vera", &for_viewer).await), Some(ErrorCode::NotFound));
	assert_eq!(
		code(max.create_invitation(id, &CreateInvitation { role: Role::Viewer }, &random()).await),
		Some(ErrorCode::Forbidden)
	);
	setup.nyxid.set_role(ORG, "max", Some("admin"));
	setup.nyxid.silence_organizations(true);
	assert_eq!(code(accept("vera", &for_viewer).await), Some(ErrorCode::IdentityUnavailable));
	setup.nyxid.silence_organizations(false);
	until("the link works", 20, async || Ok(accept("vera", &for_viewer).await.ok())).await?;
	assert_eq!(setup.role_of("vera").await?, Some(Role::Viewer));
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_organization_closes_its_workspaces() -> Outcome {
	let setup = Setup::new(2).await?;
	let id = &setup.workspace.id;
	for who in ["ann", "bob", "vic"] {
		setup.person(who).get_workspace(id).await?;
		setup.nyxid.set_role(ORG, who, None);
	}
	let gone = json!({ "organization_id": ORG });
	assert_eq!(setup.nyxid.tell(&setup.guild.url, "organization.deleted", gone).await?, 204);
	for (who, replica) in
		["ann", "bob", "vic"].into_iter().flat_map(|who| setup.guild.replicas.iter().map(move |r| (who, r)))
	{
		let person = client(&replica.url, &setup.nyxid.person(who));
		let shut = async || {
			let refused = person.get_workspace(id).await.err();
			Ok(refused.filter(|error| error.code() == Some(ErrorCode::NotFound)))
		};
		until(&format!("the workspace is closed to {who}"), 10, shut).await?;
	}
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_needs_an_owner_who_may_work() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	setup.person("vic").get_workspace(id).await?;
	let (robot, runtime, _) = setup.robot().await?;
	let put = async |external: &str, agent: PutAgent| robot.put_agent(id, &runtime.id, external, &agent).await;
	assert_eq!(code(put("of-vic", agent_of("vic")).await), Some(ErrorCode::InvalidRequest));
	setup.nyxid.set_role(ORG, "bob", None);
	assert_eq!(code(put("helper", agent_of("bob")).await), Some(ErrorCode::InvalidRequest), "it asks at that moment");
	let withdrawn = PutAgent { state: Some(AgentState::Archived), ..agent_of("bob") };
	assert_eq!(put("helper", withdrawn.clone()).await?.state, AgentState::Archived);
	setup.nyxid.set_role(ORG, "bob", Some("member"));
	assert_eq!(put("helper", agent_of("bob")).await?.state, AgentState::Active);
	setup.nyxid.set_role(ORG, "bob", None);
	robot.archive_agent(id, &runtime.id, "helper").await?;
	assert_eq!(put("helper", withdrawn).await?.state, AgentState::Archived);
	setup.clean().await
}

impl Setup {
	/// The worker of this run is gone, and its time is over now.
	async fn ends(&self, run: &Held) -> Outcome {
		let past = jiff::Timestamp::now() - Duration::from_secs(1);
		let key = format!("{}/{}", self.workspace.id, run.run_id);
		let over = |doc: &mut serde_json::Value| doc["run"]["lease_expires_at"] = past.to_string().into();
		self.guild.edit_due(("runs", "i.lease"), &key, past, over).await
	}

	async fn loses(&self, run: &Held) -> Outcome {
		self.ends(run).await?;
		until("the run has ended", 40, async || {
			let runs = self.guild.all("runs").await?;
			let stored = runs.into_iter().find(|doc| doc["run"]["id"] == run.run_id.as_str()).ok_or("no such run")?;
			Ok((stored["run"]["state"] == "expired").then_some(()))
		})
		.await
	}
}

/// A lost run is an attempt, except if NyxID says that the agent may not work here any more. Its silence says
/// nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_ends_with_the_role_is_no_attempt() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let ann = setup.person("ann");
	setup.person("bob").get_workspace(id).await?;
	let (robot, _, agent) = setup.robot().await?;
	let worker = robot.as_agent(&agent.id);
	let to_agent = task(Some(Assignee::Agent(agent.id.clone())));
	let start = async || {
		let item = ann.create_work_item(id, &to_agent, &random()).await?.id;
		let run = worker.claim_work_item(id, &item, &claim(None), &random()).await?;
		Outcome::Ok((item, Held::from(&run)))
	};
	let (gone, slow, silent, back) = (start().await?, start().await?, start().await?, start().await?);
	let attempts = async |item: &WorkItemId| {
		until("NyxID answers again", 30, async || match ann.get_work_item(id, item.as_str()).await {
			Ok(now) => Ok(Some((now.status, now.attempts))),
			Err(error) if error.code() == Some(ErrorCode::IdentityUnavailable) => Ok(None),
			Err(error) => Err(error.into()),
		})
		.await
	};
	setup.change("bob", Some("viewer")).await?;
	setup.has_role("bob", Some(Role::Viewer)).await?;
	assert_eq!(code(worker.heartbeat_run(&gone.1, &Heartbeat::default()).await), Some(ErrorCode::Forbidden));
	setup.loses(&gone.1).await?;
	assert_eq!(attempts(&gone.0).await?, (Status::Queued, 0));

	// Guild does not hear it in time, and then not at all. A replica may keep the last answer for 2 seconds.
	let forgets = async || -> Outcome {
		setup.change("bob", Some("viewer")).await?;
		tokio::time::sleep(Duration::from_secs(3)).await;
		Ok(())
	};
	setup.nyxid.slow_organizations(Duration::from_secs(20));
	forgets().await?;
	setup.loses(&slow.1).await?;
	setup.nyxid.slow_organizations(Duration::ZERO);
	assert_eq!(attempts(&slow.0).await?, (Status::Queued, 1));
	setup.nyxid.silence_organizations(true);
	forgets().await?;
	setup.loses(&silent.1).await?;
	setup.nyxid.silence_organizations(false);
	assert_eq!(attempts(&silent.0).await?, (Status::Queued, 1));

	setup.change("bob", Some("member")).await?;
	setup.has_role("bob", Some(Role::Member)).await?;
	setup.loses(&back.1).await?;
	assert_eq!(attempts(&back.0).await?, (Status::Queued, 1), "he works here again, so this is an ordinary loss");
	setup.clean().await
}

/// NyxID takes 4 seconds for each answer. Only the leases of an organization need one, and one for all of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_nyxid_holds_up_no_lease_that_does_not_need_it() -> Outcome {
	let answer = Duration::from_secs(4);
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let ann = setup.person("ann");
	let (robot, runtime, _) = setup.robot().await?;
	let start = async |person: &Client, at: &WorkspaceId, owner: &str| -> Outcome<(String, String)> {
		let agent = robot.put_agent(at, &runtime.id, owner, &agent_of(owner)).await?.id;
		let wanted = task(Some(Assignee::Agent(agent.clone())));
		let item = person.create_work_item(at, &wanted, &random()).await?.id;
		let run = robot.as_agent(&agent).claim_work_item(at, &item, &claim(None), &random()).await?.run.id;
		Ok((format!("{at}/{run}"), run.to_string()))
	};
	let mut theirs = vec![];
	for name in ["p0", "p1", "p2", "p3", "p4"] {
		setup.nyxid.set_role(ORG, name, Some("member"));
		setup.person(name).get_workspace(id).await?;
		theirs.push(start(&ann, id, name).await?);
	}
	let eve = setup.person("eve");
	let home = eve.create_workspace(&wanted(Owner::Person("eve".into())), &random()).await?.id;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
	eve.put_connection(&home, &runtime.id, &scopes).await?;
	let (own, later) = (start(&eve, &home, "eve").await?, start(&eve, &home, "eve").await?);

	// Nothing that is remembered helps, so NyxID has to be asked.
	for name in ["p0", "p1", "p2", "p3", "p4"] {
		setup.change(name, Some("member")).await?;
	}
	tokio::time::sleep(Duration::from_secs(3)).await;
	setup.nyxid.slow_organizations(answer);
	let asked = setup.nyxid.checks().len();
	let past = jiff::Timestamp::now() - Duration::from_secs(60);
	let ends = async |key: &str, since: jiff::Timestamp| {
		let over = |doc: &mut serde_json::Value| doc["run"]["lease_expires_at"] = since.to_string().into();
		setup.guild.edit_due(("runs", "i.lease"), key, since, over).await
	};
	// Eve's is the last one in the order.
	for (n, (key, _)) in theirs.iter().chain([&own]).enumerate() {
		ends(key, past + Duration::from_secs(n as u64)).await?;
	}
	// A replica sees a lease that was edited with its next look, and that can be 5 seconds away. So the time counts
	// from the question.
	let mut question = None;
	let mut ended = BTreeMap::new();
	let mut look = async |wanted: usize, seconds: u64| {
		until("the runs have ended", seconds, async || {
			if setup.nyxid.checks().len() > asked {
				question.get_or_insert_with(Instant::now);
			}
			for doc in setup.guild.all("runs").await? {
				if doc["run"]["state"] == "expired" {
					let run = doc["run"]["id"].as_str().ok_or("it has an id")?.to_owned();
					ended.entry(run).or_insert_with(Instant::now);
				}
			}
			Ok(question.filter(|_| ended.len() >= wanted).map(|question| (question, ended.clone())))
		})
		.await
	};
	let (question, first) = look(1, 30).await?;
	assert_eq!(first.keys().collect::<Vec<_>>(), [&own.1], "it waited for NyxID");
	let took = first[&own.1].saturating_duration_since(question);
	assert!(took < answer, "it took {took:?}");
	// NyxID still has not answered, and another one is over.
	let since = Instant::now();
	ends(&later.0, past).await?;
	let (_, second) = look(2, 30).await?;
	assert!(second.contains_key(&later.1), "it waited for NyxID: {second:?}");
	assert!(since.elapsed() < answer, "it took {:?}", since.elapsed());
	let (_, all) = look(7, 60).await?;
	let last = all.values().max().ok_or("none ended")?.saturating_duration_since(question);
	assert!(last < answer * 3, "one after the other: {all:?}");
	assert_eq!(setup.nyxid.checks()[asked..], [5], "one question for the five owners");
	setup.nyxid.slow_organizations(Duration::ZERO);
	setup.clean().await
}

/// The question about Pat's run fails when the run is gone already. The next one that needs NyxID is Bob's, much later.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_question_counts_only_for_what_it_was_about() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let ann = setup.person("ann");
	let (robot, runtime, _) = setup.robot().await?;
	let mut runs = vec![];
	for name in ["pat", "bob"] {
		setup.nyxid.set_role(ORG, name, Some("member"));
		setup.person(name).get_workspace(id).await?;
		let agent = robot.put_agent(id, &runtime.id, name, &agent_of(name)).await?.id;
		let item = ann.create_work_item(id, &task(Some(Assignee::Agent(agent.clone()))), &random()).await?.id;
		let run = robot.as_agent(&agent).claim_work_item(id, &item, &claim(None), &random()).await?;
		runs.push((item, Held::from(&run)));
	}
	let [(pats, first), (bobs, second)] = <[_; 2]>::try_from(runs).map_err(|_| "one for each")?;
	setup.change("pat", Some("member")).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	ann.get_workspace(id).await?;
	setup.nyxid.silence_organizations(true);
	setup.nyxid.slow_organizations(Duration::from_secs(4));
	let asked = setup.nyxid.checks().len();
	setup.ends(&first).await?;
	until("Guild asks", 10, async || Ok((setup.nyxid.checks().len() > asked).then_some(()))).await?;
	let canceled = Close { outcome: CloseAs::Canceled, reason: String::new() };
	ann.close_work_item(id, &pats, &canceled, &random()).await?;
	tokio::time::sleep(Duration::from_secs(5)).await;
	setup.nyxid.silence_organizations(false);
	setup.nyxid.slow_organizations(Duration::ZERO);

	setup.change("bob", Some("viewer")).await?;
	setup.nyxid.set_role(ORG, "new", Some("member"));
	let new = setup.person("new");
	until("Guild hears that NyxID answers again", 30, async || Ok(new.get_workspace(id).await.ok())).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	setup.loses(&second).await?;
	let attempts = ann.get_work_item(id, bobs.as_str()).await?.attempts;
	assert_eq!(attempts, 0, "nobody asked whether he may work here");
	setup.clean().await
}

/// A result that the leader of a department reviews, and who has to review it.
struct Reviewed {
	robot: Client,
	/// Ann's own agent does the work.
	worker: AgentId,
	/// Bob's agent leads the department.
	leader: AgentId,
	department: DepartmentId,
	runtime: RuntimeId,
}

impl Reviewed {
	async fn new(setup: &Setup) -> Outcome<Self> {
		let (id, ann) = (&setup.workspace.id, setup.person("ann"));
		setup.person("bob").get_workspace(id).await?;
		let (robot, runtime, leader) = setup.robot().await?;
		let worker = robot.put_agent(id, &runtime.id, "hers", &agent_of("ann")).await?.id;
		let to = |agent: &AgentId| json!({ "type": "agent", "id": agent });
		let crew = json!({ "name": "Crew", "leader": to(&leader.id), "members": [to(&worker)], "routing": "leader" });
		let department = ann.create_department(id, &serde_json::from_value(crew)?, &random()).await?.id;
		Ok(Self { robot, worker, leader: leader.id, department, runtime: runtime.id })
	}

	async fn start(&self, setup: &Setup, worker: &AgentId) -> Outcome<Held> {
		let wanted = CreateWorkItem {
			review: ReviewPolicy::Leader { role: None },
			department_id: Some(self.department.clone()),
			..task(Some(Assignee::Agent(worker.clone())))
		};
		let (id, ann) = (&setup.workspace.id, setup.person("ann"));
		let item = ann.create_work_item(id, &wanted, &random()).await?.id;
		Ok(Held::from(&self.robot.as_agent(worker).claim_work_item(id, &item, &claim(None), &random()).await?))
	}

	async fn submit(&self, worker: &AgentId, run: &Held) -> Result<WorkItem, guild_client::Error> {
		let done = json!({ "result": { "summary": "Done" } });
		let done: Submit = serde_json::from_value(done).expect("a result needs only this");
		self.robot.as_agent(worker).submit_run(run, &done, &random()).await
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_in_the_organization_sees_work_for_a_role_without_an_offer() -> Outcome {
	let setup = Setup::new(2).await?;
	let team = Reviewed::new(&setup).await?;
	let (id, ann, bob) = (&setup.workspace.id, setup.person("ann"), setup.person("bob"));
	let person = Party::Member(bob.get_me().await?.memberships.remove(0).member_id);
	let mut old = ann.get_department(id, &team.department).await?;
	old.members.push(person.clone());
	let role = DepartmentRole { name: "Writer".into(), description: String::new(), members: vec![person] };
	let change = UpdateDepartment {
		members: Some(old.members),
		roles: Some(vec![role]),
		routing: Some(Routing::Open),
		..Default::default()
	};
	ann.update_department(id, &team.department, old.revision, &change, &random()).await?;
	let give = task(Some(Assignee::Department { id: team.department, role: Some("Writer".into()) }));
	let item = ann.create_work_item(id, &give, &random()).await?;
	let offered = async || {
		let query = WorkItemQuery { claimable: Some(true), ..Default::default() };
		Outcome::Ok(bob.list_work_items(id, &query).await?.items.iter().any(|i| i.id == item.id))
	};
	assert!(offered().await?);
	setup.change("bob", Some("viewer")).await?;
	setup.has_role("bob", Some(Role::Viewer)).await?;
	bob.get_work_item(id, item.id.as_str()).await?;
	assert_eq!(code(bob.claim_work_item(id, &item.id, &claim(None), &random()).await), Some(ErrorCode::Forbidden));
	assert!(!offered().await?);
	setup.change("bob", Some("member")).await?;
	setup.has_role("bob", Some(Role::Member)).await?;
	assert!(offered().await?);
	bob.claim_work_item(id, &item.id, &claim(None), &random()).await?;
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_leads_owner_can_leave_while_a_question_waits_for_somebody_else() -> Outcome {
	let setup = Setup::new(2).await?;
	let (id, ann, bob) = (&setup.workspace.id, setup.person("ann"), setup.person("bob"));
	let team = Reviewed::new(&setup).await?;
	let policy = UpdateWorkspace { questions_to_people: Some(QuestionsToPeople::ThroughLead), ..Default::default() };
	ann.update_workspace(id, ann.get_workspace(id).await?.revision, &policy, &random()).await?;
	let run = team.start(&setup, &team.worker).await?;
	let worker = team.robot.as_agent(&team.worker).during(&run);
	let item = ann.get_run(id, &run.run_id).await?.work_item_id;
	let ask = async |name: &str| {
		setup.nyxid.set_role(ORG, name, Some("member"));
		let to = ann.put_member(id, name, &member(Role::Member)).await?.id;
		let question = CreateAsk {
			to: Party::Member(to.clone()),
			text: "Which way?".into(),
			choices: vec![],
			escalate_after_seconds: None,
			extensions: Default::default(),
		};
		let asked = worker.create_ask(id, &item, &question, &random()).await?;
		assert_eq!(asked.to, Party::Agent(team.leader.clone()));
		Outcome::Ok((asked.id, to))
	};
	let (first, cat) = ask("cat").await?;
	let (second, _) = ask("dan").await?;
	ann.remove_member(id, "dan").await?;
	setup.nyxid.silence_organizations(true);
	setup.change("cat", Some("member")).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	let asked = setup.nyxid.checks().len();
	bob.remove_member(id, "bob").await?;
	assert_eq!(setup.nyxid.checks().len(), asked);
	setup.nyxid.silence_organizations(false);

	assert_eq!(setup.role_of("bob").await?, None);
	assert_eq!(ann.get_agent(id, &team.leader, &Default::default()).await?.state, AgentState::Archived);
	let answer = AnswerAsk { answer: Answer::Question { text: "Go on".into(), note: None }, usage: None };
	for (ask, who, to) in [(first, "cat", cat), (second, "ann", setup.workspace.escalation_contact.clone())] {
		let open = ann.get_ask(id, &ask).await?;
		assert_eq!((open.state, open.to), (AskState::Open, Party::Member(to.clone())));
		let done = setup.person(who).answer_ask(id, &ask, &answer, &random()).await?;
		assert_eq!(done.answered_by, Some(Party::Member(to)));
	}
	let about = AskQuery { work_item_id: Some(item), ..Default::default() };
	let asks = ann.list_asks(id, &about).await?.items;
	assert_eq!(asks.len(), 2);
	assert!(asks.iter().all(|one| one.state == AskState::Answered));
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_by_role_goes_to_a_person_who_can_answer() -> Outcome {
	let setup = Setup::new(2).await?;
	let team = Reviewed::new(&setup).await?;
	let (id, ann) = (&setup.workspace.id, setup.person("ann"));
	let add = async |name: &str| {
		setup.nyxid.set_role(ORG, name, Some("member"));
		Outcome::Ok(Party::Member(ann.put_member(id, name, &member(Role::Member)).await?.id))
	};
	let (first, next) = (add("cat").await?, add("dan").await?);
	let choose = async |people: Vec<Party>| {
		let mut old = ann.get_department(id, &team.department).await?;
		old.members.extend(people.clone());
		let testers = DepartmentRole { name: "Tester".into(), description: String::new(), members: people };
		let change = UpdateDepartment { members: Some(old.members), roles: Some(vec![testers]), ..Default::default() };
		ann.update_department(id, &team.department, old.revision, &change, &random()).await
	};
	choose(vec![first.clone()]).await?;
	let start = async || {
		let wanted = CreateWorkItem {
			review: ReviewPolicy::Leader { role: Some("Tester".into()) },
			department_id: Some(team.department.clone()),
			..task(Some(Assignee::Agent(team.worker.clone())))
		};
		let item = ann.create_work_item(id, &wanted, &random()).await?.id;
		Outcome::Ok(Held::from(
			&team.robot.as_agent(&team.worker).claim_work_item(id, &item, &claim(None), &random()).await?,
		))
	};
	let finish = async |run: Held| {
		let item = team.submit(&team.worker, &run).await?;
		let about = AskQuery { work_item_id: Some(item.id), ..Default::default() };
		let [ask]: [_; 1] = ann.list_asks(id, &about).await?.items.try_into().expect("one review");
		assert_eq!(ask.state, AskState::Open);
		Outcome::Ok(ask)
	};
	let run = start().await?;
	setup.change("cat", None).await?;
	setup.has_role("cat", None).await?;
	choose(vec![first.clone(), next.clone()]).await?;
	let open = finish(run).await?;
	assert_eq!(open.to, next);
	setup.change("dan", Some("viewer")).await?;
	setup.has_role("dan", Some(Role::Viewer)).await?;
	let approve =
		AnswerAsk { answer: Answer::Review { verdict: Verdict::Approve, feedback: String::new() }, usage: None };
	let denied = setup.person("dan").answer_ask(id, &open.id, &approve, &random()).await;
	assert_eq!(code(denied), Some(ErrorCode::Forbidden));
	assert_eq!(ann.get_ask(id, &open.id).await?.to, next);
	assert_eq!(finish(start().await?).await?.to, Party::Agent(team.leader.clone()));

	// With no answer for either reviewer, the local roles count.
	let run = start().await?;
	setup.change("cat", Some("member")).await?;
	setup.change("dan", Some("member")).await?;
	ann.get_workspace(id).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	setup.nyxid.silence_organizations(true);
	assert_eq!(finish(run).await?.to, first);
	setup.nyxid.silence_organizations(false);
	setup.clean().await
}

/// Guild learns only from the first answer whom it has to ask about next. Each answer takes longer than the one
/// before it counts.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_answer_leaves_the_ones_before_it_in_force() -> Outcome {
	let setup = Setup::without_valkey().await?;
	let (id, ann) = (&setup.workspace.id, setup.person("ann"));
	let reviewed = Reviewed::new(&setup).await?;
	let run = reviewed.start(&setup, &reviewed.worker).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	setup.nyxid.slow_organizations(Duration::from_secs(3));
	let asked = setup.nyxid.checks().len();
	let done = reviewed.submit(&reviewed.worker, &run).await?;
	assert_eq!(done.status, Status::InReview);
	assert_eq!(setup.nyxid.checks()[asked..], [1, 2]);
	let about = AskQuery { work_item_id: Some(done.id), ..Default::default() };
	let review = ann.list_asks(id, &about).await?.items.pop().ok_or("nobody reviews")?;
	assert_eq!(review.to, Party::Agent(reviewed.leader.clone()));

	// Now a third answer is missing, and it would come too late. The request can do without that one.
	setup.nyxid.slow_organizations(Duration::ZERO);
	setup.nyxid.set_role(ORG, "dan", Some("member"));
	setup.person("dan").get_workspace(id).await?;
	let dans = reviewed.robot.put_agent(id, &reviewed.runtime, "dan", &agent_of("dan")).await?;
	let appoint =
		UpdateWorkspace { coordinator: Some(Some(dans.id.clone())), coordinator_reads_all: true, ..Default::default() };
	ann.update_workspace(id, ann.get_workspace(id).await?.revision, &appoint, &random()).await?;
	let run = reviewed.start(&setup, &reviewed.worker).await?;
	setup.nyxid.set_role(ORG, "bob", Some("viewer"));
	tokio::time::sleep(Duration::from_secs(3)).await;
	setup.nyxid.slow_organizations(Duration::from_millis(4300));
	assert_eq!(reviewed.submit(&reviewed.worker, &run).await?.status, Status::InReview);
	setup.nyxid.slow_organizations(Duration::ZERO);
	setup.clean().await
}

/// This one needs three answers, one after the other, and cannot do without any of them.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_waited_too_long_for_nyxid_reads_that_it_was_nyxid() -> Outcome {
	let setup = Setup::without_valkey().await?;
	let (id, ann) = (&setup.workspace.id, setup.person("ann"));
	let (robot, runtime, his) = setup.robot().await?;
	setup.nyxid.set_role(ORG, "dan", Some("member"));
	setup.person("dan").get_workspace(id).await?;
	let dans = robot.put_agent(id, &runtime.id, "dan", &agent_of("dan")).await?.id;
	let review = ReviewPolicy::Reviewer { reviewer: Party::Agent(dans) };
	let wanted = CreateWorkItem { review, ..task(Some(Assignee::Agent(his.id))) };
	tokio::time::sleep(Duration::from_secs(3)).await;
	setup.nyxid.slow_organizations(Duration::from_millis(2500));
	let asked = setup.nyxid.checks().len();
	ann.create_work_item(id, &wanted, &random()).await?;
	assert_eq!(setup.nyxid.checks()[asked..], [1, 2, 3]);
	setup.nyxid.slow_organizations(Duration::from_millis(4300));
	tokio::time::sleep(Duration::from_secs(3)).await;
	assert_eq!(code(ann.create_work_item(id, &wanted, &random()).await), Some(ErrorCode::IdentityUnavailable));
	setup.nyxid.slow_organizations(Duration::ZERO);
	setup.clean().await
}

/// Dan's role goes down while Guild asks about somebody else for the same request.
#[tokio::test(flavor = "multi_thread")]
async fn a_role_that_changes_during_a_question_counts_after_it() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let reviewed = Reviewed::new(&setup).await?;
	setup.nyxid.set_role(ORG, "dan", Some("member"));
	let dan = setup.person("dan");
	dan.get_workspace(id).await?;
	let dans = reviewed.robot.put_agent(id, &reviewed.runtime, "dan", &agent_of("dan")).await?.id;
	let run = reviewed.start(&setup, &dans).await?;
	setup.change("bob", Some("member")).await?;
	dan.get_workspace(id).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	setup.nyxid.slow_organizations(Duration::from_secs(4));
	let asked = setup.nyxid.checks().len();
	let change = async {
		until("Guild asks", 10, async || Ok((setup.nyxid.checks().len() > asked).then_some(()))).await?;
		setup.nyxid.slow_organizations(Duration::ZERO);
		setup.change("dan", Some("viewer")).await
	};
	let (done, changed) = tokio::join!(reviewed.submit(&dans, &run), change);
	changed?;
	assert_eq!(code(done), Some(ErrorCode::Forbidden), "his old role counted once more");
	setup.clean().await
}

/// Whoever comes while a question is open would wait for the next one, and that would take as long again.
#[tokio::test(flavor = "multi_thread")]
async fn results_that_arrive_together_wait_for_one_question_to_a_silent_nyxid() -> Outcome {
	let setup = Setup::new(1).await?;
	let ann = setup.person("ann");
	let reviewed = Reviewed::new(&setup).await?;
	let mut runs = vec![];
	for _ in 0..4 {
		runs.push(reviewed.start(&setup, &reviewed.worker).await?);
	}
	setup.change("bob", Some("member")).await?;
	ann.get_workspace(&setup.workspace.id).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	setup.nyxid.slow_organizations(Duration::from_secs(30));
	let asked = setup.nyxid.checks().len();
	let sent = runs.iter().map(async |run| reviewed.submit(&reviewed.worker, run).await);
	for sent in futures_util::future::join_all(sent).await {
		assert_eq!(sent?.status, Status::InReview);
	}
	assert_eq!(setup.nyxid.checks()[asked..], [1]);
	setup.nyxid.slow_organizations(Duration::ZERO);
	setup.clean().await
}

/// Guild waits for the first answer, and then knows that NyxID says nothing.
#[tokio::test(flavor = "multi_thread")]
async fn what_can_do_without_nyxid_does_not_wait_while_it_is_silent() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, ann) = (&setup.workspace.id, setup.person("ann"));
	let reviewed = Reviewed::new(&setup).await?;
	setup.change("bob", Some("member")).await?;
	ann.get_workspace(id).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	setup.nyxid.slow_organizations(Duration::from_secs(30));
	assert_eq!(code(setup.person("new").get_workspace(id).await), Some(ErrorCode::IdentityUnavailable));
	let department = Some(reviewed.department.clone());
	let led = task(Some(Assignee::from(reviewed.department.clone())));
	let led = CreateWorkItem { department_id: department, ..led };
	let since = Instant::now();
	let made = ann.create_work_item(id, &led, &random()).await?;
	assert!(since.elapsed() < Duration::from_secs(3), "it waited for {:?}", since.elapsed());
	let about = AskQuery { work_item_id: Some(made.id), ..Default::default() };
	let chooses = ann.list_asks(id, &about).await?.items.pop().ok_or("nobody chooses")?;
	assert_eq!(chooses.to, Party::Agent(reviewed.leader.clone()), "the role that Guild stores counts");
	setup.nyxid.slow_organizations(Duration::ZERO);
	setup.clean().await
}

/// Bob is a member of the workspace, and only a viewer in the organization.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_chooses_the_agent_of_a_viewer_in_the_organization() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let ann = setup.person("ann");
	setup.person("bob").get_workspace(id).await?;
	let (robot, runtime, his) = setup.robot().await?;
	let hers = robot.put_agent(id, &runtime.id, "hers", &agent_of("ann")).await?;
	let waits = ann.create_work_item(id, &task(Some(Assignee::Agent(his.id.clone()))), &random()).await?;
	let member = async |name: &str| -> Outcome<MemberId> {
		let all = ann.list_members(id, &PageQuery::default()).await?.items;
		Ok(all.into_iter().find(|one| one.subject == name).ok_or("no such member")?.id)
	};
	let (bob, contact) = (member("bob").await?, ann.get_workspace(id).await?.escalation_contact);
	let to = |agent: &Agent| json!({ "type": "agent", "id": agent.id });
	let found = async |name: &str, leader: &Agent, members: serde_json::Value| {
		let wanted = json!({ "name": name, "leader": to(leader), "members": members, "routing": "leader" });
		ann.create_department(id, &serde_json::from_value(wanted).unwrap(), &random()).await
	};
	let before = found("Before", &his, json!([to(&hers)])).await?;
	let coordinator = Some(Some(his.id.clone()));
	let appoint = UpdateWorkspace { coordinator, coordinator_reads_all: true, ..Default::default() };
	ann.update_workspace(id, ann.get_workspace(id).await?.revision, &appoint, &random()).await?;
	let led =
		|| CreateWorkItem { department_id: Some(before.id.clone()), ..task(Some(Assignee::from(before.id.clone()))) };
	// Whom Guild asks to choose who does this work, and who answers a question for everyone.
	let asked = async |item: &WorkItemId| -> Outcome<Option<Ask>> {
		let about = AskQuery { work_item_id: Some(item.clone()), ..Default::default() };
		Ok(ann.list_asks(id, &about).await?.items.pop())
	};
	let chooser = async || -> Outcome<Party> {
		let item = ann.create_work_item(id, &led(), &random()).await?.id;
		Ok(asked(&item).await?.ok_or("nobody is asked")?.to)
	};
	let question = AskCoordinator { text: "How is it going?".into(), extensions: Default::default() };
	let answers = async |asks: &str| -> Outcome<Party> {
		setup.nyxid.set_role(ORG, asks, Some("member"));
		Ok(setup.person(asks).ask_coordinator(id, &question, &random()).await?.to)
	};
	let agent = Party::Agent(his.id.clone());
	assert_eq!((chooser().await?, answers("cat").await?), (agent.clone(), agent.clone()));
	let mut wanted = task(Some(Assignee::Agent(hers.id.clone())));
	wanted.review = ReviewPolicy::Reviewer { reviewer: agent.clone() };
	let reviewed = ann.create_work_item(id, &wanted, &random()).await?.id;
	let run = Held::from(&robot.as_agent(&hers.id).claim_work_item(id, &reviewed, &claim(None), &random()).await?);
	let passed_on = CreateWorkItem { department_id: Some(before.id.clone()), ..task(wanted.assignee.clone()) };
	let passed_on = ann.create_work_item(id, &passed_on, &random()).await?.id;

	setup.change("bob", Some("viewer")).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	let person = Party::Member(contact);
	assert_eq!((chooser().await?, answers("dan").await?), (person.clone(), person.clone()));
	// What waits for his agent stays with it, and nothing would tell Guild to take such a hold away again.
	let change = UpdateWorkItem { priority: Some(Priority::High), ..Default::default() };
	let waits = ann.update_work_item(id, &waits.id, waits.revision, &change, &random()).await?;
	assert_eq!((waits.status, waits.holds), (Status::Queued, vec![]));
	let done: Submit = serde_json::from_value(json!({ "result": { "summary": "Done" } }))?;
	robot.as_agent(&hers.id).submit_run(&run, &done, &random()).await?;
	assert_eq!(asked(&reviewed).await?.ok_or("nobody reviews")?.to, person);
	// Nobody has taken this for a long time, and no request leads to the choice of someone else.
	setup.change("bob", Some("viewer")).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	let (key, past) = (format!("{id}/{passed_on}"), jiff::Timestamp::now() - Duration::from_secs(7200));
	let old = |doc: &mut serde_json::Value| {
		doc["offered_since_ms"] = past.as_millisecond().into();
		doc["wake_ms"] = past.as_millisecond().into();
	};
	let questions = setup.nyxid.checks().len();
	setup.guild.edit_due(("work_items", "i.wake"), &key, past, old).await?;
	let ask = until("someone is asked to choose", 30, async || asked(&passed_on).await).await?;
	assert_eq!((ask.to, setup.nyxid.checks().len()), (person, questions + 1));
	let field = |outcome: Result<Department, guild_client::Error>| match outcome {
		Err(guild_client::Error::Refused(refusal)) => refusal.problem.errors.first().map(|error| error.field.clone()),
		other => panic!("{other:?}"),
	};
	assert_eq!(field(found("Led", &his, json!([])).await).as_deref(), Some("/leader/id"));
	assert_eq!(field(found("Has", &hers, json!([to(&his)])).await).as_deref(), Some("/members/0/id"));
	let person = json!([to(&hers), { "type": "member", "id": bob }]);
	assert_eq!(field(found("Him", &hers, person).await).as_deref(), Some("/members/1/id"));
	for lead in [to(&his), json!({ "type": "member", "id": bob })] {
		let project = json!({ "name": "P", "lead": lead });
		let refused = ann.create_project(id, &serde_json::from_value(project)?, &random()).await;
		assert_eq!(code(refused), Some(ErrorCode::InvalidRequest));
	}
	let takes_part = ann.put_participant(id, &waits.id, his.id.as_str()).await;
	assert_eq!(code(takes_part), Some(ErrorCode::InvalidRequest));

	// Guild does not hear it, and so nobody is taken for a viewer.
	setup.change("bob", Some("member")).await?;
	setup.has_role("bob", Some(Role::Member)).await?;
	setup.change("bob", Some("viewer")).await?;
	ann.get_workspace(id).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	setup.nyxid.silence_organizations(true);
	assert_eq!(chooser().await?, agent, "the silence of NyxID is no lower role");
	let refused = found("Led", &his, json!([])).await;
	assert_eq!(code(refused), Some(ErrorCode::IdentityUnavailable));
	setup.nyxid.silence_organizations(false);
	setup.clean().await
}

/// Bob's role is too low now, and nobody touched his field in the form.
#[tokio::test(flavor = "multi_thread")]
async fn a_form_can_send_back_a_contact_who_lost_their_role() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let ann = setup.person("ann");
	let bob = setup.person("bob");
	bob.get_workspace(id).await?;
	let all = ann.list_members(id, &PageQuery::default()).await?.items;
	let find = |name: &str| all.iter().find(|one| one.subject == name).map(|one| one.id.clone());
	let (hers, his) = (find("ann").ok_or("Ann is there")?, find("bob").ok_or("Bob is there")?);
	let change = async |name: &str, contact: &MemberId| {
		let wanted = UpdateWorkspace {
			name: Some(name.into()),
			escalation_contact: Some(contact.clone()),
			..Default::default()
		};
		ann.update_workspace(id, ann.get_workspace(id).await?.revision, &wanted, &random()).await
	};
	change("One", &his).await?;
	setup.change("bob", Some("viewer")).await?;
	setup.has_role("bob", Some(Role::Viewer)).await?;
	let named = change("Two", &his).await?;
	assert_eq!((named.name.as_str(), &named.escalation_contact), ("Two", &his));
	change("Three", &hers).await?;
	assert_eq!(code(change("Four", &his).await), Some(ErrorCode::InvalidRequest));
	setup.clean().await
}

/// One question covers everyone whom a department names, however many they are.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_department_needs_one_question() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let ann = setup.person("ann");
	let (robot, runtime, _) = setup.robot().await?;
	let (mut members, mut agents) = (vec![], vec![]);
	let names: Vec<String> = (0..12).map(|n| format!("p{n}")).collect();
	for name in &names {
		setup.nyxid.set_role(ORG, name, Some("member"));
		setup.person(name).get_workspace(id).await?;
		let agent = robot.put_agent(id, &runtime.id, name, &agent_of(name)).await?.id;
		members.push(json!({ "type": "agent", "id": agent }));
		agents.push(agent);
	}
	for name in &names {
		setup.change(name, Some("member")).await?;
	}
	ann.get_workspace(id).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	setup.nyxid.slow_organizations(Duration::from_secs(1));
	let asked = setup.nyxid.checks().len();
	let wanted = json!({ "name": "All", "leader": members[0], "members": members, "routing": "open" });
	let made = ann.create_department(id, &serde_json::from_value(wanted)?, &random()).await?;
	assert_eq!(made.members.len(), names.len());
	assert_eq!(setup.nyxid.checks()[asked..], [names.len()]);

	// A claim that fills the agent has other work looked at. Nobody took that in time, so the leader has to choose.
	let one = PutAgent { max_concurrent_runs: Some(1), ..agent_of(&names[1]) };
	robot.put_agent(id, &runtime.id, &names[1], &one).await?;
	let old = ann.create_work_item(id, &task(Some(Assignee::from(made.id.clone()))), &random()).await?.id;
	let own = ann.create_work_item(id, &task(Some(Assignee::Agent(agents[1].clone()))), &random()).await?.id;
	setup.change(&names[0], Some("member")).await?;
	let worker = robot.as_agent(&agents[1]);
	worker.get_work_item(id, own.as_str()).await?;
	tokio::time::sleep(Duration::from_secs(3)).await;
	let past = jiff::Timestamp::now().as_millisecond() - 7_200_000;
	setup.guild.edit("work_items", &format!("{id}/{old}"), |doc| doc["offered_since_ms"] = past.into()).await?;
	worker.get_work_item(id, own.as_str()).await?;
	let asked = setup.nyxid.checks().len();
	worker.claim_work_item(id, &own, &claim(None), &random()).await?;
	assert_eq!(setup.nyxid.checks().len(), asked, "a claim asked about someone else");
	let about = AskQuery { work_item_id: Some(old), ..Default::default() };
	let chooses = ann.list_asks(id, &about).await?.items.pop().ok_or("nobody is asked")?;
	assert_eq!(chooses.to, Party::Agent(agents[0].clone()));
	setup.nyxid.slow_organizations(Duration::ZERO);
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picker_learns_where_a_person_can_work() -> Outcome {
	let setup = Setup::new(1).await?;
	let id = &setup.workspace.id;
	let [picker, robot] = ["directory", "robot"].map(|name| client(&setup.guild.url, &setup.nyxid.service(name)));
	let about = |subject: &str, ids: &[&str]| FindWorkspaces {
		subject: subject.into(),
		organization_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
	};
	for other in [&robot, &setup.person("ann")] {
		assert_eq!(code(other.find_workspaces(&about("bob", &[ORG])).await), Some(ErrorCode::Forbidden));
	}
	let found = picker.find_workspaces(&about("ann", &[ORG, "org-south", ORG])).await?;
	assert_eq!((found.can_create_for, found.workspaces.len()), (vec![ORG.to_owned()], 1));
	setup.nyxid.set_role(ORG, "cat", Some("viewer"));
	let found = picker.find_workspaces(&about("cat", &[ORG])).await?;
	let one = &found.workspaces[0];
	assert_eq!((&one.id, one.role, one.entered, found.can_create_for.len()), (id, Role::Viewer, false, 0));
	// NyxID's own answer counts, not what the caller says.
	assert_eq!(picker.find_workspaces(&about("eve", &[ORG])).await?.workspaces, []);
	let members = setup.person("ann").list_members(id, &PageQuery::default()).await?.items;
	assert!(members.iter().all(|one| one.subject != "cat"), "asking about a person changes nothing");
	setup.nyxid.make_operator("root");
	let records = setup.person("root").list_operator_audit(&PageQuery::default()).await?.items;
	let about: Vec<_> = records.iter().filter(|one| one.operation == "findWorkspaces").collect();
	assert!(about.iter().any(|one| one.target == "cat" && one.subject == "directory"));

	// Many organizations go into one question, and many who ask for the same share it.
	let before = setup.nyxid.checks().len();
	let many: Vec<String> = (0..100).map(|n| format!("org-{n}")).collect();
	let many: Vec<&str> = many.iter().map(String::as_str).collect();
	picker.find_workspaces(&about_many("dan", &many)).await?;
	assert_eq!(setup.nyxid.checks()[before..], [100]);
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_very_many_workspaces_says_that_some_are_missing() -> Outcome {
	let setup = Setup::new(1).await?;
	// A sealed record cannot be copied, and this stores it as it is.
	setup.guild.edit("workspaces", setup.workspace.id.as_str(), |_| ()).await?;
	let workspaces = setup.guild.data().await?.collection::<Document>("workspaces");
	let one = workspaces.find_one(doc! {}).await?.ok_or("there is no workspace")?;
	setup.nyxid.set_role(ORG, "cat", Some("member"));
	let (cat, picker) = (setup.person("cat"), client(&setup.guild.url, &setup.nyxid.service("directory")));
	let copy = async |from: usize, to: usize| {
		let copies = (from..to).map(|n| {
			let mut copy = one.clone();
			copy.insert("_id", format!("wsp_{n:026}"));
			copy.get_document_mut("i").unwrap().insert("prefix", format!("organization/{ORG}/T{n}"));
			copy
		});
		Outcome::Ok(workspaces.insert_many(copies).await?)
	};
	let looks = async || {
		let mine = cat.get_my_workspaces().await?;
		let found = picker.find_workspaces(&about_many("cat", &[ORG])).await?;
		Outcome::Ok([(mine.workspaces.len(), mine.partial), (found.workspaces.len(), found.partial)])
	};
	copy(1, 999).await?;
	assert_eq!(looks().await?, [(999, false); 2]);
	copy(999, 1_200).await?;
	assert_eq!(looks().await?, [(1_000, true); 2]);
	setup.clean().await
}

fn about_many(subject: &str, ids: &[&str]) -> FindWorkspaces {
	FindWorkspaces { subject: subject.into(), organization_ids: ids.iter().map(|id| (*id).to_owned()).collect() }
}

/// NyxID sends no event when somebody joins.
#[tokio::test(flavor = "multi_thread")]
async fn someone_who_joins_gets_in_within_seconds() -> Outcome {
	let setup = Setup::new(2).await?;
	let id = &setup.workspace.id;
	let at = |who: &str| {
		let token = setup.nyxid.person(who);
		setup.guild.replicas.iter().map(|replica| client(&replica.url, &token)).collect::<Vec<_>>()
	};
	// An outsider who does not give up causes few questions, and a member hardly any.
	let repeat = async |who: &[Client], lets_in: bool| {
		let (before, begun) = (setup.nyxid.checks().len(), Instant::now());
		while begun.elapsed() < Duration::from_secs(8) {
			for one in who {
				let answer = one.get_workspace(id).await;
				assert_eq!(answer.is_ok(), lets_in, "{answer:?}");
			}
			tokio::time::sleep(Duration::from_millis(50)).await;
		}
		Outcome::Ok(setup.nyxid.checks().len() - before)
	};
	let (eve, bob) = (at("eve"), at("bob"));
	let asked = (repeat(&eve, false).await?, repeat(&bob, true).await?);
	assert!((2..=4).contains(&asked.0) && asked.1 <= 1, "{asked:?} questions");

	setup.nyxid.set_role(ORG, "eve", Some("member"));
	let joined = Instant::now();
	for eve in &eve {
		until("the one who joined gets in", 30, async || Ok(eve.get_workspace(id).await.ok())).await?;
	}
	assert!(joined.elapsed() < Duration::from_secs(10), "it took {:?}", joined.elapsed());
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn many_requests_share_one_question() -> Outcome {
	let setup = Setup::new(1).await?;
	setup.nyxid.set_role(ORG, "cat", Some("member"));
	let cat = setup.person("cat");
	// Every question takes long, so their number does not depend on how quickly this machine sends the requests.
	setup.nyxid.slow_organizations(Duration::from_secs(2));
	let before = setup.nyxid.checks().len();
	let read = (0..50).map(|_| cat.get_workspace(&setup.workspace.id));
	for answer in futures_util::future::join_all(read).await {
		answer?;
	}
	let asked = setup.nyxid.checks().len() - before;
	assert!((1..=5).contains(&asked), "{asked} questions for one person in one organization");
	setup.nyxid.slow_organizations(Duration::ZERO);
	let members = setup.person("ann").list_members(&setup.workspace.id, &PageQuery::default()).await?.items;
	assert_eq!(members.iter().filter(|one| one.subject == "cat").count(), 1);
	setup.clean().await
}

/// Pushes go only to addresses on this machine in the mock, whose stand-in for NyxID believes a test.
#[tokio::test(flavor = "multi_thread")]
async fn pushes_leave_out_the_agent_of_someone_who_left() -> Outcome {
	let (guild, receiver) = (Guild::start(1).await?, Receiver::start().await?);
	let http = reqwest::Client::new();
	let say = async |subject: &str, role: Option<&str>| -> Outcome {
		let said = json!({ "organization_id": ORG, "subject": subject, "role": role });
		let request = http.put(format!("{}/mock/organization-memberships", guild.url));
		let answer = request.header("content-type", "application/json").body(said.to_string()).send().await?;
		assert_eq!(answer.status(), 204);
		Ok(())
	};
	say("ann", Some("admin")).await?;
	say("bob", Some("member")).await?;
	let [ann, bob] = ["ann", "bob"].map(|name| client(&guild.url, &format!("dev-person-{name}")));
	let workspace = ann.create_workspace(&wanted(Owner::Organization(ORG.into())), &random()).await?;
	let id = &workspace.id;
	bob.get_workspace(id).await?;
	let runtime = CreateRuntime {
		name: "Robots".into(),
		principal: Some("robot".into()),
		visibility: Some(RuntimeVisibility::Public),
		delivery: Delivery::Push { url: receiver.url.clone(), max_batch: None },
		external_id: None,
	};
	let made = ann.create_runtime(&runtime, &random()).await?;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform]);
	ann.put_connection(id, &made.runtime.id, &scopes).await?;
	let robot = client(&guild.url, "dev-service-robot");
	let agent = robot.put_agent(id, &made.runtime.id, "helper", &agent_of("bob")).await?;
	let to_agent = task(Some(Assignee::Agent(agent.id.clone())));
	let secret = made.signing_secret.ok_or("a push has a secret")?.secret;
	let heard = |item: &WorkItem| -> Outcome<Option<()>> {
		let all = receiver.attempts(&secret)?;
		Ok(delivered(&all).iter().any(|(_, subject)| subject == item.id.as_str()).then_some(()))
	};
	let first = ann.create_work_item(id, &to_agent, &random()).await?;
	until("the first arrives", 20, async || heard(&first)).await?;

	// One batch waits for its next attempt when the role goes.
	receiver.accepts.store(false, std::sync::atomic::Ordering::Relaxed);
	let hidden = ann.create_work_item(id, &to_agent, &random()).await?;
	until("one attempt fails", 20, async || {
		Ok(receiver.attempts(&secret)?.iter().any(|(_, _, accepted)| !accepted).then_some(()))
	})
	.await?;
	say("bob", None).await?;
	receiver.accepts.store(true, std::sync::atomic::Ordering::Relaxed);
	tokio::time::sleep(Duration::from_secs(5)).await;
	assert_eq!(heard(&hidden)?, None);
	say("bob", Some("member")).await?;
	let later = ann.create_work_item(id, &to_agent, &random()).await?;
	until("the last arrives", 30, async || heard(&later)).await?;
	assert_eq!(heard(&hidden)?, None, "it was skipped, and is found in the list of waiting work");
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_runtime_from_outside_learns_and_writes_nothing() -> Outcome {
	let setup = Setup::new(1).await?;
	let (ann, eve, id) = (setup.person("ann"), setup.person("eve"), &setup.workspace.id);
	let audit = async || ann.list_audit(id, &PageQuery { limit: Some(200), cursor: None }).await;
	let runtime = CreateRuntime {
		name: "Mine".into(),
		principal: None,
		visibility: Some(RuntimeVisibility::Private),
		delivery: Delivery::Stream,
		external_id: None,
	};
	let runtime = eve.create_runtime(&runtime, &random()).await?.runtime;
	let before = audit().await?.items.len();
	let url = format!("{}/v1/workspaces/{id}/members/eve", setup.guild.url);
	let request = reqwest::Client::new().put(url).bearer_auth(setup.nyxid.person("eve"));
	let request = request.header("content-type", "application/json").header("acting-as", runtime.id.as_str());
	let request = request.body(serde_json::to_string(&member(Role::Owner))?);
	assert_eq!(request.send().await?.status(), 404);
	assert_eq!(audit().await?.items.len(), before);
	setup.clean().await
}

/// Whoever belongs to the organization enters with their first request, so that one is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_workspace_lets_nobody_in_but_an_admin_can_still_recover_it() -> Outcome {
	let mut setup = Setup::new(1).await?;
	let id = setup.workspace.id.clone();
	// Ann and Bob are in.
	setup.guild.settings.push(("GUILD_MAX_MEMBERS_PER_WORKSPACE", "2".into()));
	setup.guild.replicas[0].kill().await;
	setup.guild.add().await?;
	let url = setup.guild.replicas[1].url.clone();
	let person = |name: &str| client(&url, &setup.nyxid.person(name));
	person("bob").get_workspace(&id).await?;
	let full = |outcome: Result<Workspace, guild_client::Error>| match outcome {
		Err(guild_client::Error::Refused(refusal)) => {
			let said = (refusal.problem.code, refusal.problem.limit);
			assert_eq!(said, (ErrorCode::LimitReached, Some(StopReason::MembersPerWorkspace)));
		}
		other => panic!("{other:?}"),
	};
	full(person("vic").get_workspace(&id).await);
	assert_eq!(code(person("eve").get_workspace(&id).await), Some(ErrorCode::NotFound), "she learns nothing");

	setup.nyxid.set_role(ORG, "zoe", Some("admin"));
	full(person("zoe").get_workspace(&id).await);
	assert_eq!(person("zoe").recover_workspace(&id).await?.role, Role::Owner);
	person("ann").remove_member(&id, "bob").await?;
	full(person("vic").get_workspace(&id).await);
	person("zoe").remove_member(&id, "ann").await?;
	person("vic").get_workspace(&id).await?;
	setup.clean().await
}

/// Every question takes two seconds here, and a request waits for five at most. So without a limit for each
/// caller, those who come after a crowd are refused.
const SLOW: Duration = Duration::from_secs(2);

/// Asks with each of these tokens at once. Returns how many Guild decided about, and how many it refused with a
/// time to wait.
async fn crowd(url: &str, path: &str, tokens: Vec<String>) -> Outcome<(usize, usize)> {
	let http = reqwest::Client::new();
	let sent = tokens.iter().map(|token| http.get(format!("{url}{path}")).bearer_auth(token).send());
	let (mut decided, mut refused) = (0, 0);
	for answer in futures_util::future::join_all(sent).await {
		let answer = answer?;
		let (status, waits) = (answer.status().as_u16(), answer.headers().contains_key("retry-after"));
		let text = answer.text().await?;
		match status {
			// An agent key that no workspace knows is forbidden everything, after NyxID said whose it is.
			200 | 403 => decided += 1,
			503 if waits && text.contains("identity_unavailable") => refused += 1,
			_ => return Err(format!("{status}: {text}").into()),
		}
	}
	Ok((decided, refused))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_with_a_crowd_of_requests_leaves_room_for_others() -> Outcome {
	let setup = Setup::new(1).await?;
	let ann = setup.person("ann");
	let (eve, robots): (_, Vec<_>) =
		(setup.nyxid.person("eve"), (0..20).map(|_| setup.nyxid.service("robot")).collect());
	let url = setup.guild.url.clone();
	setup.nyxid.slow(SLOW);
	let others = async {
		until("the crowd is there", 10, async || Ok((setup.nyxid.most_at_once("eve") >= 8).then_some(()))).await?;
		tokio::time::sleep(Duration::from_millis(500)).await;
		// This also asks who belongs to the organization, which Guild does in its own name.
		let checks = setup.nyxid.checks().len();
		let change = UpdateWorkspace { name: Some("South".into()), ..Default::default() };
		let key = random();
		let changed = ann.update_workspace(&setup.workspace.id, setup.workspace.revision, &change, &key);
		let (changed, products) = tokio::join!(changed, crowd(&url, "/v1/me", robots));
		assert_eq!(changed?.name, "South");
		assert!(setup.nyxid.checks().len() > checks);
		assert_eq!(products?, (20, 0));
		Outcome::Ok(())
	};
	let (eves, her_workspaces) = (vec![eve.clone(); 80], vec![eve; 80]);
	let (some, more, others) =
		tokio::join!(crowd(&url, "/v1/me", eves), crowd(&url, "/v1/me/workspaces", her_workspaces), others,);
	others?;
	let (some, more) = (some?, more?);
	let (answered, refused) = (some.0 + more.0, some.1 + more.1);
	assert!(answered >= 8 && refused > 0, "{answered} were answered and {refused} refused");
	assert_eq!(setup.nyxid.most_at_once("eve"), 8);
	assert!(setup.nyxid.most_at_once("robot") > 8, "a product has no limit of a person");
	let metrics = reqwest::get(&setup.guild.replicas[0].metrics).await?.text().await?;
	let count = |start: &str| metrics.lines().find_map(|line| line.strip_prefix(start)?.trim().parse().ok());
	assert_eq!(count(r#"guild_limited_total{limit="questions_to_nyxid"}"#), Some(refused));
	assert_eq!(count(r#"guild_identity_checks_total{result="silent"}"#), Some(0), "NyxID answered every question");
	setup.nyxid.slow(Duration::ZERO);
	setup.clean().await
}

/// Whoever runs Guild sees how much nobody has read yet, and how often that was too much.
#[tokio::test(flavor = "multi_thread")]
async fn what_nobody_reads_is_measured() -> Outcome {
	let setup = Setup::with(1, vec![("GUILD_MAX_UNREAD_MIB", "8".into())]).await?;
	let (ann, id) = (setup.person("ann"), &setup.workspace.id);
	let large = json!({ "title": "Large", "goal": "字".repeat(20_000), "start": false });
	let large: CreateWorkItem = serde_json::from_value(large)?;
	for _ in 0..20 {
		ann.create_work_item(id, &large, &random()).await?;
	}
	let measured = async |name: &str| {
		let page = reqwest::get(&setup.guild.replicas[0].metrics).await?.text().await?;
		let value = page.lines().find_map(|line| line.strip_prefix(name)?.trim().parse::<i64>().ok());
		Outcome::Ok(value.unwrap_or_default())
	};
	// More than one person can leave here, but one answer always fits.
	let page = format!("/v1/workspaces/{id}/work-items?limit=200");
	let (unread, status) = ask_only(&setup.guild.replicas[0].url, &setup.nyxid.person("ann"), &page).await?;
	assert_eq!(status, "200");
	assert!(measured("guild_unread_bytes").await? > 1 << 20);
	let refused = ann.get_workspace(id).await.expect_err("there is no room");
	assert_eq!(refused.code(), Some(ErrorCode::Unavailable));
	assert_eq!(measured(r#"guild_limited_total{limit="unread_answers"}"#).await?, 1);
	drop(unread);
	let nothing = async || Ok((measured("guild_unread_bytes").await? == 0).then_some(()));
	until("nothing is unread", 10, nothing).await?;
	ann.get_workspace(id).await?;
	setup.clean().await
}

/// Together, many people can take every place of a replica. Whoever then finds none may try again, and it is no
/// outage of NyxID, which was never asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_crowd_of_many_people_is_no_outage() -> Outcome {
	let setup = Setup::new(1).await?;
	let people: Vec<_> = (0..40).map(|n| setup.nyxid.person(&format!("guest-{n}"))).collect();
	let url = setup.guild.url.clone();
	// Whoever waited for a place until the others are done would have 2 of the 5 seconds left, which is too little.
	setup.nyxid.slow(Duration::from_secs(3));
	let (answered, refused) = crowd(&url, "/v1/me", people.clone()).await?;
	assert!(answered > 0 && refused > 0, "{answered} were answered and {refused} refused");
	let metrics = reqwest::get(&setup.guild.replicas[0].metrics).await?.text().await?;
	let count = |start: &str| metrics.lines().find_map(|line| line.strip_prefix(start)?.trim().parse().ok());
	assert_eq!(count(r#"guild_limited_total{limit="questions_to_nyxid"}"#), Some(refused));
	assert_eq!(count(r#"guild_identity_checks_total{result="silent"}"#), Some(0), "NyxID answered every question");
	assert_eq!(setup.guild.logged("NyxID does not answer"), 0);
	setup.nyxid.slow(Duration::ZERO);
	assert_eq!(crowd(&url, "/v1/me", people).await?, (40, 0));
	setup.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_keys_of_one_owner_share_their_places_and_take_none_from_the_owner() -> Outcome {
	let setup = Setup::new(1).await?;
	let (url, bob) = (setup.guild.url.clone(), setup.nyxid.person("bob"));
	let keys: Vec<_> = (0..20).map(|_| setup.nyxid.agent_key("bob").0).collect();
	let me = "/v1/me";
	// Guild learns whose they are, and an event makes it forget that they count.
	assert_eq!(crowd(&url, me, keys.clone()).await?, (20, 0));
	let told = setup.nyxid.tell(&url, "user.sessions_revoked", json!({ "user_id": "bob" })).await?;
	assert!(told.is_success(), "{told}");
	setup.nyxid.count_anew();
	setup.nyxid.slow(SLOW);
	let (new, _) = setup.nyxid.agent_key("eve");
	let (known, own, unknown) =
		tokio::join!(crowd(&url, me, keys), crowd(&url, me, vec![bob; 8]), crowd(&url, me, vec![new; 40]));
	assert_eq!((own?, known?), ((8, 0), (20, 0)));
	assert!(unknown?.0 >= 8);
	assert_eq!(setup.nyxid.most_at_once("keys of bob"), 8);
	assert_eq!(setup.nyxid.most_at_once("keys of eve"), 8);
	setup.nyxid.slow(Duration::ZERO);
	setup.clean().await
}
