//! Changes to a workspace.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::StopReason, common::*, error::ErrorCode, event::*, lifecycle::Status, operation::EventQuery, org::*,
		runtime::*, work::*,
	},
};
use serde_json::{Value, json};
use support::*;

async fn open(guild: &Guild, ceilings: Limits) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::limited(callers, Delivery::Stream, 1, 100, WorkspaceLimits { ceilings, period_seconds: None }).await
}

fn runs(most: u32) -> Limits {
	Limits { max_runs_per_period: Some(most), ..Default::default() }
}

fn limited(ceilings: Limits) -> UpdateWorkspace {
	let limits = exactly(&WorkspaceLimits { ceilings, period_seconds: None });
	UpdateWorkspace { limits: Some(limits), ..Default::default() }
}

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

/// Every change is made to the workspace as it is now.
async fn change(office: &Office, person: &Client, wanted: &UpdateWorkspace) -> Result<Workspace, Error> {
	let now = office.person.get_workspace(&office.workspace.id).await?;
	person.update_workspace(&now.id, now.revision, wanted, &random()).await
}

async fn take(office: &Office, item: &WorkItem) -> Result<Briefing, Error> {
	office.worker(0).claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await
}

async fn holds(office: &Office, item: &WorkItem) -> Outcome<Vec<Hold>> {
	Ok(office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?.holds)
}

async fn turns(office: &Office, item: &WorkItem, wanted: &[Hold]) -> Outcome {
	until("the holds change", 60, async || Ok((holds(office, item).await? == wanted).then_some(()))).await
}

async fn changes(office: &Office) -> Outcome<Vec<WorkspaceChanged>> {
	let query = EventQuery { limit: Some(200), ..Default::default() };
	let events = office.person.list_events(&office.workspace.id, &query).await?.items;
	let changed = events.into_iter().filter_map(|event| match event.body {
		EventBody::WorkspaceUpdated(change) => Some(change),
		_ => None,
	});
	Ok(changed.collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn work_goes_on_when_a_limit_rises() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, runs(1)).await?;
	// More than one look of the background worker takes.
	let mut items = vec![];
	for _ in 0..130 {
		items.push(office.assign(0).await?);
	}
	take(&office, &items[0]).await?;
	for item in [&items[1], &items[129]] {
		turns(&office, item, &[Hold::Limit]).await?;
	}
	change(&office, &office.person, &limited(runs(2))).await?;
	for item in [&items[1], &items[129]] {
		turns(&office, item, &[]).await?;
	}
	take(&office, &items[129]).await?;
	assert_eq!(code(take(&office, &items[1]).await), Some(ErrorCode::NotClaimable));
	turns(&office, &items[1], &[Hold::Limit]).await?;

	// Without a value of its own, the workspace has the default.
	change(&office, &office.person, &limited(Limits::default())).await?;
	turns(&office, &items[1], &[]).await?;
	// A lower limit acts at once and ends no run.
	change(&office, &office.person, &limited(runs(2))).await?;
	assert_eq!(code(take(&office, &items[1]).await), Some(ErrorCode::NotClaimable));
	turns(&office, &items[2], &[Hold::Limit]).await?;
	let running = office.person.get_work_item(&office.workspace.id, items[0].id.as_str()).await?;
	assert_eq!(running.status, Status::Working);
	guild.clean().await
}

/// This limit is not one of a period, and holds what is below the root.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_spend_limit_reaches_work_below_a_root() -> Outcome {
	let guild = Guild::start(2).await?;
	let spend = |most| Limits { max_spend_micros_per_root: Some(most), ..Default::default() };
	let office = open(&guild, spend(50)).await?;
	let root = office.assign(0).await?;
	let mut below = office.task(0);
	below.parent_id = Some(root.id.clone());
	let child = office.person.create_work_item(&office.workspace.id, &below, &random()).await?;
	let held = Held::from(&take(&office, &root).await?);
	let usage = Some(Usage { spend_micros: 40, ..Default::default() });
	office.worker(0).heartbeat_run(&held, &Heartbeat { usage, ..Default::default() }).await?;
	assert_eq!(holds(&office, &child).await?, []);
	change(&office, &office.person, &limited(spend(30))).await?;
	turns(&office, &child, &[Hold::Limit]).await?;
	change(&office, &office.person, &limited(spend(60))).await?;
	turns(&office, &child, &[]).await?;
	guild.clean().await
}

/// Two products can each keep something on the same resource, and a change of one limit takes no other away.
#[tokio::test(flavor = "multi_thread")]
async fn a_patch_changes_only_the_keys_that_it_names() -> Outcome {
	let guild = Guild::start(1).await?;
	let ceilings = Limits { max_depth: Some(2), max_children: Some(3), ..Default::default() };
	let office = open(&guild, ceilings.clone()).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let extensions = |all: Value| serde_json::from_value::<UpdateExtensions>(all).unwrap();
	let mine = extensions(json!({ "a.example.com/x": 1, "b.example.com/x": { "deep": null } }));
	let other = extensions(json!({ "a.example.com/x": null, "c.example.com/x": 3, "d.example.com/x": null }));
	let kept = json!({ "b.example.com/x": { "deep": null }, "c.example.com/x": 3 });
	let limits = UpdateLimits { max_children: Some(None), max_attempts: Some(Some(1)), ..Default::default() };
	let left = json!({ "max_depth": 2, "max_attempts": 1 });

	let first = UpdateWorkspace { extensions: Some(mine.clone()), ..Default::default() };
	change(&office, alice, &first).await?;
	let ceilings_and_period = UpdateWorkspaceLimits { ceilings: limits.clone(), period_seconds: Some(Some(60)) };
	let next =
		UpdateWorkspace { extensions: Some(other.clone()), limits: Some(ceilings_and_period), ..Default::default() };
	let now = change(&office, alice, &next).await?;
	assert_eq!(json!(now.extensions), kept);
	assert_eq!(json!(now.limits), json!({ "max_depth": 2, "max_attempts": 1, "period_seconds": 60 }));
	assert_eq!(change(&office, alice, &next).await?.revision, now.revision, "a repeat is a change");
	let nothing = UpdateWorkspace { limits: Some(Default::default()), ..Default::default() };
	assert_eq!(change(&office, alice, &nothing).await?.limits, now.limits);

	let task = CreateWorkItem { limits: ceilings, extensions: mine.on(&Default::default()), ..office.task(0) };
	let item = alice.create_work_item(id, &task, &random()).await?;
	let next = UpdateWorkItem { extensions: Some(other), limits: Some(limits), ..Default::default() };
	// An agent may set a limit and not take one away.
	let held = Held::from(&take(&office, &item).await?);
	let by_agent = office.worker(0).during(&held).update_work_item(id, &item.id, item.revision, &next, &random()).await;
	assert!(by_agent.is_err(), "{by_agent:?}");
	let revision = alice.get_work_item(id, item.id.as_str()).await?.revision;
	let now = alice.update_work_item(id, &item.id, revision, &next, &random()).await?;
	assert_eq!((json!(now.extensions), json!(now.limits)), (kept, left));

	// What stays and what is new have room together.
	let many = |from: usize, to: usize| {
		let all = (from..to).map(|n| (format!("e.example.com/n{n}"), Some(json!(n))));
		UpdateWorkItem { extensions: Some(UpdateExtensions(all.collect())), ..Default::default() }
	};
	let now = alice.update_work_item(id, &item.id, now.revision, &many(0, 30), &random()).await?;
	assert_eq!(now.extensions.0.len(), 32);
	let over = alice.update_work_item(id, &item.id, now.revision, &many(30, 31), &random()).await;
	assert_eq!(code(over), Some(ErrorCode::InvalidRequest));
	let large = |name: &str| {
		let all = [(format!("e.example.com/{name}"), Some(json!("x".repeat(9_000))))];
		UpdateWorkItem { extensions: Some(UpdateExtensions(all.into())), ..Default::default() }
	};
	let now = alice.update_work_item(id, &item.id, now.revision, &large("n1"), &random()).await?;
	let over = alice.update_work_item(id, &item.id, now.revision, &large("n2"), &random()).await;
	assert_eq!(code(over), Some(ErrorCode::PayloadTooLarge));
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn admins_change_a_workspace_and_everyone_hears_of_it() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, Limits::default()).await?;
	let (id, alice, bob) = (&office.workspace.id, &office.person, client(&guild.url, "dev-person-bob"));
	let as_role = |role| PutMember::new("Bob", role);
	let named = |name: &str| UpdateWorkspace { name: Some(name.into()), ..Default::default() };
	let viewer = alice.put_member(id, "bob", &as_role(Role::Viewer)).await?;
	let to_bob = UpdateWorkspace { escalation_contact: Some(viewer.id.clone()), ..Default::default() };
	assert_eq!(code(change(&office, alice, &to_bob).await), Some(ErrorCode::InvalidRequest));
	alice.put_member(id, "bob", &as_role(Role::Member)).await?;
	assert_eq!(code(change(&office, &bob, &named("Bob's")).await), Some(ErrorCode::Forbidden));
	assert_eq!(code(change(&office, &office.worker(0), &limited(runs(9))).await), Some(ErrorCode::PersonRequired));
	assert_eq!(changes(&office).await?, []);

	let before = alice.get_workspace(id).await?;
	let renamed = change(&office, alice, &UpdateWorkspace { name: Some("New".into()), ..to_bob.clone() }).await?;
	assert_eq!((&renamed.name[..], &renamed.escalation_contact), ("New", &viewer.id));
	assert_eq!((renamed.revision.0, &renamed.limits), (before.revision.0 + 1, &before.limits));
	assert_eq!(alice.get_workspace(id).await?, renamed);
	let stale = alice.update_workspace(id, before.revision, &named("Old"), &random()).await;
	assert_eq!(code(stale), Some(ErrorCode::RevisionMismatch));
	// The same values again are no change.
	assert_eq!(change(&office, alice, &to_bob).await?.revision, renamed.revision);
	let told = changes(&office).await?;
	assert_eq!(told.len(), 1);
	assert_eq!(told[0].change.fields, ["name", "escalation_contact"]);
	let audit = alice.list_audit(id, &Default::default()).await?.items;
	assert!(audit.iter().any(|r| r.operation == "updateWorkspace" && r.fields == ["name", "escalation_contact"]));

	// Another person takes over when the contact leaves, and that is a change too.
	alice.remove_member(id, "bob").await?;
	let left = alice.get_workspace(id).await?;
	assert_eq!((&left.escalation_contact, left.revision.0), (&before.escalation_contact, renamed.revision.0 + 1));
	assert_eq!(changes(&office).await?[1].change.fields, ["escalation_contact"]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archived_workspace_takes_no_new_work() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, Limits::default()).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let (running, queued) = (office.assign(0).await?, office.assign(0).await?);
	take(&office, &running).await?;
	let state = |state| UpdateWorkspace { state: Some(state), ..Default::default() };
	// An admin changes the rest, but only an owner archives the workspace or uses it again.
	let bob = client(&guild.url, "dev-person-bob");
	alice.put_member(id, "bob", &PutMember::new("Bob", Role::Admin)).await?;
	assert_eq!(code(change(&office, &bob, &state(Lifecycle::Archived)).await), Some(ErrorCode::Forbidden));
	let same = UpdateWorkspace { name: Some("Bob's".into()), ..state(Lifecycle::Active) };
	assert_eq!(change(&office, &bob, &same).await?.name, "Bob's");
	assert_eq!(change(&office, alice, &state(Lifecycle::Archived)).await?.state, Lifecycle::Archived);
	assert_eq!(code(change(&office, &bob, &state(Lifecycle::Active)).await), Some(ErrorCode::Forbidden));
	let new = alice.create_work_item(id, &office.task(0), &random()).await;
	assert_eq!(code(new), Some(ErrorCode::InvalidState));
	assert_eq!(code(change(&office, alice, &limited(runs(9))).await), Some(ErrorCode::InvalidState));
	// What is there goes on.
	take(&office, &queued).await?;
	assert_eq!(alice.get_work_item(id, running.id.as_str()).await?.status, Status::Working);

	change(&office, alice, &state(Lifecycle::Active)).await?;
	office.assign(0).await?;
	guild.clean().await
}

/// Asks for this many at once through both replicas. Returns those that were made, and checks what refused
/// the others.
#[allow(clippy::redundant_closure)]
async fn at_once<T: Send + 'static>(
	guild: &Guild,
	count: usize,
	limit: StopReason,
	make: impl AsyncFn(Client) -> Result<T, Error>,
) -> Outcome<Vec<T>> {
	let people = (0..count).map(|n| client(&guild.replicas[n % 2].url, "dev-person-alice"));
	let mut made = vec![];
	for outcome in futures_util::future::join_all(people.map(|person| make(person))).await {
		match outcome {
			Ok(one) => made.push(one),
			Err(Error::Refused(refusal)) => {
				assert_eq!((refusal.problem.code, refusal.problem.limit), (ErrorCode::LimitReached, Some(limit)));
			}
			Err(error) => return Err(error.into()),
		}
	}
	Ok(made)
}

fn owned_by(owner: Owner) -> CreateWorkspace {
	CreateWorkspace {
		organization_access: None,
		questions_to_people: None,
		owner,
		name: "Test".into(),
		key_prefix: format!("T{}", &random().to_uppercase()[..8]),
		spend_unit: None,
		limits: Default::default(),
		external_id: None,
		extensions: Default::default(),
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn an_owner_has_only_so_many_active_workspaces() -> Outcome {
	let settings =
		vec![("GUILD_MAX_WORKSPACES_PER_PERSON", "3".into()), ("GUILD_MAX_WORKSPACES_PER_ORGANIZATION", "2".into())];
	let guild = Guild::with(2, settings).await?;
	let limit = StopReason::WorkspacesPerOwner;
	let create = async |owner: Owner, person: Client| person.create_workspace(&owned_by(owner), &random()).await;
	let alice = client(&guild.url, "dev-person-alice");
	let hers = Owner::Person("alice".into());
	let own = at_once(&guild, 8, limit, async |person| create(hers.clone(), person).await).await?;
	assert_eq!(own.len(), 3);
	// Another person and an organization each have their own room.
	create(Owner::Person("bob".into()), client(&guild.url, "dev-person-bob")).await?;
	let acme = Owner::Organization("acme".into());
	assert_eq!(at_once(&guild, 6, limit, async |person| create(acme.clone(), person).await).await?.len(), 2);

	let state = |state| UpdateWorkspace { state: Some(state), ..Default::default() };
	let archived = alice.update_workspace(&own[0].id, own[0].revision, &state(Lifecycle::Archived), &random()).await?;
	assert_eq!(at_once(&guild, 6, limit, async |person| create(hers.clone(), person).await).await?.len(), 1);
	let back = alice.update_workspace(&archived.id, archived.revision, &state(Lifecycle::Active), &random()).await;
	assert_eq!(code(back), Some(ErrorCode::LimitReached));
	// Other changes go on, also at the limit.
	let named = UpdateWorkspace { name: Some("New".into()), ..Default::default() };
	alice.update_workspace(&own[1].id, own[1].revision, &named, &random()).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_has_only_so_many_active_private_runtimes() -> Outcome {
	let guild = Guild::with(2, vec![("GUILD_MAX_RUNTIMES_PER_PERSON", "3".into())]).await?;
	let limit = StopReason::RuntimesPerPerson;
	let create = async |visibility, person: Client| {
		let wanted = CreateRuntime {
			name: "Test".into(),
			principal: Some("svc".into()),
			visibility: Some(visibility),
			delivery: Delivery::Stream,
			external_id: None,
		};
		person.create_runtime(&wanted, &random()).await.map(|made| made.runtime)
	};
	let private = async |person| create(RuntimeVisibility::Private, person).await;
	let own = at_once(&guild, 8, limit, private).await?;
	assert_eq!(own.len(), 3);
	let alice = client(&guild.url, "dev-person-alice");
	let public = create(RuntimeVisibility::Public, alice.clone()).await?;
	create(RuntimeVisibility::Private, client(&guild.url, "dev-person-bob")).await?;

	let update = async |runtime: &Runtime, change: UpdateRuntime| {
		let revision = alice.get_runtime(&runtime.id).await?.revision;
		alice.update_runtime(&runtime.id, revision, &change, &random()).await
	};
	let hidden = || UpdateRuntime { visibility: Some(RuntimeVisibility::Private), ..Default::default() };
	let state = |state| UpdateRuntime { state: Some(state), ..Default::default() };
	assert_eq!(code(update(&public, hidden()).await), Some(ErrorCode::LimitReached));
	update(&own[0], state(Lifecycle::Archived)).await?;
	update(&public, hidden()).await?;
	assert_eq!(code(update(&own[0], state(Lifecycle::Active)).await), Some(ErrorCode::LimitReached));
	guild.clean().await
}

fn joins(role: Role) -> PutMember {
	PutMember::new("Bob", role)
}

impl Office {
	async fn everything(&self) -> Outcome<Vec<Event>> {
		let query = EventQuery { limit: Some(200), ..Default::default() };
		Ok(self.person.list_events(&self.workspace.id, &query).await?.items)
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_of_any_role_can_leave() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, Limits::default()).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let first = alice.put_member(id, "bob", &joins(Role::Viewer)).await?;
	for (n, role) in [Role::Viewer, Role::Member, Role::Admin, Role::Owner].into_iter().enumerate() {
		let [bob, there] = [n % 2, (n + 1) % 2].map(|at| client(&guild.replicas[at].url, "dev-person-bob"));
		let came = alice.put_member(id, "bob", &joins(role)).await?;
		assert_eq!((&came.id, came.active), (&first.id, true), "coming back made another member");
		bob.remove_member(id, "bob").await?;
		for bob in [&bob, &there] {
			assert_eq!(code(bob.get_workspace(id).await), Some(ErrorCode::NotFound), "{role:?}");
		}
		assert!(bob.get_my_workspaces().await?.workspaces.iter().all(|one| one.id != *id));

		// The answer was lost, so it comes again. That changes nothing.
		let before = office.everything().await?.len();
		for bob in [&bob, &there] {
			bob.remove_member(id, "bob").await?;
		}
		assert_eq!(office.everything().await?.len(), before);
		let members = alice.list_members(id, &PageQuery::default()).await?.items;
		let left = members.into_iter().find(|one| one.id == first.id).ok_or("the record is gone")?;
		assert_eq!((left.active, left.revision.0), (false, came.revision.0 + 1));
		// Whoever left can do no more than a stranger.
		assert_eq!(code(bob.remove_member(id, "alice").await), Some(ErrorCode::NotFound));
	}
	let audit = alice.list_audit(id, &PageQuery { limit: Some(200), cursor: None }).await?.items;
	let left = audit.iter().filter(|r| r.operation == "removeMember" && r.fields == ["active"]);
	let left: Vec<_> = left.map(|r| (&*r.subject, &*r.target, r.actor.clone())).collect();
	assert_eq!(left, vec![("bob", "bob", Some(Actor::Member(first.id.clone()))); 4]);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_admin_takes_out_others() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, Limits::default()).await?;
	let (id, alice) = (&office.workspace.id, &office.person);
	let [bob, carol, eve] = ["bob", "carol", "eve"].map(|name| client(&guild.url, &format!("dev-person-{name}")));
	alice.put_member(id, "carol", &joins(Role::Viewer)).await?;
	for role in [Role::Viewer, Role::Member] {
		alice.put_member(id, "bob", &joins(role)).await?;
		for other in ["alice", "carol", "eve"] {
			assert_eq!(code(bob.remove_member(id, other).await), Some(ErrorCode::Forbidden), "{other}");
		}
	}
	for other in ["alice", "bob", "eve"] {
		assert_eq!(code(eve.remove_member(id, other).await), Some(ErrorCode::NotFound), "{other}");
	}
	alice.put_member(id, "bob", &joins(Role::Admin)).await?;
	assert_eq!(code(bob.remove_member(id, "alice").await), Some(ErrorCode::Forbidden));
	bob.remove_member(id, "carol").await?;
	bob.remove_member(id, "carol").await?;
	assert_eq!(code(carol.get_workspace(id).await), Some(ErrorCode::NotFound));

	assert_eq!(code(alice.remove_member(id, "alice").await), Some(ErrorCode::InvalidState), "the last owner left");
	// Of two owners who leave at the same moment, one stays.
	for _ in 0..5 {
		alice.put_member(id, "bob", &joins(Role::Owner)).await?;
		let [first, second] = [("alice", 0), ("bob", 1)].map(async |(name, at)| {
			client(&guild.replicas[at].url, &format!("dev-person-{name}")).remove_member(id, name).await
		});
		let left = tokio::join!(first, second);
		let (stays, gone) = match left {
			(Ok(()), Err(error)) if error.code() == Some(ErrorCode::InvalidState) => (&bob, "alice"),
			(Err(error), Ok(())) if error.code() == Some(ErrorCode::InvalidState) => (alice, "bob"),
			other => return Err(format!("both asked to leave, and got {other:?}").into()),
		};
		stays.put_member(id, gone, &joins(Role::Owner)).await?;
	}
	check_records(&guild).await?;
	guild.clean().await
}

/// It is the same whether Bob leaves or an admin removes them. A product that cannot read the whole workspace hears
/// only that the agent is archived.
#[tokio::test(flavor = "multi_thread")]
async fn leaving_does_the_same_as_a_removal() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, Limits::default()).await?;
	let (id, alice, bob) = (&office.workspace.id, &office.person, client(&guild.url, "dev-person-bob"));
	let connect = async |name: &str, visibility, scopes| {
		let (principal, delivery) = (Some(format!("svc-{name}")), Delivery::Stream);
		let wanted =
			CreateRuntime { name: name.into(), principal, visibility: Some(visibility), delivery, external_id: None };
		let maker = if name == "laptop" { &bob } else { alice };
		let runtime = maker.create_runtime(&wanted, &random()).await?.runtime.id;
		alice.put_connection(id, &runtime, &PutConnection::new(scopes)).await?;
		Outcome::Ok((client(&guild.url, &format!("dev-service-svc-{name}")), runtime))
	};
	let hosts = vec![Scope::AgentsManage, Scope::WorkPerform];
	let (product, hosted) = connect("product", RuntimeVisibility::Public, hosts.clone()).await?;
	let (reader, reads) = connect("reader", RuntimeVisibility::Private, vec![Scope::WorkspaceRead]).await?;
	let (narrow, wide) = (product.as_runtime(&hosted), reader.as_runtime(&reads));
	let of_bob: PutAgent = serde_json::from_value(serde_json::json!({
		"name": "Helper", "owner": { "type": "person", "id": "bob" }, "access": "workspace"
	}))?;
	let hire = async |name: &str| product.put_agent(id, &hosted, name, &of_bob).await;

	alice.put_member(id, "bob", &joins(Role::Member)).await?;
	let (idle, busy) = (hire("idle").await?, hire("busy").await?);
	let mut ids = None;
	for who in [&bob, alice] {
		let member = alice.put_member(id, "bob", &joins(Role::Member)).await?;
		assert_eq!(ids.get_or_insert(member.id.clone()), &member.id);
		for (name, agent) in [("idle", &idle), ("busy", &busy)] {
			let back = hire(name).await?;
			assert_eq!((&back.id, back.state), (&agent.id, AgentState::Active));
		}
		// Bob answers for the workspace, one of Bob's agents works, and Bob has a private runtime and a schedule.
		let contact = UpdateWorkspace { escalation_contact: Some(member.id.clone()), ..Default::default() };
		change(&office, alice, &contact).await?;
		let mut task = office.task(0);
		task.assignee = Some(Assignee::Agent(busy.id.clone()));
		let item = alice.create_work_item(id, &task, &random()).await?;
		let worker = product.as_agent(&busy.id);
		let held = Held::from(&worker.claim_work_item(id, &item.id, &claim(None), &random()).await?);
		let (_, laptop) = connect("laptop", RuntimeVisibility::Private, hosts.clone()).await?;
		let daily = serde_json::json!({
			"name": "Daily", "source": { "type": "schedule", "cron": "0 9 * * *", "time_zone": "UTC" },
			"template": { "title": "Daily", "goal": "Look", "assignee": { "type": "member", "id": member.id } }
		});
		let trigger = bob.create_trigger(id, &serde_json::from_value(daily)?, &random()).await?.trigger;

		let since = alice.get_team(id, &Default::default()).await?.as_of;
		who.remove_member(id, "bob").await?;
		assert_eq!(
			worker.heartbeat_run(&held, &Heartbeat::default()).await.unwrap_err().code(),
			Some(ErrorCode::StaleFence)
		);
		let left = alice.get_work_item(id, item.id.as_str()).await?;
		assert_eq!((left.status, &left.assignee), (Status::Waiting, &None));
		assert_eq!(alice.get_workspace(id).await?.escalation_contact, office.workspace.escalation_contact);
		assert!(!alice.get_trigger(id, &trigger.id).await?.enabled);
		let connected = alice.list_connections(id, &PageQuery::default()).await?.items;
		assert!(connected.iter().all(|one| one.runtime_id != laptop), "the private runtime is still connected");

		let after = EventQuery { after: Some(since), limit: Some(200), ..Default::default() };
		let heard = narrow.list_events(id, &after).await?.items;
		let about = |events: &[Event], agent: &Agent| -> Vec<EventBody> {
			events.iter().filter(|event| event.subject == agent.id.as_str()).map(|event| event.body.clone()).collect()
		};
		let archived = |events: &[EventBody]| match events {
			[EventBody::AgentUpdated(change)] => (change.state == AgentState::Archived
				&& change.change.fields == ["state"])
			.then(|| change.external_id.clone()),
			_ => None,
		};
		assert_eq!(archived(&about(&heard, &idle)).as_deref(), Some("idle"), "{heard:?}");
		assert_eq!(archived(&about(&heard, &busy)).as_deref(), Some("busy"), "{heard:?}");
		// The rest is about the work that its agent had.
		let others: Vec<_> = heard
			.iter()
			.filter(|event| ![&idle, &busy].iter().any(|agent| event.subject == agent.id.as_str()))
			.collect();
		assert!(
			others.iter().all(|event| event.subject == item.id.as_str() || event.subject == held.run_id.as_str()),
			"{others:?}"
		);

		let all = wide.list_events(id, &after).await?.items;
		let gone = all.iter().filter_map(|event| match &event.body {
			EventBody::MemberUpdated(change) => Some((change.change.id.clone(), change.active)),
			_ => None,
		});
		assert_eq!(gone.collect::<Vec<_>>(), [(member.id.clone(), false)]);
		assert_eq!(code(hire("idle").await), Some(ErrorCode::InvalidRequest), "its owner is away");

		// Who comes back is the same member. Nothing says so to this product, and the agent stays archived.
		let since = alice.get_team(id, &Default::default()).await?.as_of;
		let back = alice.put_member(id, "bob", &joins(Role::Member)).await?;
		assert_eq!((back.id, back.active), (member.id, true));
		let after = EventQuery { after: Some(since), ..after };
		assert_eq!(narrow.list_events(id, &after).await?.items, []);
		for agent in [&idle, &busy] {
			assert_eq!(alice.get_agent(id, &agent.id, &Default::default()).await?.state, AgentState::Archived);
		}
	}
	check_records(&guild).await?;
	guild.clean().await
}
