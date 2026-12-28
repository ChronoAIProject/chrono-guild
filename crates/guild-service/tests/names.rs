//! What people are called. NyxID says it, and an admin can choose another name.

mod support;

use std::time::Duration;

use guild_client::{
	Client,
	contract::{common::*, error::ErrorCode, event::EventBody, ids::WorkspaceId, operation::EventQuery, org::*},
};
use serde_json::{Value, json};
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

/// The claims of a token whose client asked for the person's profile.
fn claims(client: &str, subject: &str) -> Value {
	let mut claims = NyxId::claims(Some(client), subject);
	claims["scope"] = "openid profile".into();
	claims
}

struct Setup {
	nyxid: NyxId,
	guild: Guild,
	/// Of the organization. Ann made it.
	workspace: WorkspaceId,
}

impl Setup {
	async fn new(replicas: usize) -> Outcome<Self> {
		let nyxid = NyxId::start().await?;
		nyxid.allow_roles(true);
		nyxid.set_role(ORG, "ann", Some("admin"));
		let mut guild = Guild::serve(&nyxid).await?;
		guild.settings.push(("GUILD_NYXID_SERVICE_ACCOUNTS", "robot".into()));
		for _ in 0..replicas {
			guild.add().await?;
		}
		let ann = client(&guild.url, &nyxid.sign(&claims("board", "ann")));
		// A replica finds out soon after its start that NyxID answers.
		let made = until("ann can create a workspace", 30, async || {
			Ok(ann.create_workspace(&wanted(Owner::Organization(ORG.into())), &random()).await.ok())
		});
		let workspace = made.await?.id;
		// Only someone new shows it, because a member is let in before.
		for (n, replica) in guild.replicas.iter().enumerate() {
			let who = format!("first-{n}");
			nyxid.set_role(ORG, &who, Some("member"));
			let first = client(&replica.url, &nyxid.sign(&claims("board", &who)));
			until("every replica follows NyxID", 30, async || Ok(first.get_workspace(&workspace).await.ok())).await?;
		}
		Ok(Self { nyxid, guild, workspace })
	}

	/// A new token each time, so the first request with it always asks NyxID.
	fn person(&self, name: &str) -> Client {
		client(&self.guild.url, &self.nyxid.sign(&claims("board", name)))
	}

	async fn member(&self, who: &str) -> Outcome<Member> {
		let all = self.guild.all("members").await?;
		let doc = all.into_iter().find(|doc| doc["member"]["subject"] == who).ok_or("nobody has this subject")?;
		Ok(serde_json::from_value(doc["member"].clone())?)
	}

	async fn name(&self, who: &str) -> Outcome<String> {
		Ok(self.member(who).await?.display_name)
	}

	/// Someone of the organization comes in with this token, and is called so.
	async fn enters(&self, who: &str, claims: &Value) -> Outcome<String> {
		self.nyxid.set_role(ORG, who, Some("member"));
		let person = client(&self.guild.url, &self.nyxid.sign(claims));
		let members = person.list_members(&self.workspace, &PageQuery::default()).await?.items;
		let name = members.into_iter().find(|one| one.subject == who).expect("they entered").display_name;
		assert_eq!(name, self.name(who).await?);
		Ok(name)
	}

	/// How often the workspace heard that the name of someone changed.
	async fn told(&self) -> Outcome<usize> {
		let query = EventQuery { limit: Some(200), ..Default::default() };
		let events = self.person("ann").list_events(&self.workspace, &query).await?.items;
		let renamed = |body: &EventBody| match body {
			EventBody::MemberUpdated(member) => member.change.fields == ["display_name"],
			_ => false,
		};
		Ok(events.iter().filter(|event| renamed(&event.body)).count())
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn the_answer_of_nyxid_names_a_person_and_nobody_else() -> Outcome {
	let setup = Setup::new(1).await?;
	let nyxid = &setup.nyxid;
	assert_eq!(setup.name("ann").await?, "Ann");
	nyxid.call("kim", "  Kim Müller ");
	assert_eq!(setup.enters("kim", &claims("board", "kim")).await?, "Kim Müller");
	nyxid.call("long", "é".repeat(101));
	assert_eq!(setup.enters("long", &claims("board", "long")).await?, "é".repeat(100));
	let bad = [json!(""), json!(" \n\t "), json!(7), json!(null), json!(["Kim"]), json!({ "a": 1 })];
	for (n, bad) in bad.into_iter().enumerate() {
		let who = format!("bad-{n}");
		nyxid.call(&who, bad);
		assert_eq!(setup.enters(&who, &claims("board", &who)).await?, who);
	}

	// Without `profile` NyxID says no name, and one in the token does not count.
	let mut token = NyxId::claims(Some("board"), "tom");
	token["name"] = "Someone in a token".into();
	assert_eq!(setup.enters("tom", &token).await?, "tom");
	// The runner's client counts here, but it is not only for people.
	assert_eq!(setup.enters("ron", &claims("runner", "ron")).await?, "ron");
	for (who, mark, value) in [("lent", "delegated", json!(true)), ("acted", "act", json!({ "sub": "other" }))] {
		let mut token = claims("board", who);
		token[mark] = value;
		assert_eq!(setup.enters(who, &token).await?, who);
	}
	let mut account = claims("board", "robot");
	account["sa"] = true.into();
	assert_eq!(setup.enters("robot", &account).await?, "robot");
	nyxid.set_role(ORG, "gone", Some("member"));
	nyxid.revoke("gone");
	let gone = setup.person("gone").get_workspace(&setup.workspace).await;
	assert_eq!(code(gone), Some(ErrorCode::Unauthenticated));
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_new_has_their_name_at_once_and_costs_one_question() -> Outcome {
	let setup = Setup::new(2).await?;
	let (id, nyxid) = (&setup.workspace, &setup.nyxid);
	nyxid.set_role(ORG, "bob", Some("member"));
	let token = nyxid.sign(&claims("board", "bob"));
	let [here, there] = [0, 1].map(|n| client(&setup.guild.replicas[n].url, &token));
	// Bob reads something else first, so the answer about the token is in the cache when they come in.
	here.list_runtimes(&Default::default()).await?;
	let before = nyxid.questions();
	there.list_runtimes(&Default::default()).await?;
	assert_eq!(nyxid.questions(), before, "the answer is not in the cache");
	there.get_workspace(id).await?;
	assert_eq!((setup.name("bob").await?.as_str(), nyxid.questions() - before), ("Bob", 1));

	let (member, before, told) = (setup.member("bob").await?, nyxid.questions(), setup.told().await?);
	let asked = nyxid.questions() - before;
	for person in [&here, &there].repeat(5) {
		person.list_members(id, &PageQuery::default()).await?;
	}
	assert_eq!(nyxid.questions() - before, asked, "an ordinary read asks again");
	assert_eq!((setup.member("bob").await?, setup.told().await?), (member, told), "an ordinary read writes");

	// NyxID does not answer, and nobody is kept out for a name.
	nyxid.set_role(ORG, "cat", Some("member"));
	let cat = setup.person("cat");
	// On a busy machine an answer can miss the cache, and then the next request asks for it again.
	let cached = until("the answer is in the cache", 20, async || {
		let before = nyxid.questions();
		cat.list_runtimes(&Default::default()).await?;
		Ok((nyxid.questions() == before).then_some(()))
	});
	cached.await?;
	nyxid.answer_instead(Some((500, "{}")));
	cat.get_workspace(id).await?;
	assert_eq!(setup.name("cat").await?, "cat");
	nyxid.answer_instead(None);
	setup.person("cat").get_workspace(id).await?;
	assert_eq!(setup.name("cat").await?, "Cat");
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_follows_nyxid_until_an_admin_chooses_one() -> Outcome {
	let setup = Setup::new(1).await?;
	let (id, nyxid, ann) = (&setup.workspace, &setup.nyxid, setup.person("ann"));
	setup.enters("bob", &claims("board", "bob")).await?;
	let key = format!("{id}/bob");
	let before_names = async |name: &str| {
		let change = |doc: &mut Value| {
			doc["member"]["display_name"] = name.into();
			doc.as_object_mut().unwrap().remove("named_ms").expect("it says when NyxID was asked");
		};
		setup.guild.edit("members", &key, change).await
	};

	// Someone who is listed by their subject id gets their name when they come in.
	before_names("bob").await?;
	let (first, told) = (setup.member("bob").await?, setup.told().await?);
	let bob = setup.person("bob");
	bob.get_workspace(id).await?;
	let named = setup.member("bob").await?;
	assert_eq!((named.display_name.as_str(), named.revision.0), ("Bob", first.revision.0 + 1));
	assert_eq!((named.id, named.role, setup.told().await?), (first.id, first.role, told + 1));

	// They change it in NyxID. A write asks NyxID each time, and a read when the last answer is too old.
	nyxid.call("bob", "Bobby");
	bob.get_workspace(id).await?;
	assert_eq!(setup.name("bob").await?, "Bob", "the cache says no name");
	let task = |title: &str| serde_json::from_value(json!({ "title": title, "goal": "x" })).unwrap();
	bob.create_work_item(id, &task("One"), &random()).await?;
	assert_eq!(setup.name("bob").await?, "Bobby");
	nyxid.call("bob", "Rob");
	setup.person("bob").get_workspace(id).await?;
	assert_eq!(setup.name("bob").await?, "Rob");
	// A client without `profile` learns no name, and takes none away.
	client(&setup.guild.url, &nyxid.person("bob")).get_workspace(id).await?;
	assert_eq!(setup.name("bob").await?, "Rob");

	// Whoever changes the role has to send a name. The one that is there does not count as chosen.
	let put = async |role, name: &str| ann.put_member(id, "bob", &PutMember::new(name, role)).await;
	put(Role::Viewer, "Rob").await?;
	nyxid.call("bob", "Robert");
	setup.person("bob").get_workspace(id).await?;
	assert_eq!(setup.name("bob").await?, "Robert");
	assert_eq!(setup.member("bob").await?.role, Role::Viewer);

	put(Role::Member, "Bob from sales").await?;
	setup.person("bob").create_work_item(id, &task("Two"), &random()).await?;
	assert_eq!(setup.name("bob").await?, "Bob from sales");
	// The subject id is no name, so NyxID says it again.
	put(Role::Member, "bob").await?;
	assert_eq!(setup.name("bob").await?, "bob");
	setup.person("bob").get_workspace(id).await?;
	assert_eq!(setup.name("bob").await?, "Robert");

	// From before Guild knew where a name came from.
	before_names("Someone else").await?;
	setup.person("bob").create_work_item(id, &task("Three"), &random()).await?;
	assert_eq!(setup.name("bob").await?, "Someone else");

	// Who comes back by a link keeps a chosen name, and gets the newest one of NyxID otherwise.
	let own = wanted(Owner::Person("ann".into()));
	let own = ann.create_workspace(&own, &random()).await?.id;
	let come_back = async || -> Outcome<String> {
		let _ = ann.remove_member(&own, "bob").await;
		let link = ann.create_invitation(&own, &CreateInvitation { role: Role::Member }, &random()).await?;
		let token = InvitationToken { token: link.token };
		Ok(setup.person("bob").accept_invitation(&own, &link.invitation.id, &token, &random()).await?.display_name)
	};
	assert_eq!(come_back().await?, "Robert");
	nyxid.call("bob", "Bert");
	assert_eq!(come_back().await?, "Bert");
	ann.put_member(&own, "bob", &PutMember::new("Chosen", Role::Member)).await?;
	assert_eq!(come_back().await?, "Chosen");
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_answer_does_not_bring_back_an_old_name() -> Outcome {
	let setup = Setup::new(2).await?;
	let (id, nyxid) = (&setup.workspace, &setup.nyxid);
	setup.enters("bob", &claims("board", "bob")).await?;
	let (first, told) = (setup.member("bob").await?, setup.told().await?);

	nyxid.call("bob", "Old");
	nyxid.slow(Duration::from_secs(2));
	let late = setup.person("bob");
	let late = tokio::spawn({
		let id = id.clone();
		async move { late.get_workspace(&id).await }
	});
	let asked = nyxid.questions();
	until("NyxID was asked", 10, async || Ok((nyxid.questions() > asked).then_some(()))).await?;
	nyxid.slow(Duration::ZERO);
	nyxid.call("bob", "New");
	// Twenty requests at once hear the new name, and one of them writes it.
	let many = (0..20).map(|n| {
		let token = nyxid.sign(&claims("board", "bob"));
		let person = client(&setup.guild.replicas[n % 2].url, &token);
		async move { person.get_workspace(id).await }
	});
	for answer in futures_util::future::join_all(many).await {
		answer?;
	}
	assert!(!late.is_finished(), "the old answer came too early for this test");
	late.await??;
	let now = setup.member("bob").await?;
	assert_eq!((now.display_name.as_str(), now.revision.0), ("New", first.revision.0 + 1));
	assert_eq!(setup.told().await?, told + 1);
	setup.guild.clean().await
}
