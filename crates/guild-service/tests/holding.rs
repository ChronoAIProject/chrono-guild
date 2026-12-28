//! Which limit holds queued work, who may read it, and that a higher one lets the work go on by itself.

mod support;

use std::time::Duration;

use guild_client::{
	Client, Error, Held,
	contract::{
		ask::*,
		common::*,
		error::{ErrorCode, Problem},
		org::*,
		runtime::*,
		work::*,
	},
};
use support::*;

const RUNS: StopReason = StopReason::RunsPerPeriod;
const SPEND: StopReason = StopReason::SpendPerPeriod;
const ROOT: StopReason = StopReason::SpendPerRoot;

fn runs(most: u32) -> Limits {
	Limits { max_runs_per_period: Some(most), ..Default::default() }
}

fn spend(most: u64) -> Limits {
	Limits { max_spend_micros_per_period: Some(most), ..Default::default() }
}

fn under_a_root(most: u64) -> Limits {
	Limits { max_spend_micros_per_root: Some(most), ..Default::default() }
}

async fn open(guild: &Guild, ceilings: Limits) -> Outcome<Office> {
	let callers = [client(&guild.url, "dev-person-alice"), client(&guild.url, "dev-service-svc")];
	Office::limited(callers, Delivery::Stream, 1, 100, WorkspaceLimits { ceilings, period_seconds: None }).await
}

async fn create(office: &Office, change: impl FnOnce(&mut CreateWorkItem)) -> Outcome<WorkItem> {
	let mut task = office.task(0);
	change(&mut task);
	Ok(office.person.create_work_item(&office.workspace.id, &task, &random()).await?)
}

async fn below(office: &Office, parent: &WorkItem) -> Outcome<WorkItem> {
	create(office, |task| task.parent_id = Some(parent.id.clone())).await
}

async fn department(office: &Office, limits: Limits) -> Outcome<Department> {
	let wanted = CreateDepartment {
		name: "Research".into(),
		description: String::new(),
		instructions: String::new(),
		leader: leads(&Party::Agent(office.agents[0].id.clone())),
		members: vec![],
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits,
		external_id: None,
		extensions: Default::default(),
	};
	Ok(office.person.create_department(&office.workspace.id, &wanted, &random()).await?)
}

async fn take(office: &Office, item: &WorkItem) -> Outcome<Held> {
	let (worker, id) = (office.worker(0), &office.workspace.id);
	let briefing = patiently(async || worker.claim_work_item(id, &item.id, &claim(None), &random()).await).await?;
	Ok(Held::from(&briefing))
}

/// Works on it once, and reports this spend.
async fn spends(office: &Office, item: &WorkItem, spend_micros: u64) -> Outcome<Run> {
	let run = take(office, item).await?;
	let usage = Some(Usage { spend_micros, ..Default::default() });
	Ok(office.worker(0).heartbeat_run(&run, &Heartbeat { usage, ..Default::default() }).await?)
}

/// What each way to read it says to this caller. All of them say the same.
async fn seen_by(caller: &Client, office: &Office, item: &WorkItem) -> Outcome<(Vec<Hold>, Option<UsedUpLimit>)> {
	let id = &office.workspace.id;
	let one = caller.get_work_item(id, item.id.as_str()).await?;
	let query = WorkItemQuery { status: Some(one.status), ..Default::default() };
	let one = (one.holds, one.used_up_limit);
	let listed = caller.list_work_items(id, &query).await?.items.into_iter().find(|found| found.id == item.id);
	let listed = listed.ok_or("it is not in the list")?;
	assert_eq!((listed.holds, listed.used_up_limit), one, "in the list");
	let tree = caller.get_work_tree(id, item.id.as_str(), &PageQuery::default()).await?;
	let row = tree.items.into_iter().find(|found| found.id == item.id).ok_or("it is not in the tree")?;
	assert_eq!((row.holds, row.used_up_limit), one, "in the tree");
	Ok(one)
}

async fn refused(worker: &Client, office: &Office, item: &WorkItem) -> Outcome<Problem> {
	match worker.claim_work_item(&office.workspace.id, &item.id, &claim(None), &random()).await {
		Err(Error::Refused(refusal)) => Ok(refusal.problem),
		other => Err(format!("{other:?}").into()),
	}
}

/// The limit that holds it, once it is held.
async fn limit_of(office: &Office, item: &WorkItem) -> Outcome<UsedUpLimit> {
	until("it is held", 30, async || {
		let now = office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?;
		Ok((now.holds == [Hold::Limit]).then_some(()))
	})
	.await?;
	let limit = seen_by(&office.person, office, item).await?.1.ok_or("nobody says which limit it is")?;
	let problem = refused(&office.worker(0), office, item).await?;
	let conflict = problem.conflict.ok_or("no conflict")?;
	let same = (ErrorCode::NotClaimable, Some(limit.reason), limit.resets_at);
	assert_eq!((problem.code, problem.limit, conflict.resets_at), same, "the refusal names another one");
	Ok(limit)
}

/// Nobody touches the work itself.
async fn goes_on(office: &Office, item: &WorkItem) -> Outcome {
	until("it goes on by itself", 30, async || {
		let now = office.person.get_work_item(&office.workspace.id, item.id.as_str()).await?;
		assert!(now.used_up_limit.is_none() || now.holds == [Hold::Limit], "{now:?}");
		Ok(now.holds.is_empty().then_some(()))
	})
	.await?;
	take(office, item).await.map(drop)
}

async fn raise_workspace(office: &Office, to: Limits) -> Outcome {
	let id = &office.workspace.id;
	let ceilings = UpdateLimits::from(to);
	let limits = Some(UpdateWorkspaceLimits { ceilings, ..Default::default() });
	let now = office.person.get_workspace(id).await?.revision;
	let change = UpdateWorkspace { limits, ..Default::default() };
	office.person.update_workspace(id, now, &change, &random()).await?;
	Ok(())
}

async fn raise_department(office: &Office, department: &Department, to: Limits) -> Outcome {
	let (id, change) = (&office.workspace.id, UpdateDepartment { limits: Some(to.into()), ..Default::default() });
	office.person.update_department(id, &department.id, department.revision, &change, &random()).await?;
	Ok(())
}

async fn raise_item(office: &Office, item: &WorkItem, to: Limits) -> Outcome {
	let (id, change) = (&office.workspace.id, UpdateWorkItem { limits: Some(to.into()), ..Default::default() });
	let now = office.person.get_work_item(id, item.id.as_str()).await?.revision;
	office.person.update_work_item(id, &item.id, now, &change, &random()).await?;
	Ok(())
}

/// What a limit without a time says, and whether it says a time.
fn said(limit: UsedUpLimit) -> (UsedUpLimit, bool) {
	let timed = limit.resets_at.is_some();
	(UsedUpLimit { resets_at: None, ..limit }, timed)
}

fn of(reason: StopReason, limit: u64, used: u64) -> UsedUpLimit {
	UsedUpLimit {
		reason,
		department_id: None,
		work_item_id: None,
		agent_id: None,
		limit,
		used: Some(used),
		resets_at: None,
	}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_limit_on_runs_says_whose_it_is_and_a_higher_one_lets_work_go_on() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, runs(1)).await?;
	let first = office.assign(0).await?;
	take(&office, &first).await?;
	assert_eq!(seen_by(&office.person, &office, &first).await?, (vec![], None), "its own run goes on");
	// Also in the answer to the one who creates it.
	let next = office.assign(0).await?;
	assert_eq!(next.holds, [Hold::Limit]);
	let limit = limit_of(&office, &next).await?;
	assert_eq!(next.used_up_limit.as_ref(), Some(&limit));
	assert_eq!(said(limit.clone()), (of(RUNS, 1, 1), true));
	let period = office.person.get_period_use(&office.workspace.id, &Default::default()).await?;
	let same = period.limits.iter().find(|own| own.reason == RUNS).ok_or("no limit on runs")?;
	assert_eq!((same.limit, same.used, same.resets_at), (limit.limit, limit.used, limit.resets_at));
	raise_workspace(&office, runs(2)).await?;
	goes_on(&office, &next).await?;

	let office = open(&guild, Limits::default()).await?;
	let research = department(&office, runs(1)).await?;
	let inside = |task: &mut CreateWorkItem| task.department_id = Some(research.id.clone());
	let root = create(&office, inside).await?;
	take(&office, &root).await?;
	// The part is in no department. The one above it counts.
	let part = below(&office, &below(&office, &root).await?).await?;
	let own = UsedUpLimit { department_id: Some(research.id.clone()), ..of(RUNS, 1, 1) };
	assert_eq!(said(limit_of(&office, &part).await?), (own, true));
	raise_department(&office, &research, runs(2)).await?;
	goes_on(&office, &part).await?;

	let whole = create(&office, |task| task.limits = runs(1)).await?;
	take(&office, &whole).await?;
	let part = below(&office, &below(&office, &whole).await?).await?;
	let own = UsedUpLimit { work_item_id: Some(whole.id.clone()), ..of(RUNS, 1, 1) };
	assert_eq!(said(limit_of(&office, &part).await?), (own, true));
	raise_item(&office, &whole, runs(2)).await?;
	goes_on(&office, &part).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_limit_on_spend_says_whose_it_is_and_a_higher_one_lets_work_go_on() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, spend(100)).await?;
	let next = office.assign(0).await?;
	spends(&office, &office.assign(0).await?, 150).await?;
	assert_eq!(said(limit_of(&office, &next).await?), (of(SPEND, 100, 150), true));
	raise_workspace(&office, spend(151)).await?;
	goes_on(&office, &next).await?;

	// Waiting never makes room under a root, so nobody gets a time.
	let office = open(&guild, under_a_root(100)).await?;
	let root = office.assign(0).await?;
	let part = below(&office, &root).await?;
	spends(&office, &root, 150).await?;
	assert_eq!(said(limit_of(&office, &part).await?), (of(ROOT, 100, 150), false));
	raise_workspace(&office, under_a_root(151)).await?;
	goes_on(&office, &part).await?;

	let research = department(&office, under_a_root(50)).await?;
	let root = create(&office, |task| task.department_id = Some(research.id.clone())).await?;
	let part = below(&office, &root).await?;
	spends(&office, &root, 60).await?;
	let own = UsedUpLimit { department_id: Some(research.id.clone()), ..of(ROOT, 50, 60) };
	assert_eq!(said(limit_of(&office, &part).await?), (own, false));
	raise_department(&office, &research, under_a_root(61)).await?;
	goes_on(&office, &part).await?;

	let root = create(&office, |task| task.limits = under_a_root(40)).await?;
	let part = below(&office, &root).await?;
	spends(&office, &root, 45).await?;
	let own = UsedUpLimit { work_item_id: Some(root.id.clone()), ..of(ROOT, 40, 45) };
	assert_eq!(said(limit_of(&office, &part).await?), (own, false));
	raise_item(&office, &root, under_a_root(46)).await?;
	goes_on(&office, &part).await?;
	guild.clean().await
}

/// A root that follows another one has the limits of the first in their line, and its own count.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_root_of_a_line_can_have_the_limit() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, Limits::default()).await?;
	let id = &office.workspace.id;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	office.person.put_connection(id, &office.runtime_id, &scopes).await?;
	let worker = office.worker(0);
	let mut task = CreateWorkItem { limits: under_a_root(30), ..office.task(0) };
	let first = worker.create_work_item(id, &task, &random()).await?;
	(task.limits, task.follows_id) = (Limits::default(), Some(first.id.clone()));
	let second = worker.create_work_item(id, &task, &random()).await?;
	let part = below(&office, &second).await?;
	spends(&office, &second, 35).await?;
	let own = UsedUpLimit { work_item_id: Some(first.id), ..of(ROOT, 30, 35) };
	assert_eq!(said(limit_of(&office, &part).await?), (own, false));
	guild.clean().await
}

/// Raising the one that is named shows the next one, until nothing holds the work.
#[tokio::test(flavor = "multi_thread")]
async fn the_limit_that_lasts_longest_is_named() -> Outcome {
	let guild = Guild::start(2).await?;
	let office = open(&guild, Limits { max_spend_micros_per_period: Some(100), ..Default::default() }).await?;
	let research = department(&office, runs(1)).await?;
	let root = create(&office, |task| {
		task.department_id = Some(research.id.clone());
		task.limits = under_a_root(90);
	})
	.await?;
	let part = below(&office, &root).await?;
	let run = take(&office, &root).await?;
	let of_runs = limit_of(&office, &part).await?;
	assert_eq!((of_runs.reason, of_runs.department_id.as_ref()), (RUNS, Some(&research.id)));

	// A day has 60 parts, so the spend would have to come 24 minutes later. This is as if the run was earlier.
	let key = format!("{}/{}", office.workspace.id, research.id);
	let hour = 3_600_000;
	guild
		.edit("meters", &key, |meter| {
			let end = &mut meter["parts"][0]["end_ms"];
			*end = (end.as_i64().unwrap() - hour).into();
		})
		.await?;
	let usage = Some(Usage { spend_micros: 100, ..Default::default() });
	office.worker(0).heartbeat_run(&run, &Heartbeat { usage, ..Default::default() }).await?;
	let named = async || Outcome::Ok(limit_of(&office, &part).await?.reason);
	assert_eq!(named().await?, ROOT, "it never has room again");
	raise_item(&office, &root, under_a_root(1_000)).await?;
	let of_spend = limit_of(&office, &part).await?;
	assert_eq!(of_spend.reason, SPEND, "it has room an hour after the other");
	raise_workspace(&office, spend(1_000)).await?;
	until("the last one is named", 30, async || Ok((named().await? == RUNS).then_some(()))).await?;
	assert!(limit_of(&office, &part).await?.resets_at < of_spend.resets_at);
	raise_department(&office, &research, runs(2)).await?;
	goes_on(&office, &part).await?;
	guild.clean().await
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_not_see_a_limit_learns_only_that_there_is_one() -> Outcome {
	let guild = Guild::start(2).await?;
	for ceilings in [runs(1), spend(100)] {
		let office = open(&guild, ceilings).await?;
		let id = &office.workspace.id;
		let root = office.assign(0).await?;
		let part = below(&office, &root).await?;
		spends(&office, &root, 150).await?;
		let all = limit_of(&office, &part).await?;
		assert!(all.used.is_some() && all.resets_at.is_some(), "{all:?}");
		let less = UsedUpLimit { used: all.used.filter(|_| all.reason == RUNS), ..all.clone() };
		for (name, role, sees) in
			[("ada", Role::Admin, &all), ("mia", Role::Member, &less), ("vera", Role::Viewer, &less)]
		{
			office.person.put_member(id, name, &PutMember::new(name, role)).await?;
			let caller = client(&guild.url, &format!("dev-person-{name}"));
			assert_eq!(seen_by(&caller, &office, &part).await?, (vec![Hold::Limit], Some(sees.clone())), "{name}");
		}
		let worker = office.worker(0);
		for reads in [false, true] {
			let mut scopes = vec![Scope::AgentsManage, Scope::WorkPerform];
			scopes.extend(reads.then_some(Scope::WorkspaceRead));
			office.person.put_connection(id, &office.runtime_id, &PutConnection::new(scopes)).await?;
			let sees = reads.then(|| less.clone());
			for caller in [&worker, &office.runtime.as_runtime(&office.runtime_id)] {
				assert_eq!(seen_by(caller, &office, &part).await?, (vec![Hold::Limit], sees.clone()), "{reads}");
			}
			// As before, the refusal says which kind of limit it is and until when.
			let problem = refused(&worker, &office, &part).await?;
			let conflict = problem.conflict.ok_or("no conflict")?;
			assert_eq!((problem.limit, conflict.resets_at), (Some(all.reason), all.resets_at));
			assert_eq!((conflict.holds, conflict.used_up_limit), (vec![Hold::Limit], sees));
		}
	}
	guild.clean().await
}

/// An ask starts an agent too, so the same limit refuses it, in the same form.
#[tokio::test(flavor = "multi_thread")]
async fn an_ask_that_is_refused_names_the_limit_too() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, runs(1)).await?;
	let item = office.assign(0).await?;
	take(&office, &item).await?;
	let question = CreateAsk {
		to: Party::Agent(office.agents[0].id.clone()),
		text: "Ready?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let Err(Error::Refused(refusal)) =
		office.person.create_ask(&office.workspace.id, &item.id, &question, &random()).await
	else {
		return Err("an agent started".into());
	};
	let next = office.assign(0).await?;
	let conflict = refusal.problem.conflict.ok_or("no conflict")?;
	assert_eq!((refusal.problem.code, refusal.problem.limit), (ErrorCode::LimitReached, Some(RUNS)));
	assert_eq!(conflict.used_up_limit, Some(limit_of(&office, &next).await?));
	guild.clean().await
}

/// There can be room for a moment before the background worker puts the work on offer.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_named_when_there_is_room() -> Outcome {
	let guild = Guild::start(1).await?;
	let office = open(&guild, runs(5)).await?;
	let item = office.assign(0).await?;
	let key = format!("{}/{}", office.workspace.id, item.id);
	guild.edit("work_items", &key, |doc| doc["item"]["holds"] = serde_json::json!(["limit"])).await?;
	assert_eq!(seen_by(&office.person, &office, &item).await?, (vec![Hold::Limit], None));
	guild.clean().await
}

/// The deployment has its limit from its settings, so nothing in the database says that it is higher now.
#[tokio::test(flavor = "multi_thread")]
async fn a_higher_limit_of_the_deployment_lets_work_go_on() -> Outcome {
	let mut guild = Guild::with(1, vec![("GUILD_MAX_RUNS_PER_DAY", "1".into())]).await?;
	let office = open(&guild, Limits::default()).await?;
	take(&office, &office.assign(0).await?).await?;
	let next = office.assign(0).await?;
	let limit = limit_of(&office, &next).await?;
	let day = limit.resets_at.ok_or("no time")?.0.duration_since(jiff::Timestamp::now()).as_secs();
	assert!((86_000..=87_900).contains(&day), "{day}");
	assert_eq!(said(limit), (of(StopReason::RunsPerDay, 1, 1), true));

	let stored = async || {
		let items = guild.all("work_items").await?;
		let mine = items.into_iter().find(|doc| doc["item"]["id"] == next.id.as_str()).ok_or("it is gone")?;
		Outcome::Ok(mine["wake_ms"].as_i64().ok_or("nobody looks at it again")?)
	};
	let wait = stored().await? - jiff::Timestamp::now().as_millisecond();
	assert!((0..=600_000).contains(&wait), "the next look is in {} seconds", wait / 1000);
	guild.settings = vec![("GUILD_MAX_RUNS_PER_DAY", "2".into())];
	guild.replicas[0].stop().await?;
	guild.add().await?;
	let key = format!("{}/{}", office.workspace.id, next.id);
	let now = jiff::Timestamp::now() - Duration::from_secs(1);
	guild.edit_due(("work_items", "i.wake"), &key, now, |doc| doc["wake_ms"] = now.as_millisecond().into()).await?;
	goes_on(&office, &next).await?;
	guild.clean().await
}
