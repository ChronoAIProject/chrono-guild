//! Links that let a person join a workspace.

mod support;

use futures_util::future::join_all;
use guild_client::{
	Client, Error,
	contract::{
		ask::StopReason, common::*, error::ErrorCode, event::*, ids::*, inbox::*, operation::EventQuery, org::*,
	},
};
use mongodb::bson::{Document, doc};
use support::*;

/// A workspace of Alice.
struct Setup {
	guild: Guild,
	alice: Client,
	id: WorkspaceId,
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn wanted(owner: Owner) -> CreateWorkspace {
	CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner,
		name: "Garden".into(),
		key_prefix: "GARDEN".into(),
		spend_unit: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	}
}

fn with(token: &str) -> InvitationToken {
	InvitationToken { token: token.into() }
}

impl Setup {
	async fn new() -> Outcome<Self> {
		let guild = Guild::start(2).await?;
		let alice = client(&guild.url, "dev-person-alice");
		let id = alice.create_workspace(&wanted(Owner::Person("alice".into())), &random()).await?.id;
		Ok(Self { guild, alice, id })
	}

	fn person(&self, name: &str) -> Client {
		client(&self.guild.url, &format!("dev-person-{name}"))
	}

	async fn put(&self, name: &str, role: Role) -> Outcome<Member> {
		Ok(self.alice.put_member(&self.id, name, &PutMember::new(name, role)).await?)
	}

	async fn link(&self, maker: &Client, role: Role) -> Result<NewInvitation, Error> {
		maker.create_invitation(&self.id, &CreateInvitation { role }, &random()).await
	}

	async fn accept(&self, who: &Client, link: &NewInvitation) -> Result<Member, Error> {
		who.accept_invitation(&self.id, &link.invitation.id, &with(&link.token), &random()).await
	}

	async fn preview(&self, who: &Client, link: &NewInvitation) -> Result<InvitationPreview, Error> {
		who.preview_invitation(&self.id, &link.invitation.id, &with(&link.token)).await
	}

	async fn open(&self) -> Outcome<Vec<Invitation>> {
		Ok(self.alice.list_invitations(&self.id, &PageQuery::default()).await?.items)
	}

	async fn set(&self, state: Lifecycle) -> Outcome {
		let now = self.alice.get_workspace(&self.id).await?;
		let change = UpdateWorkspace { state: Some(state), ..Default::default() };
		self.alice.update_workspace(&self.id, now.revision, &change, &random()).await?;
		Ok(())
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_joins_once_with_a_link() -> Outcome {
	let setup = Setup::new().await?;
	let (id, alice, bob) = (&setup.id, &setup.alice, setup.person("bob"));
	let link = setup.link(alice, Role::Member).await?;
	let days = link.invitation.expires_at.0 - link.invitation.created_at.0;
	assert_eq!(days.as_hours(), 7 * 24);
	assert_eq!(setup.open().await?, std::slice::from_ref(&link.invitation));

	// Looking changes nothing, also twice.
	for _ in 0..2 {
		let seen = setup.preview(&bob, &link).await?;
		assert_eq!((&*seen.workspace_name, seen.role, seen.current_role), ("Garden", Role::Member, None));
		assert_eq!(seen.expires_at, link.invitation.expires_at);
	}
	assert_eq!(code(bob.get_workspace(id).await), Some(ErrorCode::NotFound));

	let accept = || async { bob.accept_invitation(id, &link.invitation.id, &with(&link.token), "once").await };
	let member = accept().await?;
	assert_eq!((&*member.subject, member.role, member.active), ("bob", Role::Member, true));
	// The answer got lost, so the same request comes again.
	assert_eq!(accept().await?, member);
	assert_eq!(bob.get_workspace(id).await?.name, "Garden");
	assert_eq!(setup.open().await?, []);
	assert_eq!(code(setup.accept(&setup.person("carol"), &link).await), Some(ErrorCode::NotFound));

	let events = alice.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	let joined = |event: &Event| matches!(&event.body, EventBody::MemberUpdated(m) if m.change.id == member.id);
	let joined: Vec<_> = events.iter().filter(|event| joined(event)).collect();
	assert_eq!((joined.len(), joined[0].actorid.as_deref()), (1, Some(member.id.as_str())));

	// The records say who did what with which link, and nothing holds the token.
	let audit = alice.list_audit(id, &PageQuery { limit: Some(200), cursor: None }).await?.items;
	for (operation, subject) in [("createInvitation", "alice"), ("acceptInvitation", "bob")] {
		let found = audit.iter().find(|r| r.operation == operation && r.outcome == AuditOutcome::Allowed);
		let found = found.ok_or("there is no record")?;
		assert_eq!((&*found.subject, &*found.target), (subject, link.invitation.id.as_str()));
	}
	assert!(!serde_json::to_string(&audit)?.contains(&link.token));
	assert_eq!(setup.guild.logged(&link.token), 0);
	setup.guild.clean().await
}

/// The first answer to a request is kept for repeats, but not this secret.
#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_request_gets_a_new_token_for_the_same_link() -> Outcome {
	let setup = Setup::new().await?;
	let (alice, bob) = (&setup.alice, setup.person("bob"));
	let make = || alice.create_invitation(&setup.id, &CreateInvitation { role: Role::Viewer }, "once");
	let (first, second) = (make().await?, make().await?);
	assert_eq!(first.invitation, second.invitation);
	assert_ne!(first.token, second.token);
	assert_eq!(setup.open().await?.len(), 1);
	assert_eq!(code(setup.preview(&bob, &first).await), Some(ErrorCode::NotFound));

	let stored = setup.guild.data().await?;
	for name in stored.list_collection_names().await? {
		let mut found = stored.collection::<Document>(&name).find(doc! {}).await?;
		while found.advance().await? {
			let bytes = found.current().as_bytes();
			let there = bytes.windows(second.token.len()).any(|part| part == second.token.as_bytes());
			assert!(!there, "{name} holds the token");
		}
		let opened = setup.guild.all(&name).await?;
		assert!(opened.iter().all(|body| !body.to_string().contains(&second.token)), "{name} holds the token");
	}

	setup.accept(&bob, &second).await?;
	assert_eq!(code(make().await), Some(ErrorCode::NotFound));
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_gives_no_more_than_its_maker_may() -> Outcome {
	let setup = Setup::new().await?;
	let (id, alice) = (&setup.id, &setup.alice);
	let [bob, carol, dave] = ["bob", "carol", "dave"].map(|name| setup.person(name));
	setup.put("bob", Role::Admin).await?;
	setup.put("carol", Role::Member).await?;
	for (maker, role, refused) in [
		(alice, Role::Owner, ErrorCode::InvalidRequest),
		(&bob, Role::Owner, ErrorCode::InvalidRequest),
		(&bob, Role::Admin, ErrorCode::Forbidden),
		(&carol, Role::Viewer, ErrorCode::Forbidden),
		(&dave, Role::Viewer, ErrorCode::NotFound),
		(&client(&setup.guild.url, "dev-service-alice"), Role::Viewer, ErrorCode::PersonRequired),
	] {
		assert_eq!(code(setup.link(maker, role).await), Some(refused), "{role:?}");
	}
	let link = setup.link(&bob, Role::Member).await?;
	assert_eq!(code(carol.list_invitations(id, &PageQuery::default()).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(carol.revoke_invitation(id, &link.invitation.id).await), Some(ErrorCode::Forbidden));

	// Only a person can join.
	let service = client(&setup.guild.url, "dev-service-dave");
	assert_eq!(code(setup.accept(&service, &link).await), Some(ErrorCode::PersonRequired));

	// Whoever is here keeps their role, and the link stays for someone else.
	let admin = setup.link(alice, Role::Admin).await?;
	assert_eq!(setup.preview(&carol, &admin).await?.current_role, Some(Role::Member));
	assert_eq!(code(setup.accept(&carol, &admin).await), Some(ErrorCode::AlreadyExists));
	assert_eq!(carol.get_me().await?.memberships[0].role, Role::Member);
	assert_eq!(setup.accept(&dave, &admin).await?.role, Role::Admin);
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn every_link_that_does_not_work_gets_the_same_answer() -> Outcome {
	let setup = Setup::new().await?;
	let (id, alice, bob) = (&setup.id, &setup.alice, setup.person("bob"));
	let make = || setup.link(alice, Role::Member);
	let (used, revoked, expired, open) = (make().await?, make().await?, make().await?, make().await?);
	setup.accept(&setup.person("carol"), &used).await?;
	for _ in 0..2 {
		alice.revoke_invitation(id, &revoked.invitation.id).await?;
	}
	let past = |doc: &mut serde_json::Value| doc["invitation"]["expires_at"] = "2026-01-01T00:00:00Z".into();
	setup.guild.edit("invitations", &format!("{id}/{}", expired.invitation.id), past).await?;
	assert_eq!(setup.open().await?, std::slice::from_ref(&open.invitation));

	let nobody = Client::new(reqwest::Client::new(), &setup.guild.url, None);
	let unknown: InvitationId = "inv_01jgfj0000e8g9q8q8q8q8q8q8".to_owned().try_into()?;
	let elsewhere: WorkspaceId = "wsp_01jgfj0000e8g9q8q8q8q8q8q8".to_owned().try_into()?;
	let mut answers = vec![];
	for (workspace, link, token) in [
		(id, &used.invitation.id, &used.token),
		(id, &revoked.invitation.id, &revoked.token),
		(id, &expired.invitation.id, &expired.token),
		(id, &unknown, &open.token),
		(id, &open.invitation.id, &used.token),
		(&elsewhere, &open.invitation.id, &open.token),
	] {
		let token = with(token);
		let refused = bob.preview_invitation(workspace, link, &token).await.unwrap_err();
		answers.push(refused.to_string());
		let refused = bob.accept_invitation(workspace, link, &token, &random()).await.unwrap_err();
		answers.push(refused.to_string());
		// Someone who is not signed in learns nothing at all.
		let refused = nobody.preview_invitation(workspace, link, &token).await;
		assert_eq!(code(refused), Some(ErrorCode::Unauthenticated));
	}
	assert_eq!(code(setup.preview(&nobody, &open).await), Some(ErrorCode::Unauthenticated));
	assert_eq!(code(setup.accept(&nobody, &open).await), Some(ErrorCode::Unauthenticated));
	assert!(answers[0].contains("not_found (404): This invitation link does not work any more."), "{}", answers[0]);
	assert!(answers.iter().all(|answer| *answer == answers[0]), "{answers:?}");
	setup.accept(&bob, &open).await?;
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn links_end_with_the_right_to_make_them() -> Outcome {
	let setup = Setup::new().await?;
	let (alice, bob, guest) = (&setup.alice, setup.person("bob"), setup.person("guest"));
	let left = async || Outcome::Ok(setup.open().await?.into_iter().map(|link| link.role).collect::<Vec<_>>());
	setup.put("bob", Role::Owner).await?;
	let (admin, member) = (setup.link(&bob, Role::Admin).await?, setup.link(&bob, Role::Member).await?);
	setup.put("bob", Role::Admin).await?;
	assert_eq!(left().await?, [Role::Member]);
	setup.put("bob", Role::Member).await?;
	assert_eq!(left().await?, []);
	// They do not come back with the role.
	setup.put("bob", Role::Owner).await?;
	for link in [&admin, &member] {
		assert_eq!(code(setup.preview(&guest, link).await), Some(ErrorCode::NotFound));
	}

	let (of_bob, of_alice) = (setup.link(&bob, Role::Viewer).await?, setup.link(alice, Role::Admin).await?);
	alice.remove_member(&setup.id, "bob").await?;
	assert_eq!(setup.open().await?, std::slice::from_ref(&of_alice.invitation));
	assert_eq!(code(setup.accept(&guest, &of_bob).await), Some(ErrorCode::NotFound));

	setup.set(Lifecycle::Archived).await?;
	assert_eq!(left().await?, []);
	assert_eq!(code(setup.link(alice, Role::Member).await), Some(ErrorCode::InvalidState));
	setup.set(Lifecycle::Active).await?;
	assert_eq!(code(setup.accept(&guest, &of_alice).await), Some(ErrorCode::NotFound));

	// Someone who was here before is the same member again.
	let back = setup.accept(&bob, &setup.link(alice, Role::Viewer).await?).await?;
	let members = alice.list_members(&setup.id, &PageQuery::default()).await?.items;
	assert_eq!(members.iter().filter(|m| m.subject == "bob").collect::<Vec<_>>(), [&back]);
	assert_eq!((back.role, back.active), (Role::Viewer, true));
	setup.guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_one_of_many_gets_in_and_links_are_few() -> Outcome {
	let setup = Setup::new().await?;
	let link = setup.link(&setup.alice, Role::Member).await?;
	let people: Vec<_> = (0..8).map(|n| setup.person(&format!("guest{n}"))).collect();
	let outcomes = join_all(people.iter().map(|person| setup.accept(person, &link))).await;
	let (joined, refused): (Vec<_>, Vec<_>) = outcomes.into_iter().partition(Result::is_ok);
	assert_eq!(joined.len(), 1);
	assert!(refused.into_iter().all(|outcome| code(outcome) == Some(ErrorCode::NotFound)));
	assert_eq!(setup.alice.list_members(&setup.id, &PageQuery::default()).await?.items.len(), 2);

	for _ in 0..49 {
		setup.link(&setup.alice, Role::Viewer).await?;
	}
	// Requests at the same moment do not get past the limit either.
	let last = join_all((0..4).map(|_| setup.link(&setup.alice, Role::Viewer))).await;
	assert_eq!(last.iter().filter(|outcome| outcome.is_ok()).count(), 1);
	for refused in last.into_iter().filter_map(Result::err) {
		let Error::Refused(refusal) = refused else { return Err(refused.into()) };
		let told = (refusal.problem.code, refusal.problem.limit);
		assert_eq!(told, (ErrorCode::LimitReached, Some(StopReason::InvitationsPerWorkspace)));
	}
	setup.guild.clean().await
}

/// While Guild cannot ask who belongs to an organization, nobody joins its workspaces with a link.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_joins_a_workspace_of_an_organization_unchecked() -> Outcome {
	let setup = Setup::new().await?;
	let (root, bob) = (setup.person("root"), setup.person("bob"));
	let id = root.create_workspace(&wanted(Owner::Organization("org".into())), &random()).await?.id;
	let link = root.create_invitation(&id, &CreateInvitation { role: Role::Viewer }, &random()).await?;
	let refused = bob.accept_invitation(&id, &link.invitation.id, &with(&link.token), &random()).await;
	assert_eq!(code(refused), Some(ErrorCode::Unavailable));
	assert_eq!(bob.get_me().await?.memberships, []);
	assert_eq!(root.list_invitations(&id, &PageQuery::default()).await?.items, [link.invitation]);
	setup.guild.clean().await
}
