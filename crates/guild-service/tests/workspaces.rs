//! Changes to a workspace.

mod support;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::StopReason, common::*, error::ErrorCode, event::*, lifecycle::Status, operation::EventQuery, org::*,
		runtime::*, work::*,
	},
};
use support::*;

async fn open(guild: &Guild, ceilings: Limits) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::limited(callers, Delivery::Stream, 1, 100, WorkspaceLimits { ceilings, period_seconds: None }).await
}

fn runs(most: u32) -> Limits {
	Limits { max_runs_per_period: Some(most), ..Default::default() }
}

fn limited(ceilings: Limits) -> UpdateWorkspace {
	UpdateWorkspace { limits: Some(WorkspaceLimits { ceilings, period_seconds: None }), ..Default::default() }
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

#[tokio::test(flavor = "multi_thread")]
async fn admins_change_a_workspace_and_everyone_hears_of_it() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, Limits::default()).await?;
	let (id, alice, bob) = (&office.workspace.id, &office.person, client(&guild.url, "dev-person-bob"));
	let as_role = |role| PutMember { role, display_name: "Bob".into() };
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
	alice.put_member(id, "bob", &PutMember { role: Role::Admin, display_name: "Bob".into() }).await?;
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
		owner,
		name: "Test".into(),
		key_prefix: format!("T{}", &random().to_uppercase()[..8]),
		spend_unit: None,
		limits: Default::default(),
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
