//! The ids that products give to a workspace, a runtime and a department. The conformance kit has the plain rules.

mod support;

use guild_client::{
	Error,
	contract::{
		common::{Extensions, ExternalIdQuery, Leader, Limits},
		erasure::CreateErasure,
		error::ErrorCode,
		org::*,
		runtime::*,
	},
};
use support::*;

fn code<T: std::fmt::Debug>(outcome: Result<T, Error>) -> Option<ErrorCode> {
	outcome.expect_err("it must be refused").code()
}

fn place(owner: &str, prefix: &str, external_id: &str) -> CreateWorkspace {
	CreateWorkspace {
		owner: Owner::Person(owner.into()),
		name: "Home".into(),
		key_prefix: prefix.into(),
		spend_unit: None,
		limits: Default::default(),
		organization_access: None,
		questions_to_people: None,
		external_id: Some(external_id.into()),
		extensions: Extensions::default(),
	}
}

fn machine(visibility: Option<RuntimeVisibility>, external_id: &str) -> CreateRuntime {
	CreateRuntime {
		name: "Machine".into(),
		principal: None,
		visibility,
		delivery: Delivery::Stream,
		external_id: Some(external_id.into()),
	}
}

fn named(external_id: &str) -> ExternalIdQuery {
	ExternalIdQuery { external_id: Some(external_id.into()), ..Default::default() }
}

/// How many of these went through. Every other one must say that the id is taken.
fn made<T: std::fmt::Debug>(outcomes: Vec<Result<T, Error>>) -> usize {
	let (made, refused): (Vec<_>, Vec<_>) = outcomes.into_iter().partition(Result::is_ok);
	for outcome in refused {
		assert_eq!(code(outcome), Some(ErrorCode::AlreadyExists));
	}
	made.len()
}

#[tokio::test(flavor = "multi_thread")]
async fn of_many_requests_at_once_one_gets_the_id() -> Outcome {
	let guild = Guild::start(2).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let (alice, id) = (&office.person, &office.workspace.id);
	let root = client(&guild.url, "dev-person-root");
	const AT_ONCE: usize = 8;

	let homes: Vec<_> = (0..AT_ONCE).map(|n| (place("alice", &format!("H{n}"), "setup"), random())).collect();
	let homes = homes.iter().map(|(wanted, key)| alice.create_workspace(wanted, key));
	assert_eq!(made(futures_util::future::join_all(homes).await), 1);

	for (person, visibility) in [(alice, None), (&root, Some(RuntimeVisibility::Public))] {
		let (wanted, keys) = (machine(visibility, "setup"), [(); AT_ONCE].map(|()| random()));
		let machines = keys.iter().map(|key| person.create_runtime(&wanted, key));
		assert_eq!(made(futures_util::future::join_all(machines).await), 1, "{visibility:?}");
		assert_eq!(person.list_runtimes(&named("setup")).await?.items.len(), 1);
	}

	// The same id for two runtimes that had none.
	let without = CreateRuntime { external_id: None, ..machine(None, "") };
	let mut two = vec![];
	for _ in 0..2 {
		two.push(alice.create_runtime(&without, &random()).await?.runtime);
	}
	let (late, keys) = (UpdateRuntime { external_id: Some("late".into()), ..Default::default() }, [random(), random()]);
	let changes = two.iter().zip(&keys).map(|(one, key)| alice.update_runtime(&one.id, one.revision, &late, key));
	assert_eq!(made(futures_util::future::join_all(changes).await), 1);

	let team = |n: usize| CreateDepartment {
		name: format!("Team {n}"),
		description: String::new(),
		instructions: String::new(),
		leader: Leader::Agent(office.agents[0].id.clone()),
		members: vec![],
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: Some("setup".into()),
		extensions: Extensions::default(),
	};
	let teams: Vec<_> = (0..AT_ONCE).map(|n| (team(n), random())).collect();
	let teams = teams.iter().map(|(wanted, key)| alice.create_department(id, wanted, key));
	assert_eq!(made(futures_util::future::join_all(teams).await), 1);
	assert_eq!(alice.list_departments(id, &named("setup")).await?.items.len(), 1);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_id_belongs_to_one_owner() -> Outcome {
	let guild = Guild::start(1).await?;
	let [alice, bob, root] = ["alice", "bob", "root"].map(|who| client(&guild.url, &format!("dev-person-{who}")));
	let home = alice.create_workspace(&place("alice", "HOME", "setup"), &random()).await?;
	let his = bob.create_workspace(&place("bob", "HOME", "setup"), &random()).await?;
	alice.put_member(&home.id, "bob", &PutMember::new("Bob", Role::Owner)).await?;

	// Bob sees both, and each says whose it is.
	let mut seen: Vec<_> =
		bob.get_my_workspaces().await?.workspaces.into_iter().map(|w| (w.owner, w.external_id)).collect();
	seen.sort_by_key(|(owner, _)| format!("{owner:?}"));
	let setup = Some("setup".to_owned());
	assert_eq!(seen, [(home.owner.clone(), setup.clone()), (his.owner.clone(), setup.clone())]);

	// Everyone may see a public runtime, but not the id that its owner's product gave it.
	let public = root.create_runtime(&machine(Some(RuntimeVisibility::Public), "setup"), &random()).await?.runtime;
	assert_eq!(public.external_id, setup);
	assert_eq!(alice.get_runtime(&public.id).await?.external_id, None);
	let listed = alice.list_runtimes(&ExternalIdQuery::default()).await?.items;
	assert_eq!(listed.iter().map(|one| (&one.id, &one.external_id)).collect::<Vec<_>>(), [(&public.id, &None)]);
	assert_eq!(alice.list_runtimes(&named("setup")).await?.items, []);

	// Alice leaves, and Bob has a workspace with this id already.
	alice.remove_member(&home.id, "alice").await?;
	let passed = bob.get_workspace(&home.id).await?;
	assert_eq!((passed.owner, passed.external_id), (Owner::Person("bob".into()), None));
	assert_eq!(bob.get_workspace(&his.id).await?.external_id, setup);
	assert_eq!(alice.create_workspace(&place("alice", "HOME", "setup"), &random()).await?.external_id, setup);
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_id_is_stored_only_where_there_is_one() -> Outcome {
	let guild = Guild::start(1).await?;
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	let office = Office::open_as(callers, Delivery::Stream, 1, 1).await?;
	let with = office.person.create_runtime(&machine(None, "setup"), &random()).await?.runtime;

	// What a version before this one stored has no such field, and that is how it is still stored without an id.
	let old = guild.all("runtimes").await?.into_iter().find(|doc| doc["runtime"]["id"] == office.runtime_id.as_str());
	assert!(old.ok_or("the runtime is not stored")?["runtime"].get("external_id").is_none());
	assert_eq!(office.person.get_runtime(&office.runtime_id).await?.external_id, None);

	// When its owner is erased, the id goes too.
	let root = client(&guild.url, "dev-person-root");
	let wanted = CreateErasure {
		workspace_id: office.workspace.id.clone(),
		member: "alice".into(),
		erase_text: false,
		erase_workspace: true,
		new_owner: None,
	};
	let erasure = root.create_erasure(&wanted, &random()).await?;
	guild.age_erasure(&erasure.id).await?;
	until("the end of the runtime's name", 30, async || {
		let docs = guild.all("runtimes").await?;
		let erased = docs.into_iter().find(|doc| doc["runtime"]["id"] == with.id.as_str()).ok_or("it is gone")?;
		Ok((erased["runtime"]["name"] == "Erased runtime").then_some(erased))
	})
	.await
	.map(|erased| assert!(erased["runtime"].get("external_id").is_none()))?;
	guild.clean().await
}
